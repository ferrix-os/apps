//! One client-initiated bidirectional HTTP/3 stream at the exchange.
//!
//! The transport delivers ordered bytes exactly once and calls
//! [`Request::finish`] only at QUIC FIN. Reset drops the request or pending
//! reply. Nothing fetches a file or forwards a request before FIN. The
//! transport owns stream admission, aggregate budgets, timers, control
//! streams, peer settings and flow control. This codec opens no listener.

use alloc::vec::Vec;

use ferrgate_http1::{Framing, HttpDate, Limits, RequestHead, response::Persist};
use ferrgate_http3::{Error as ProtocolError, Event, Field, Reader, Section, Settings, writer};

use crate::{
    MOST_BODY, Site, StreamId,
    exchange::{self, Answer, Payload},
    multiplex, proxy_response,
};

/// An input error and a local inability to answer have distinct scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Apply the HTTP/3 reader's stream or connection error.
    Peer(ProtocolError),
    /// Cannot encode a response under local or peer limits. End only this
    /// stream, never attribute an outgoing QPACK failure to the peer.
    Local,
    /// An insecure site or an internal identifier for the wrong exchange.
    Mismatch,
}

/// The transport writes `prefix`, then `body`, then FIN, respecting credit.
/// The body moves out of the exchange without copying it into a frame.
#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    /// Final response status, for request accounting.
    pub status: u16,
    /// The original QUIC request stream.
    pub stream: u64,
    /// HEADERS and the DATA frame's header if there is a body.
    pub prefix: Vec<u8>,
    /// Empty for HEAD and bodyless responses.
    pub body: Vec<u8>,
}

/// A complete request is dispatched exactly once.
#[derive(Debug)]
pub enum Outcome {
    /// A final response ready to send.
    Ready(Response),
    /// A proxy request is in flight.
    Pending(Pending),
}

/// A proxy reply retains both identifiers without narrowing a QUIC ID.
#[derive(Debug)]
pub struct Pending {
    stream: u64,
    id: StreamId,
    route: usize,
    head_only: bool,
}

impl Pending {
    /// The caller allocated this unique proxy key. Drop stale replies after
    /// reset and never recycle the key while a reply can still arrive.
    #[must_use]
    pub fn id(&self) -> StreamId {
        self.id
    }

    /// Complete a matching proxy reply using the same site generation as
    /// the request and the peer's current SETTINGS.
    pub fn answered(
        self,
        id: StreamId,
        bytes: &[u8],
        site: &Site<'_>,
        date: HttpDate,
        peer: Settings,
    ) -> Result<Response, Error> {
        if id != self.id || site.connection != id.connection || !site.tls {
            return Err(Error::Mismatch);
        }
        let decoded = site
            .routes
            .get(self.route)
            .ok_or(502_u16)
            .and_then(|route| proxy_response::decode(bytes, self.head_only, route.headers));
        let answer = match decoded {
            Ok(ready) => Answer::Ready(ready),
            Err(status) => exchange::refusal(status, site, self.head_only),
        };
        encode(self.stream, answer, date, peer)
    }
}

/// A bounded request in progress. At most [`MOST_BODY`] bytes are gathered,
/// even if Content-Length is missing. The reader independently checks all
/// framing and counts DATA, including data discarded after a refusal.
pub struct Request {
    stream: u64,
    reader: Reader,
    message: Message,
    failed: Option<Error>,
}

#[derive(Default)]
struct Message {
    head: Option<RequestHead>,
    head_only: bool,
    refused: Option<u16>,
    body: Vec<u8>,
}

