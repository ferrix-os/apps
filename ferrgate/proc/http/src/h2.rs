//! HTTP/2 after TLS ALPN. HPACK belongs to the connection, while request
//! bodies, asynchronous proxy replies and stalled output belong to streams.
use crate::{
    After, MOST_BODY, Site, StreamId,
    exchange::{self, Answer, Payload},
    multiplex, proxy_response,
};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use ferrgate_hpack::{Decoder, Encoder, Field, FieldRef};
use ferrgate_http1::{Framing, HttpDate, Method, RequestHead, response::Persist};
use ferrgate_http2::{
    ErrorCode as Code, Event, FrameReader, FrameWriter, H2Error, Kind, Limits, Meter, Scope,
    StreamId as Id,
    frame::DEFAULT_WINDOW,
    streams::{Block, Streams},
};

// Cap the combined body buffers of a connection independently of the
// number of streams. Count an output vector until its last byte is sent.
const BUFFER_LIMIT: usize = 2 * 1024 * 1024;
// After this long a reply has to have gone out at this many bytes a second:
// one that takes a byte now and then holds its memory for nothing.
const SLOW_AFTER: u64 = 60_000;
const SLOWEST: u64 = 512;

struct Request {
    began: u64,
    head: RequestHead,
    body: Vec<u8>,
}
struct Pending {
    route: usize,
    head_only: bool,
}
struct Output {
    began: u64,
    progress: u64,
    bytes: Vec<u8>,
    offset: usize,
}

/// One negotiated HTTP/2 session. Feed only decrypted h2 records.
pub struct H2 {
    appliance: bool,
    /// Access records for the synchronous appliance transport.
    pub access: crate::Access,
    results: [u64; 2],
    detail: [u64; 4],
    labels: [u8; 2],
    reader: FrameReader,
    writer: FrameWriter,
    streams: Streams,
    meter: Meter,
    decoder: Decoder,
    encoder: Encoder,
    fields: Vec<Field>,
    last: Id,
    requests: BTreeMap<Id, Request>,
    pending: BTreeMap<Id, Pending>,
    files: BTreeMap<Id, exchange::FileRequest>,
    sending: BTreeMap<Id, Output>,
    buffered: usize,
    /// What it may buffer, its own and every other connection's considered.
    room: usize,
    /// Streams given up while an upstream worked on them.
    gone: Vec<u32>,
    flow: u32,
    acked: bool,
    draining: Option<u64>,
    started: u64,
    activity: u64,
    headers_at: Option<u64>,
    /// The header block being read says its stream depends on itself.
    on_itself: bool,
    completed_heads: u32,
    now: u64,
}

type Result<T> = core::result::Result<T, Fault>;

struct Fault(Scope, Code);
impl From<H2Error> for Fault {
    fn from(error: H2Error) -> Self {
        Self(error.scope, error.code)
    }
}
impl From<ferrgate_http2::WriteError> for Fault {
    fn from(_: ferrgate_http2::WriteError) -> Self {
        Self(Scope::Connection, Code::INTERNAL_ERROR)
    }
}
fn stream(id: Id, code: Code) -> Fault {
    Fault(Scope::Stream(id), code)
}
fn compression(error: ferrgate_hpack::Error) -> Fault {
    let code = match error.class() {
        ferrgate_hpack::Class::HeaderListTooLarge => Code::ENHANCE_YOUR_CALM,
        ferrgate_hpack::Class::Compression => Code::COMPRESSION_ERROR,
    };
    Fault(Scope::Connection, code)
}

impl H2 {
    /// Start the synchronous BIOS listener, with HTTP/3 on the same origin.
    pub fn appliance(now: u64, out: &mut Vec<u8>) -> Option<Self> {
        let mut h2 = Self::open(8, 262_144, now, out)?;
        h2.appliance = true;
        Some(h2)
    }

    /// Consume the same counter deltas as the HTTP/1 transport.
    pub fn take_counts(&mut self) -> ([u64; 2], [u64; 4]) {
        (
            core::mem::take(&mut self.results),
            core::mem::take(&mut self.detail),
        )
    }