impl Message {
    fn receive(&mut self, event: Event<'_>) -> Result<(), Error> {
        match event {
            Event::Headers(meta, fields) => {
                self.head_only = fields
                    .iter()
                    .any(|f| f.name == b":method" && f.value == b"HEAD");
                match multiplex::request(&fields) {
                    Err(400) => return Err(Error::Peer(ProtocolError::Message)),
                    Err(status) => self.refused = Some(status),
                    Ok(_) if meta.content_length.is_some_and(|n| n > MOST_BODY as u64) => {
                        self.refused = Some(413);
                    }
                    Ok(head) => self.head = Some(head),
                }
            }
            Event::Data(bytes) if self.refused.is_none() => {
                let needed = self.body.len().saturating_add(bytes.len());
                if needed > MOST_BODY {
                    self.refused = Some(413);
                    self.body = Vec::new();
                } else {
                    if needed > self.body.capacity() {
                        let target = self
                            .body
                            .capacity()
                            .saturating_mul(2)
                            .max(needed)
                            .min(MOST_BODY);
                        self.body
                            .try_reserve_exact(target.saturating_sub(self.body.len()))
                            .map_err(|_| Error::Local)?;
                    }
                    self.body.extend_from_slice(bytes);
                }
            }
            Event::Trailers(fields) => {
                multiplex::trailers(&fields).map_err(|_| Error::Peer(ProtocolError::Message))?;
            }
            Event::Data(_) | Event::Ignored(_) => (),
            Event::Settings(_) | Event::GoAway(_) => {
                return Err(Error::Peer(ProtocolError::Unexpected));
            }
        }
        Ok(())
    }
}

impl Request {
    /// Closed access labels after decoding the head.
    pub fn access_labels(&self) -> [u8; 2] {
        self.message
            .head
            .as_ref()
            .map(super::labels)
            .unwrap_or_default()
    }
    /// Accept only a 62-bit client-initiated bidirectional QUIC stream.
    pub fn new(stream: u64) -> Result<Self, Error> {
        if stream & 3 != 0 || stream >= 1_u64 << 62 {
            return Err(Error::Peer(ProtocolError::Id));
        }
        Ok(Self {
            stream,
            reader: Reader::request(false, Limits::DEFAULT.body),
            message: Message::default(),
            failed: None,
        })
    }

    /// Consume any fragment. Failure is terminal, including at a later FIN.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let result = self.reader.feed(bytes, |event| {
            if self.failed.is_none() {
                self.failed = self.message.receive(event).err();
            }
        });
        if let Err(error) = result {
            self.failed.get_or_insert(Error::Peer(error));
        }
        self.failed.map_or(Ok(()), Err)
    }

    /// Before FIN, authorize the requested upload against the route. An
    /// accepted expectation produces at most one interim HEADERS frame,
    /// without FIN. A rejected expectation results in 417 at FIN. This
    /// callback only gates 100 Continue. Apply route access policy to
    /// all requests, including those without an expectation.
    pub fn continue_response(
        &mut self,
        peer: Settings,
        authorize: impl FnOnce(&RequestHead) -> bool,
    ) -> Result<Option<Vec<u8>>, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        let Some(head) = &mut self.message.head else {
            return Ok(None);
        };
        if !head.expect_continue
            || self.message.refused.is_some()
            || !self.message.body.is_empty()
            || head.framing == Framing::Length(0)
        {
            return Ok(None);
        }
        if !authorize(head) {
            self.message.refused = Some(417);
            return Ok(None);
        }
        let mut interim = Vec::new();
        writer::headers(
            Section::Response {
                head: self.message.head_only,
                connect: false,
            },
            &[Field::new(":status", "100")],
            peer,
            &mut interim,
        )
        .map_err(|_| Error::Local)?;
        head.expect_continue = false;
        Ok(Some(interim))
    }

    /// Validate FIN before dispatch. The caller supplies an independent
    /// proxy key unique to this request.
    pub fn finish(
        self,
        id: StreamId,
        site: &Site<'_>,
        date: HttpDate,
        peer: Settings,
    ) -> Result<Outcome, Error> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        self.reader.finish().map_err(Error::Peer)?;
        if !site.tls || site.connection != id.connection {
            return Err(Error::Mismatch);
        }
        let Message {
            head,
            head_only,
            refused,
            body,
        } = self.message;
        let mut answer = if let Some(status) = refused {
            exchange::unread(status, None, site, head_only)
        } else {
            let mut head = head.ok_or(Error::Peer(ProtocolError::Incomplete))?;
            head.expect_continue = false;
            if head.framing == Framing::None && !body.is_empty() {
                head.framing = Framing::Length(body.len() as u64);
            }
            let mut answer = exchange::begin(&head, site);
            if let Answer::Gather { route } = answer {
                answer = exchange::proxy(&head, route, &body, site, id, Persist::KeepAlive);
                if answer == Answer::Proxied {
                    return Ok(Outcome::Pending(Pending {
                        stream: self.stream,
                        id,
                        route,
                        head_only,
                    }));
                }
            }
            answer
        };
        if let Answer::Ready(ready) = &mut answer {
            ready.head_only |= head_only;
        }
        encode(self.stream, answer, date, peer).map(Outcome::Ready)
    }
}