    pub(crate) fn open(limit: u32, window: u32, now: u64, out: &mut Vec<u8>) -> Option<Self> {
        let limits = Limits {
            max_concurrent_streams: limit,
            connection_window: window,
            ..Limits::DEFAULT
        };
        if !limits.is_valid() || limit == 0 {
            return None;
        }
        let streams = Streams::new(limit as usize, window, limits.initial_window_size).ok()?;
        let writer = FrameWriter::new();
        writer.settings(&limits.settings(), out);
        if window > DEFAULT_WINDOW {
            writer
                .window_update(Id::ZERO, window.saturating_sub(DEFAULT_WINDOW), out)
                .ok()?;
        }
        Some(Self {
            appliance: false,
            access: crate::Access::default(),
            results: [0; 2],
            detail: [0; 4],
            labels: [0; 2],
            reader: FrameReader::new(limits),
            writer,
            streams,
            meter: Meter::new(limits.budgets),
            decoder: Decoder::new(ferrgate_hpack::Limits::DEFAULT),
            encoder: Encoder::http2(4096),
            fields: Vec::new(),
            last: Id::ZERO,
            requests: BTreeMap::new(),
            pending: BTreeMap::new(),
            files: BTreeMap::new(),
            sending: BTreeMap::new(),
            buffered: 0,
            room: BUFFER_LIMIT,
            gone: Vec::new(),
            flow: 0,
            acked: false,
            draining: None,
            started: now,
            activity: now,
            headers_at: Some(now),
            on_itself: false,
            completed_heads: 0,
            now,
        })
    }

    fn charge(&mut self, kind: Kind) -> Result<()> {
        self.meter
            .charge(kind, self.now)
            .map_err(|e| e.error().into())
    }

    fn forget(&mut self, id: Id) {
        if let Some(req) = self.requests.remove(&id) {
            self.buffered = self.buffered.saturating_sub(req.body.len());
        }
        if let Some(out) = self.sending.remove(&id) {
            self.buffered = self.buffered.saturating_sub(out.bytes.len());
        }
        if self.pending.remove(&id).is_some() {
            self.gone.push(id.get());
        }
        self.files.remove(&id);
    }

    /// The bytes it holds for its streams.
    pub(crate) const fn buffered(&self) -> usize {
        self.buffered
    }

    /// Let it hold `room` at most.
    pub(crate) fn set_room(&mut self, room: usize) {
        self.room = room.min(BUFFER_LIMIT);
    }