fn encode(stream: u64, answer: Answer, date: HttpDate, peer: Settings) -> Result<Response, Error> {
    let Answer::Ready(ready) = answer else {
        return Err(Error::Local);
    };
    let fields = multiplex::response(&ready, date).map_err(|_| Error::Local)?;
    let mut prefix = Vec::new();
    writer::headers(
        Section::Response {
            head: ready.head_only,
            connect: false,
        },
        &fields,
        peer,
        &mut prefix,
    )
    .map_err(|_| Error::Local)?;
    let body = match ready.body {
        Payload::Bytes(bytes) if !ready.head_only && !bytes.is_empty() => {
            if bytes.len() > ferrgate_files::wire::MOST_CONTENTS as usize {
                return Err(Error::Local);
            }
            writer::data_header(bytes.len() as u64, &mut prefix).map_err(|_| Error::Local)?;
            bytes
        }
        _ => Vec::new(),
    };
    Ok(Response {
        status: ready.response.status,
        stream,
        prefix,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Proxy, Route, Target};
    use ferrgate_files::{Fetch, Fetched, Files};
    use ferrgate_http1::response::Policy;
    use ferrgate_proto::Endpoint;
    use std::cell::Cell;

    const STREAM: u64 = (1_u64 << 62) - 4;
    const ID: StreamId = StreamId {
        connection: 7,
        stream: 19,
    };

    #[derive(Default)]
    struct Service {
        fetched: Cell<bool>,
        sent: Cell<Option<StreamId>>,
    }

    impl Files for Service {
        fn fetch(&self, _: &Fetch<'_>) -> Fetched {
            assert!(!self.fetched.replace(true));
            Fetched::Found {
                encoding: ferrgate_files::Encoding::Plain,
                content_type: "text/html".into(),
                etag: [b'a'; 34],
                contents: b"index".to_vec(),
            }
        }
    }

    impl Proxy for Service {
        fn send(
            &self,
            id: StreamId,
            head: &RequestHead,
            body: &[u8],
            _: &Endpoint,
            tls: bool,
            persist: Persist,
        ) -> bool {
            assert!(tls && !head.expect_continue);
            assert_eq!(persist, Persist::KeepAlive);
            assert_eq!(head.framing, Framing::Length(3));
            assert_eq!(body, b"a\0b");
            assert!(self.sent.replace(Some(id)).is_none());
            true
        }
    }

    impl Service {
        fn site<'a>(&'a self, routes: &'a [Route<'a>]) -> Site<'a> {
            Site {
                files: self,
                tls: true,
                policy: Policy::DEFAULT,
                hidden: false,
                routes,
                peer: Some(Endpoint {
                    address: [0; 16],
                    v6: false,
                    port: 40000,
                }),
                sni: None,
                redirect: false,
                limiter: None,
                log: None,
                connection: ID.connection,
            }
        }
    }

    fn wire(method: &str, extra: &[Field]) -> Vec<u8> {
        let mut fields = vec![
            Field::new(":method", method),
            Field::new(":scheme", "https"),
            Field::new(":authority", "example.org"),
            Field::new(":path", "/"),
        ];
        fields.extend_from_slice(extra);
        let mut bytes = vec![];
        writer::headers(
            Section::Request {
                extended_connect: false,
            },
            &fields,
            Settings::default(),
            &mut bytes,
        )
        .unwrap();
        bytes
    }

    fn decode(response: Response, head: bool, status: u16, expected: &[u8]) -> Vec<Field> {
        assert_eq!(response.stream, STREAM);
        let mut reader = Reader::response(head, false, 1024);
        let mut headers = vec![];
        let mut body = vec![];
        let mut data = false;
        for chunk in response.prefix.chunks(1).chain(response.body.chunks(1)) {
            reader
                .feed(chunk, |event| match event {
                    Event::Headers(meta, fields) => {
                        assert_eq!(meta.status, Some(status));
                        headers = fields;
                    }
                    Event::Data(bytes) => {
                        body.extend_from_slice(bytes);
                        data = true;
                    }
                    _ => panic!("unexpected event"),
                })
                .unwrap();
        }
        reader.finish().unwrap();
        assert_eq!(body, expected);
        assert_eq!(data, !expected.is_empty());
        headers
    }

    fn has(fields: &[Field], name: &str, value: &str) -> bool {
        fields
            .iter()
            .any(|f| f.name == name.as_bytes() && f.value == value.as_bytes())
    }

    fn finish(req: Request, site: &Site<'_>) -> Result<Outcome, Error> {
        req.finish(ID, site, HttpDate::from_unix(0), Settings::default())
    }

    #[test]
    fn only_client_bidirectional_streams_on_a_tls_site() {
        for id in [1, 2, 3, 1 << 62, u64::MAX] {
            assert!(matches!(
                Request::new(id),
                Err(Error::Peer(ProtocolError::Id))
            ));
        }
        let service = Service::default();
        for (tls, connection) in [(false, ID.connection), (true, 999)] {
            let mut req = Request::new(0).unwrap();
            req.feed(&wire("GET", &[])).unwrap();
            let site = Site {
                tls,
                connection,
                ..service.site(&[])
            };
            assert_eq!(finish(req, &site).unwrap_err(), Error::Mismatch);
        }
        assert!(!service.fetched.get());
    }

    #[test]
    fn get_and_head_at_every_split_fetch_only_after_fin() {
        for method in ["GET", "HEAD"] {
            let mut input = wire(method, &[]);
            input.extend_from_slice(&[0x21, 1, 0xff]);
            writer::headers(
                Section::Trailers,
                &[Field::new("x-note", "ok")],
                Settings::default(),
                &mut input,
            )
            .unwrap();
            for split in 0..=input.len() {
                let service = Service::default();
                let mut req = Request::new(STREAM).unwrap();
                let (a, b) = input.split_at(split);
                req.feed(a).unwrap();
                req.feed(b).unwrap();
                assert!(!service.fetched.get());
                let Outcome::Ready(reply) = finish(req, &service.site(&[])).unwrap() else {
                    panic!()
                };
                assert!(service.fetched.get());
                let fields = decode(
                    reply,
                    method == "HEAD",
                    200,
                    if method == "HEAD" { b"" } else { b"index" },
                );
                assert!(has(&fields, "date", "Thu, 01 Jan 1970 00:00:00 GMT"));
                assert!(has(&fields, "content-length", "5"));
                assert!(has(&fields, "x-content-type-options", "nosniff"));
                assert!(has(
                    &fields,
                    "strict-transport-security",
                    "max-age=31536000; includeSubDomains"
                ));
            }
        }
    }

    #[test]
    fn reset_short_extra_and_truncated_bodies_never_dispatch() {
        let service = Service::default();
        let site = service.site(&[]);
        let mut req = Request::new(STREAM).unwrap();
        req.feed(&wire("GET", &[])).unwrap();
        drop(req);
        for (suffix, error) in [
            (&b"\x00\x01a"[..], ProtocolError::Message),
            (&b"\x00\x03abc"[..], ProtocolError::Message),
            (&b"\x00\x02a"[..], ProtocolError::Frame),
        ] {
            let mut req = Request::new(STREAM).unwrap();
            req.feed(&wire("GET", &[Field::new("content-length", "2")]))
                .unwrap();
            if let Err(failure) = req.feed(suffix) {
                assert_eq!(failure, Error::Peer(error));
                assert_eq!(req.feed(&[]), Err(failure));
            }
            assert_eq!(finish(req, &site).unwrap_err(), Error::Peer(error));
        }
        let mut req = Request::new(STREAM).unwrap();
        let mut input = wire("GET", &[]);
        writer::headers(
            Section::Trailers,
            &[Field::new("content-type", "bogus")],
            Settings::default(),
            &mut input,
        )
        .unwrap();
        let error = Error::Peer(ProtocolError::Message);
        assert_eq!(req.feed(&input), Err(error));
        assert_eq!(finish(req, &site).unwrap_err(), error);
        assert!(!service.fetched.get());
    }

    #[test]
    fn body_limit_and_outgoing_settings_do_not_grow_buffers() {
        let service = Service::default();
        let site = service.site(&[]);
        for declared in [true, false] {
            let count = MOST_BODY.saturating_add(1);
            let extra = [Field::new("content-length", count.to_string())];
            let mut input = wire("HEAD", if declared { &extra } else { &[] });
            writer::data_header(count as u64, &mut input).unwrap();
            input.extend_from_slice(&vec![0; count]);
            let mut req = Request::new(STREAM).unwrap();
            for part in input.chunks(127) {
                req.feed(part).unwrap();
                assert!(req.message.body.len() <= MOST_BODY);
            }
            let Outcome::Ready(reply) = finish(req, &site).unwrap() else {
                panic!()
            };
            decode(reply, true, 413, b"");
        }
        assert!(!service.fetched.get());
        let mut req = Request::new(STREAM).unwrap();
        req.feed(&wire("GET", &[])).unwrap();
        let peer = Settings {
            max_field_section_size: Some(1),
            ..Settings::default()
        };
        assert_eq!(
            req.finish(ID, &site, HttpDate::NO_CLOCK, peer).unwrap_err(),
            Error::Local
        );
    }

    #[test]
    fn rejected_expectation_does_not_dispatch_even_if_data_arrives() {
        let service = Service::default();
        let mut req = Request::new(STREAM).unwrap();
        req.feed(&wire("HEAD", &[Field::new("expect", "100-continue")]))
            .unwrap();
        let peer = Settings::default();
        assert!(req.continue_response(peer, |_| false).unwrap().is_none());
        assert!(req.continue_response(peer, |_| true).unwrap().is_none());
        req.feed(b"\0\x01x").unwrap();
        let Outcome::Ready(reply) = finish(req, &service.site(&[])).unwrap() else {
            panic!()
        };
        decode(reply, true, 417, b"");
        assert!(!service.fetched.get());
    }

    #[test]
    fn proxy_waits_for_fin_and_keeps_distinct_ids_and_framing() {
        let service = Service::default();
        let routes = [Route {
            hosts: &["example.org".into()],
            prefix: &[],
            strip: &[],
            headers: &[("x-route".into(), "ok".into())],
            target: Target::Proxy(&service),
        }];
        let site = service.site(&routes);
        let mut req = Request::new(STREAM).unwrap();
        for byte in wire("POST", &[Field::new("expect", "100-continue")]).chunks(1) {
            req.feed(byte).unwrap();
        }
        let peer = Settings::default();
        let interim = req.continue_response(peer, |_| true).unwrap().unwrap();
        let mut reader = Reader::response(false, false, 1024);
        let mut status = None;
        reader
            .feed(&interim, |event| {
                if let Event::Headers(meta, _) = event {
                    status = meta.status;
                }
            })
            .unwrap();
        assert_eq!(status, Some(100));
        assert!(req.continue_response(peer, |_| true).unwrap().is_none());
        req.feed(b"\0\x01a\0\x02\0b").unwrap();
        assert_eq!(service.sent.get(), None);
        let Outcome::Pending(pending) = finish(req, &site).unwrap() else {
            panic!()
        };
        assert_eq!(service.sent.get(), Some(ID));
        assert_eq!(pending.id(), ID);
        let response = pending
            .answered(
                ID,
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nhey\r\n0\r\n\r\n",
                &site,
                HttpDate::from_unix(0),
                peer,
            )
            .unwrap();
        let fields = decode(response, false, 200, b"hey");
        assert!(has(&fields, "x-route", "ok"));
        assert!(has(&fields, "content-length", "3"));
    }

    #[test]
    fn wrong_proxy_key_and_malformed_reply_are_not_forwarded() {
        let service = Service::default();
        let routes = [Route {
            hosts: &[],
            prefix: &[],
            strip: &[],
            headers: &[],
            target: Target::Proxy(&service),
        }];
        let site = service.site(&routes);
        let respond = |id| {
            let pending = Pending {
                stream: STREAM,
                id: ID,
                route: 0,
                head_only: true,
            };
            pending.answered(
                id,
                b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\nextra",
                &site,
                HttpDate::NO_CLOCK,
                Settings::default(),
            )
        };
        assert_eq!(respond(StreamId { stream: 20, ..ID }), Err(Error::Mismatch));
        decode(respond(ID).unwrap(), true, 502, b"");
    }
}