    /// The streams given up since last asked while an upstream worked on them.
    pub(crate) fn take_gone(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.gone)
    }

    /// The streams an upstream works on.
    pub(crate) fn upstream(&self) -> impl Iterator<Item = u32> {
        self.pending.keys().map(|id| id.get())
    }

    fn stop(&self, code: Code, out: &mut Vec<u8>) -> After {
        let _ = self.writer.goaway(self.last, code, &[], out);
        After::Close
    }

    fn result(&mut self, result: Result<()>, out: &mut Vec<u8>) -> After {
        match result {
            Err(Fault(Scope::Connection, code)) => return self.stop(code, out),
            Err(Fault(Scope::Stream(id), code)) => {
                if self.charge(Kind::RapidReset).is_err() {
                    return self.stop(Code::ENHANCE_YOUR_CALM, out);
                }
                self.forget(id);
                let _ = self.streams.reset(id);
                let _ = self.writer.rst_stream(id, code, out);
            }
            Ok(()) => {}
        }
        if self.draining.is_some() && self.streams.open() == 0 {
            return self.stop(Code::NO_ERROR, out);
        }
        After::Open
    }

    /// Advance the connection's clocks to `now`, writing any GOAWAY, reset
    /// or cancellation they call for into `out`. Called even on turns with
    /// no input: a trickle of PINGs cannot extend a header deadline or keep
    /// an idle connection alive.
    pub fn tick(&mut self, now: u64, out: &mut Vec<u8>) -> After {
        self.now = now;
        if !self.acked && now.saturating_sub(self.started) >= 10_000 {
            return self.stop(Code::SETTINGS_TIMEOUT, out);
        }
        if self
            .headers_at
            .is_some_and(|t| now.saturating_sub(t) >= 10_000)
            || self
                .draining
                .is_some_and(|t| now.saturating_sub(t) >= 30_000)
            || (self.streams.open() == 0 && now.saturating_sub(self.activity) >= 60_000)
        {
            return self.stop(Code::NO_ERROR, out);
        }
        if self.draining.is_none() && now.saturating_sub(self.started) >= 86_400_000 {
            self.draining = Some(now);
            let _ = self.writer.goaway(self.last, Code::NO_ERROR, &[], out);
        }

        let mut expired = Vec::new();
        for (&id, body) in &self.sending {
            if now.saturating_sub(body.progress) >= 30_000 {
                if self.streams.connection_credit() == 0 {
                    return self.stop(Code::ENHANCE_YOUR_CALM, out);
                }
                expired.push(id);
                continue;
            }
            let taken = now.saturating_sub(body.began);
            let due = taken.saturating_mul(SLOWEST) / 1_000;
            if taken >= SLOW_AFTER && (body.offset as u64) < due {
                expired.push(id);
            }
        }
        for (&id, req) in &self.requests {
            if now.saturating_sub(req.began) >= 60_000 {
                expired.push(id);
            }
        }
        for id in expired {
            if self.result(Err(stream(id, Code::CANCEL)), out) == After::Close {
                return After::Close;
            }
        }
        After::Open
    }

    /// Read the frames in `input` at `now`, answering each request against
    /// `site` and writing the responses and control frames into `out`;
    /// whether the connection stays open.
    pub fn receive(
        &mut self,
        mut input: &[u8],
        site: &Site<'_>,
        date: &HttpDate,
        now: u64,
        out: &mut Vec<u8>,
    ) -> After {
        self.now = now;
        loop {
            let (taken, event) = self.reader.advance(input);
            input = input.get(taken..).unwrap_or_default();
            if matches!(event, Event::NeedMore) {
                return After::Open;
            }
            // Bound the bytes a single packed input record may produce
            // even after a peer has advertised a very large window.
            if out.len() >= BUFFER_LIMIT {
                return self.stop(Code::ENHANCE_YOUR_CALM, out);
            }
            let result = self.event(event, site, date, out);
            if self.result(result, out) == After::Close {
                return After::Close;
            }
        }
    }

    fn event(
        &mut self,
        event: Event<'_>,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        match event {
            Event::Preface | Event::NeedMore | Event::PingAck(_) => {}
            Event::Settings(s) => {
                self.charge(Kind::Settings)?;
                if let Some(n) = s.header_table_size {
                    self.encoder.set_peer_table_size(n as usize);
                }
                if let Some(n) = s.max_frame_size {
                    self.writer.set_peer_max_frame_size(n)?;
                }
                if let Some(n) = s.initial_window_size {
                    self.streams.initial_window(n)?;
                }
                self.writer.settings_ack(out);
                self.flush(out)?;
            }
            Event::SettingsAck => {
                if self.acked {
                    return Err(Fault(Scope::Connection, Code::PROTOCOL_ERROR));
                }
                self.acked = true;
            }
            Event::Ping(data) => {
                self.charge(Kind::Ping)?;
                self.writer.ping(data, true, out);
            }
            Event::Priority {
                stream: id,
                priority,
            } => {
                self.charge(Kind::Priority)?;
                // RFC 7540 §5.3.1, which RFC 9113 only deprecates.
                if priority.dependency == id {
                    return Err(stream(id, Code::PROTOCOL_ERROR));
                }
            }
            Event::Unknown { .. } => self.charge(Kind::Unknown)?,
            Event::GoAway { .. } => {
                self.draining.get_or_insert(self.now);
            }
            Event::WindowUpdate {
                stream: id,
                increment,
            } => {
                self.charge(Kind::WindowUpdate)?;
                self.streams.update(id, increment)?;
                if id.is_zero() {
                    self.flush(out)?;
                } else {
                    self.write(id, out)?;
                }
            }
            Event::RstStream { stream: id, .. } => {
                self.charge(Kind::RapidReset)?;
                self.streams.reset(id)?;
                self.forget(id);
            }
            Event::HeadersStart {
                stream: id,
                fragment_len,
                priority,
                ..
            } => {
                self.headers_at.get_or_insert(self.now);
                self.on_itself = priority.is_some_and(|priority| priority.dependency == id);
                if priority.is_some() {
                    self.charge(Kind::Priority)?;
                }
                if fragment_len == 0 {
                    self.charge(Kind::Empty)?;
                }
            }
            Event::Continuation { fragment_len, .. } => {
                if fragment_len == 0 {
                    self.charge(Kind::Empty)?;
                }
            }
            Event::HeaderFragment { fragment, .. } => self
                .decoder
                .feed(fragment, &mut self.fields)
                .map_err(compression)?,
            Event::HeadersEnd {
                stream: id,
                end_stream,
            } => {
                self.headers_at = None;
                self.decoder.end_block().map_err(compression)?;
                let fields = core::mem::take(&mut self.fields);
                self.headers(id, end_stream, &fields, site, date, out)?;
            }
            Event::DataStart {
                stream: id,
                flow_len,
                data_len,
                end_stream,
            } => {
                if data_len == 0 {
                    self.charge(Kind::Empty)?;
                }
                self.flow = flow_len;
                self.streams.data(id, flow_len, data_len, end_stream)?;
                if let Some(req) = self.requests.get(&id)
                    && req.body.len().saturating_add(data_len as usize) > MOST_BODY
                {
                    self.answer(
                        id,
                        exchange::unread(413, None, site, req.head.method == Method::Head),
                        date,
                        out,
                    )?;
                    return Err(stream(id, Code::NO_ERROR));
                }
            }
            Event::Data { stream: id, data } => {
                if let Some(req) = self.requests.get_mut(&id) {
                    let total = self.buffered.saturating_add(data.len());
                    if total > self.room || req.body.try_reserve_exact(data.len()).is_err() {
                        return Err(stream(id, Code::ENHANCE_YOUR_CALM));
                    }
                    req.body.extend_from_slice(data);
                    self.buffered = total;
                }
            }
            Event::DataEnd {
                stream: id,
                end_stream,
            } => {
                if self.flow > 0 {
                    let update = self.streams.consumed(id, self.flow)?;
                    self.writer.window_update(Id::ZERO, self.flow, out)?;
                    if update {
                        self.writer.window_update(id, self.flow, out)?;
                    }
                }
                if end_stream && self.requests.contains_key(&id) {
                    self.dispatch(id, site, date, out)?;
                }
            }
            Event::Error(e) | Event::StreamError(e) => return Err(e.into()),
        }
        Ok(())
    }

    fn headers(
        &mut self,
        id: Id,
        end: bool,
        fields: &[Field],
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        if self.requests.contains_key(&id) {
            self.streams.headers(id, end, None)?;
            multiplex::trailers(fields).map_err(|_| stream(id, Code::PROTOCOL_ERROR))?;
            return self.dispatch(id, site, date, out);
        }
        let parsed = multiplex::request(fields);
        let length = match parsed.as_ref().map(|h| h.framing) {
            Ok(Framing::Length(n)) => Some(n),
            _ => None,
        };
        if self.streams.headers(id, end, length)? != Block::Request {
            return Err(stream(id, Code::PROTOCOL_ERROR));
        }
        if self.draining.is_some() {
            return Err(stream(id, Code::REFUSED_STREAM));
        }
        self.last = id;
        if self.on_itself {
            return Err(stream(id, Code::PROTOCOL_ERROR));
        }
        self.completed_heads = self.completed_heads.saturating_add(1);
        if self.completed_heads >= crate::KEEPALIVE_REQUESTS {
            self.draining = Some(self.now);
            self.writer.goaway(id, Code::NO_ERROR, &[], out)?;
        }
        let mut head = match parsed {
            Err(400) => return Err(stream(id, Code::PROTOCOL_ERROR)),
            Err(status) => return self.reject(id, status, end, site, date, out),
            Ok(head) => head,
        };
        if length.is_some_and(|n| n > MOST_BODY as u64) {
            return self.reject(id, 413, end, site, date, out);
        }
        if head.expect_continue && !end {
            self.fields_out(id, [FieldRef::new(b":status", b"100")], false, out)?;
        }
        head.expect_continue = false;
        self.requests.insert(
            id,
            Request {
                began: self.now,
                head,
                body: Vec::new(),
            },
        );
        if end {
            self.dispatch(id, site, date, out)?;
        }
        Ok(())
    }

    fn reject(
        &mut self,
        id: Id,
        status: u16,
        end: bool,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        self.answer(id, exchange::unread(status, None, site, false), date, out)?;
        if !end {
            return Err(stream(id, Code::NO_ERROR));
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        id: Id,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let Some(Request { mut head, body, .. }) = self.requests.remove(&id) else {
            return Err(stream(id, Code::INTERNAL_ERROR));
        };
        self.buffered = self.buffered.saturating_sub(body.len());
        if !body.is_empty() && head.framing == Framing::None {
            head.framing = Framing::Length(body.len() as u64);
        }
        let key = StreamId {
            connection: site.connection,
            stream: id.get(),
        };
        let mut answer = exchange::start(&head, site, Some(key));
        if let Answer::Fetching(request) = answer {
            self.files.insert(id, request);
            return Ok(());
        }
        if let Answer::Gather { route } = answer {
            answer = exchange::proxy(&head, route, &body, site, key, Persist::KeepAlive);
            if answer == Answer::Proxied {
                self.pending.insert(
                    id,
                    Pending {
                        route,
                        head_only: head.method == Method::Head,
                    },
                );
                return Ok(());
            }
        }
        if self.appliance {
            self.labels = crate::labels(&head);
        }
        self.answer(id, answer, date, out)
    }

    pub(crate) fn waiting_file(&self, stream: u32, ticket: u64) -> bool {
        Id::new(stream)
            .and_then(|id| self.files.get(&id))
            .is_some_and(|req| req.ticket == ticket)
    }

    pub(crate) fn fetched(
        &mut self,
        stream: u32,
        file: ferrgate_files::Fetched,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let Some(id) = Id::new(stream) else {
            return After::Open;
        };
        let Some(request) = self.files.remove(&id) else {
            return After::Open;
        };
        let result = self.answer(id, exchange::fetched(request, file, site), date, out);
        self.result(result, out)
    }

    pub(crate) fn answered(
        &mut self,
        stream_id: u32,
        bytes: &[u8],
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let Some(id) = Id::new(stream_id) else {
            return After::Open;
        };
        let Some(Pending { route, head_only }) = self.pending.remove(&id) else {
            return After::Open;
        };
        let upstreams = site
            .routes
            .get(route)
            .ok_or(502u16)
            .and_then(|r| proxy_response::decode(bytes, head_only, r.headers));
        let answer_is_upstreams = upstreams.is_ok();
        let answer = match upstreams {
            Ok(ready) => Answer::Ready(ready),
            Err(status) => exchange::refusal(status, site, head_only),
        };
        // A proxied reply is its upstream's to count, as over HTTP/1.1; the
        // appliance has no upstream but itself.
        let before =
            (answer_is_upstreams && !self.appliance).then_some((self.results, self.detail));
        let result = self.answer(id, answer, date, out);
        if let Some(before) = before {
            (self.results, self.detail) = before;
        }
        self.result(result, out)
    }

    fn fields_out<'a>(
        &mut self,
        id: Id,
        fields: impl IntoIterator<Item = FieldRef<'a>>,
        end: bool,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let mut block = Vec::new();
        self.encoder.encode(fields, &mut block);
        self.writer.headers(id, &block, end, out)?;
        Ok(())
    }

    fn answer(&mut self, id: Id, answer: Answer, date: &HttpDate, out: &mut Vec<u8>) -> Result<()> {
        let Answer::Ready(ready) = answer else {
            return Err(stream(id, Code::INTERNAL_ERROR));
        };
        let mut fields =
            multiplex::response(&ready, *date).map_err(|_| stream(id, Code::INTERNAL_ERROR))?;
        if self.appliance {
            fields.push(Field::new("alt-svc", r#"h3=":443"; ma=300"#));
        }
        let bytes = match ready.body {
            Payload::Bytes(bytes) if !ready.head_only => bytes,
            _ => Vec::new(),
        };
        let total = self.buffered.saturating_add(bytes.len());
        if total > self.room {
            return Err(stream(id, Code::ENHANCE_YOUR_CALM));
        }
        self.activity = self.now;
        self.fields_out(id, fields.iter().map(Field::as_ref), bytes.is_empty(), out)?;
        if self.appliance {
            let status = ready.response.status;
            self.access.push(status, core::mem::take(&mut self.labels));
        }
        crate::count_reply(ready.response.status, &mut self.detail, &mut self.results);
        if bytes.is_empty() {
            self.streams.sent(id, 0, true)?;
            return Ok(());
        }
        self.buffered = total;
        self.sending.insert(
            id,
            Output {
                bytes,
                offset: 0,
                began: self.now,
                progress: self.now,
            },
        );
        self.write(id, out)
    }

    fn flush(&mut self, out: &mut Vec<u8>) -> Result<()> {
        for id in self.sending.keys().copied().collect::<Vec<_>>() {
            self.write(id, out)?;
        }
        Ok(())
    }

    fn write(&mut self, id: Id, out: &mut Vec<u8>) -> Result<()> {
        let Some(body) = self.sending.get_mut(&id) else {
            return Ok(());
        };
        let credit = self.streams.writable(id).unwrap_or(0) as usize;
        if credit == 0 {
            return Ok(());
        }
        let next = body.offset.saturating_add(credit).min(body.bytes.len());
        let end = next == body.bytes.len();
        let data = body
            .bytes
            .get(body.offset..next)
            .ok_or_else(|| stream(id, Code::INTERNAL_ERROR))?;
        self.writer.data(id, data, end, out)?;
        self.streams.sent(id, data.len() as u32, end)?;
        body.offset = next;
        body.progress = self.now;
        self.activity = self.now;
        if end {
            self.forget(id);
        }
        Ok(())
    }
}
