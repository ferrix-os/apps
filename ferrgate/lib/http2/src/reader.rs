//! The frame reader: a value fed a client's bytes and asked for events
//! (`docs/PROTOCOLS.md` §1 rule 1).
//!
//! It reads the client's connection preface (RFC 9113 §3.4), then frames
//! (§4.1). Of each frame it reads the 9-byte header first, and checks the
//! length against our `SETTINGS_MAX_FRAME_SIZE` before anything else (§4.2):
//! no payload byte is taken for a frame that is too long. Payloads are not
//! buffered. DATA and field block fragments go out as slices of the input,
//! as they arrive; the fixed payloads of the control frames (at most 8 bytes
//! at a time) go through scratch; a SETTINGS frame is read 6 bytes at a time
//! and a GOAWAY's debug data kept only up to [`GoAwayDebug::KEPT`] bytes.

use crate::error::{H2Error, Reason};
use crate::frame::{
    ErrorCode, FrameType, GoAwayDebug, HEADER_LEN, Priority, Settings, StreamId, flags,
};
use crate::limits::Limits;

/// The client's connection preface: `PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`, 24
/// bytes (RFC 9113 §3.4).
pub const PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// What the reader says of the input it was given.
///
/// A frame is one event or several: DATA is a [`Event::DataStart`], its data
/// in [`Event::Data`] pieces and a [`Event::DataEnd`]; a field block is a
/// [`Event::HeadersStart`], a [`Event::Continuation`] at each CONTINUATION
/// frame, its bytes in [`Event::HeaderFragment`] pieces as they arrive, and
/// a [`Event::HeadersEnd`]. How the pieces are cut depends on how the input
/// was; everything else does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event<'a> {
    /// Everything given was read; more is needed.
    NeedMore,
    /// The client's preface was read (§3.4). Its SETTINGS frame comes next.
    Preface,
    /// A DATA frame's header (§6.1): `flow_len` is what flow control counts
    /// (the whole payload, padding included), `data_len` the data in it.
    DataStart {
        /// Its stream.
        stream: StreamId,
        /// The bytes flow control counts.
        flow_len: u32,
        /// The bytes of data.
        data_len: u32,
        /// Whether `END_STREAM` is set.
        end_stream: bool,
    },
    /// Some of a DATA frame's data, never empty.
    Data {
        /// Its stream.
        stream: StreamId,
        /// The data.
        data: &'a [u8],
    },
    /// A DATA frame ended.
    DataEnd {
        /// Its stream.
        stream: StreamId,
        /// Whether `END_STREAM` is set: the stream's last frame.
        end_stream: bool,
    },
    /// A HEADERS frame's header and fields (§6.2): a field block starts.
    HeadersStart {
        /// Its stream.
        stream: StreamId,
        /// Whether `END_STREAM` is set.
        end_stream: bool,
        /// The deprecated priority fields, when present (§5.3.2).
        priority: Option<Priority>,
        /// The bytes of field block in this frame.
        fragment_len: u32,
    },
    /// A CONTINUATION frame's header (§6.10): the block goes on.
    Continuation {
        /// Its stream, the block's.
        stream: StreamId,
        /// The bytes of field block in this frame.
        fragment_len: u32,
    },
    /// Some of a field block, never empty: opaque to this layer, for the
    /// HPACK decoder.
    HeaderFragment {
        /// Its stream.
        stream: StreamId,
        /// The bytes.
        fragment: &'a [u8],
    },
    /// The field block ended (`END_HEADERS`).
    HeadersEnd {
        /// Its stream.
        stream: StreamId,
        /// Whether its HEADERS frame had `END_STREAM`.
        end_stream: bool,
    },
    /// A PRIORITY frame (§6.3): read, to be counted, and ignored.
    Priority {
        /// Its stream.
        stream: StreamId,
        /// Its fields.
        priority: Priority,
    },
    /// A RST_STREAM frame (§6.4).
    RstStream {
        /// The stream reset.
        stream: StreamId,
        /// Why.
        code: ErrorCode,
    },
    /// A SETTINGS frame (§6.5), each value checked; it is owed an ACK.
    Settings(Settings),
    /// A SETTINGS acknowledgement.
    SettingsAck,
    /// A PING (§6.7), owed a PING ACK with the same data.
    Ping([u8; 8]),
    /// A PING acknowledgement.
    PingAck([u8; 8]),
    /// A GOAWAY (§6.8).
    GoAway {
        /// The last stream the client processed, or might.
        last_stream: StreamId,
        /// Why.
        code: ErrorCode,
        /// The start of its debug data.
        debug: GoAwayDebug,
    },
    /// A WINDOW_UPDATE (§6.9), its increment not zero.
    WindowUpdate {
        /// Its stream, or 0 for the connection.
        stream: StreamId,
        /// The increment, 1 to 2^31-1.
        increment: u32,
    },
    /// A frame of a type this reader does not know, skipped (§5.5).
    Unknown {
        /// Its type byte.
        kind: u8,
        /// Its flags.
        flags: u8,
        /// Its stream.
        stream: StreamId,
        /// Its payload's length.
        len: u32,
    },
    /// A stream error (§5.4.2): reset that stream; reading goes on.
    StreamError(H2Error),
    /// A connection error (§5.4.1): send GOAWAY and close. The reader reads
    /// nothing more and says this again if asked.
    Error(H2Error),
}

/// A frame's header (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    len: u32,
    kind: FrameType,
    flags: u8,
    stream: StreamId,
}

impl Header {
    fn parse(bytes: [u8; HEADER_LEN]) -> Header {
        let [l0, l1, l2, kind, flags, s0, s1, s2, s3] = bytes;
        Header {
            len: u32::from_be_bytes([0, l0, l1, l2]),
            kind: FrameType::from_byte(kind),
            flags,
            stream: StreamId::from_wire(u32::from_be_bytes([s0, s1, s2, s3])),
        }
    }

    const fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

/// Where in a frame's payload the reader is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// DATA or HEADERS with `PADDED`: the pad length byte.
    PadLength,
    /// HEADERS with `PRIORITY`: its 5 bytes into scratch.
    PriorityFields,
    /// DATA's data or a field block fragment, then `pad` bytes of padding.
    Body,
    /// The padding.
    Padding,
    /// A fixed payload of `need` bytes into scratch.
    Fixed(u8),
    /// SETTINGS entries, 6 bytes at a time.
    Settings,
    /// GOAWAY's debug data.
    GoAwayDebug,
    /// Bytes read and dropped: an unknown frame, or one a stream error
    /// was reported for.
    Skip,
}

/// The frame being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Current {
    header: Header,
    /// Payload bytes not yet taken.
    left: u32,
    /// Padding bytes at the payload's end.
    pad: u32,
    part: Part,
}

/// The field block open, between a HEADERS without `END_HEADERS` and the
/// frame that ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block {
    stream: StreamId,
    end_stream: bool,
    continuations: u32,
    bytes: u32,
}

/// Where the reader is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// This many bytes of the preface matched.
    Preface(u8),
    /// Reading a frame header.
    Header,
    /// Reading the payload of [`FrameReader::current`].
    Payload,
    /// A connection error; nothing more is read.
    Failed(H2Error),
}

/// What one turn of the reader did.
enum Turn<'a> {
    /// It has an event.
    Event(Event<'a>),
    /// It moved on; ask again.
    Again,
    /// It needs bytes and was given none.
    Starved,
}

/// The server's reader of one connection: the client's preface, then frames
/// one after another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameReader {
    limits: Limits,
    phase: Phase,
    /// The frame header so far.
    head: [u8; HEADER_LEN],
    head_len: u8,
    /// Whether the next frame is the first: the preface's SETTINGS.
    first: bool,
    current: Current,
    /// The bytes of a fixed payload so far.
    scratch: [u8; 8],
    scratch_len: u8,
    settings: Settings,
    goaway: (StreamId, ErrorCode, GoAwayDebug),
    block: Option<Block>,
}

impl FrameReader {
    /// A reader of a connection held to `limits`, expecting the preface.
    #[must_use]
    pub const fn new(limits: Limits) -> FrameReader {
        let header = Header {
            len: 0,
            kind: FrameType::Data,
            flags: 0,
            stream: StreamId::ZERO,
        };
        FrameReader {
            limits,
            phase: Phase::Preface(0),
            head: [0; HEADER_LEN],
            head_len: 0,
            first: true,
            current: Current {
                header,
                left: 0,
                pad: 0,
                part: Part::Skip,
            },
            scratch: [0; 8],
            scratch_len: 0,
            settings: Settings {
                header_table_size: None,
                enable_push: None,
                max_concurrent_streams: None,
                initial_window_size: None,
                max_frame_size: None,
                max_header_list_size: None,
                enable_connect_protocol: None,
            },
            goaway: (StreamId::ZERO, ErrorCode::NO_ERROR, GoAwayDebug::EMPTY),
            block: None,
        }
    }

    /// Its limits.
    #[must_use]
    pub const fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Whether a field block is open: HEADERS read without `END_HEADERS`,
    /// and its CONTINUATIONs not yet ended.
    #[must_use]
    pub const fn in_header_block(&self) -> bool {
        self.block.is_some()
    }

    /// Whether it is between frames: the preface read, nothing of a next
    /// frame read, and no field block open.
    #[must_use]
    pub const fn between_frames(&self) -> bool {
        matches!(self.phase, Phase::Header) && self.head_len == 0 && self.block.is_none()
    }

    /// The connection error it stopped at, if any.
    #[must_use]
    pub const fn error(&self) -> Option<H2Error> {
        match self.phase {
            Phase::Failed(error) => Some(error),
            _ => None,
        }
    }

    /// Read from `input`: how many bytes were taken, and what they gave.
    /// [`Event::NeedMore`] takes all of it; call again with what is left
    /// after any other event.
    pub fn advance<'a>(&mut self, input: &'a [u8]) -> (usize, Event<'a>) {
        let mut taken = 0usize;
        loop {
            let rest = input.get(taken..).unwrap_or(&[]);
            let (used, turn) = self.turn(rest);
            taken = taken.saturating_add(used);
            match turn {
                Turn::Event(event) => return (taken, event),
                Turn::Again => {}
                Turn::Starved => return (input.len(), Event::NeedMore),
            }
        }
    }

    fn fail<'a>(&mut self, error: H2Error) -> Turn<'a> {
        self.phase = Phase::Failed(error);
        Turn::Event(Event::Error(error))
    }

    fn turn<'a>(&mut self, rest: &'a [u8]) -> (usize, Turn<'a>) {
        match self.phase {
            Phase::Failed(error) => (0, Turn::Event(Event::Error(error))),
            Phase::Preface(matched) => self.preface(matched, rest),
            Phase::Header => self.header(rest),
            Phase::Payload => self.payload(rest),
        }
    }

    /// The preface, matched as far as the bytes go (§3.4): anything else is
    /// `PROTOCOL_ERROR`.
    fn preface<'a>(&mut self, matched: u8, rest: &'a [u8]) -> (usize, Turn<'a>) {
        if rest.is_empty() {
            return (0, Turn::Starved);
        }
        let want = PREFACE.get(usize::from(matched)..).unwrap_or(&[]);
        let n = want.len().min(rest.len());
        if rest.get(..n) != want.get(..n) {
            let error = H2Error::connection(ErrorCode::PROTOCOL_ERROR, Reason::BadPreface);
            return (n, self.fail(error));
        }
        let matched = usize::from(matched).saturating_add(n);
        if matched >= PREFACE.len() {
            self.phase = Phase::Header;
            return (n, Turn::Event(Event::Preface));
        }
        self.phase = Phase::Preface(u8::try_from(matched).unwrap_or(u8::MAX));
        (n, Turn::Again)
    }

    fn header<'a>(&mut self, rest: &'a [u8]) -> (usize, Turn<'a>) {
        if rest.is_empty() {
            return (0, Turn::Starved);
        }
        let have = usize::from(self.head_len);
        let room = self.head.get_mut(have..).unwrap_or(&mut []);
        let n = room.len().min(rest.len());
        if let (Some(to), Some(from)) = (room.get_mut(..n), rest.get(..n)) {
            to.copy_from_slice(from);
        }
        let have = have.saturating_add(n);
        if have < HEADER_LEN {
            self.head_len = u8::try_from(have).unwrap_or(u8::MAX);
            return (n, Turn::Again);
        }
        self.head_len = 0;
        let header = Header::parse(self.head);
        match self.begin(header) {
            Ok(Some(event)) => (n, Turn::Event(event)),
            Ok(None) => (n, Turn::Again),
            Err(error) => (n, self.fail(error)),
        }
    }

    /// Start reading `header`'s payload part.
    fn start(&mut self, header: Header, part: Part) {
        self.current = Current {
            header,
            left: header.len,
            pad: 0,
            part,
        };
        self.scratch_len = 0;
        self.phase = Phase::Payload;
    }

    /// A frame's header is read: check it, before any of its payload is.
    fn begin<'a>(&mut self, header: Header) -> Result<Option<Event<'a>>, H2Error> {
        let conn = |code, reason| H2Error::connection(code, reason);
        let protocol = |reason| conn(ErrorCode::PROTOCOL_ERROR, reason);
        let size = || conn(ErrorCode::FRAME_SIZE_ERROR, Reason::FrameSize);

        // §4.2: longer than we advertised is FRAME_SIZE_ERROR, before a byte
        // of it is taken.
        if header.len > self.limits.max_frame_size {
            return Err(conn(ErrorCode::FRAME_SIZE_ERROR, Reason::FrameTooLarge));
        }
        // §3.4: the preface is followed by a SETTINGS frame (not an ACK:
        // nothing has been sent to acknowledge).
        if self.first {
            self.first = false;
            if header.kind != FrameType::Settings || header.has(flags::ACK) {
                return Err(protocol(Reason::PrefaceNotSettings));
            }
        }
        // §4.3, §6.2, §6.10: inside a field block only CONTINUATION on its
        // stream may come.
        if let Some(block) = self.block {
            if header.kind != FrameType::Continuation {
                return Err(protocol(Reason::HeaderBlockInterrupted));
            }
            if header.stream != block.stream {
                return Err(protocol(Reason::ContinuationStream));
            }
        }
        let on_stream = || {
            if header.stream.is_zero() {
                Err(protocol(Reason::StreamZero))
            } else {
                Ok(())
            }
        };
        let on_zero = || {
            if header.stream.is_zero() {
                Ok(())
            } else {
                Err(protocol(Reason::StreamNotZero))
            }
        };
        let stream = header.stream;
        match header.kind {
            FrameType::Data => {
                on_stream()?;
                if header.has(flags::PADDED) {
                    // The pad length is mandatory when PADDED is set (§4.2).
                    if header.len == 0 {
                        return Err(size());
                    }
                    self.start(header, Part::PadLength);
                    return Ok(None);
                }
                self.start(header, Part::Body);
                Ok(Some(Event::DataStart {
                    stream,
                    flow_len: header.len,
                    data_len: header.len,
                    end_stream: header.has(flags::END_STREAM),
                }))
            }
            FrameType::Headers => {
                on_stream()?;
                if header.has(flags::PADDED) {
                    if header.len == 0 {
                        return Err(size());
                    }
                    self.start(header, Part::PadLength);
                    return Ok(None);
                }
                if header.has(flags::PRIORITY) {
                    if header.len < 5 {
                        return Err(size());
                    }
                    self.start(header, Part::PriorityFields);
                    return Ok(None);
                }
                self.start(header, Part::Body);
                self.open_block(header, None, header.len).map(Some)
            }
            FrameType::Priority => {
                on_stream()?;
                if header.len != 5 {
                    // §6.3: a stream error; the payload is skipped.
                    self.start(header, Part::Skip);
                    return Ok(Some(Event::StreamError(H2Error::stream(
                        ErrorCode::FRAME_SIZE_ERROR,
                        stream,
                        Reason::FrameSize,
                    ))));
                }
                self.start(header, Part::Fixed(5));
                Ok(None)
            }
            FrameType::RstStream => {
                on_stream()?;
                if header.len != 4 {
                    return Err(size());
                }
                self.start(header, Part::Fixed(4));
                Ok(None)
            }
            FrameType::Settings => {
                on_zero()?;
                if header.has(flags::ACK) {
                    if header.len != 0 {
                        return Err(size());
                    }
                    self.phase = Phase::Header;
                    return Ok(Some(Event::SettingsAck));
                }
                if !header.len.is_multiple_of(6) {
                    return Err(size());
                }
                self.settings = Settings::default();
                self.start(header, Part::Settings);
                Ok(None)
            }
            // §8.4: a client cannot push; we send ENABLE_PUSH = 0 besides.
            FrameType::PushPromise => Err(protocol(Reason::PushPromise)),
            FrameType::Ping => {
                on_zero()?;
                if header.len != 8 {
                    return Err(size());
                }
                self.start(header, Part::Fixed(8));
                Ok(None)
            }
            FrameType::GoAway => {
                on_zero()?;
                if header.len < 8 {
                    return Err(size());
                }
                self.start(header, Part::Fixed(8));
                Ok(None)
            }
            FrameType::WindowUpdate => {
                if header.len != 4 {
                    return Err(size());
                }
                self.start(header, Part::Fixed(4));
                Ok(None)
            }
            FrameType::Continuation => {
                on_stream()?;
                let Some(mut block) = self.block else {
                    return Err(protocol(Reason::UnexpectedContinuation));
                };
                block.continuations = block.continuations.saturating_add(1);
                if block.continuations > self.limits.continuation_frames {
                    return Err(conn(
                        ErrorCode::ENHANCE_YOUR_CALM,
                        Reason::ContinuationFlood,
                    ));
                }
                block.bytes = self.count_block(block.bytes, header.len)?;
                self.block = Some(block);
                self.start(header, Part::Body);
                Ok(Some(Event::Continuation {
                    stream,
                    fragment_len: header.len,
                }))
            }
            // §5.5: an unknown type is discarded. Its length was checked
            // above, and its payload is skipped, not kept.
            FrameType::Unknown(kind) => {
                self.start(header, Part::Skip);
                Ok(Some(Event::Unknown {
                    kind,
                    flags: header.flags,
                    stream,
                    len: header.len,
                }))
            }
        }
    }

    /// Add `more` bytes to a field block of `bytes`, within the limit.
    fn count_block(&self, bytes: u32, more: u32) -> Result<u32, H2Error> {
        match bytes.checked_add(more) {
            Some(total) if total <= self.limits.max_header_block => Ok(total),
            _ => Err(H2Error::connection(
                ErrorCode::ENHANCE_YOUR_CALM,
                Reason::HeaderBlockTooLarge,
            )),
        }
    }

    /// HEADERS' fields are read: open its field block.
    fn open_block<'a>(
        &mut self,
        header: Header,
        priority: Option<Priority>,
        fragment_len: u32,
    ) -> Result<Event<'a>, H2Error> {
        let bytes = self.count_block(0, fragment_len)?;
        let end_stream = header.has(flags::END_STREAM);
        self.block = Some(Block {
            stream: header.stream,
            end_stream,
            continuations: 0,
            bytes,
        });
        Ok(Event::HeadersStart {
            stream: header.stream,
            end_stream,
            priority,
            fragment_len,
        })
    }

    /// Take up to `need` bytes into scratch: whether it holds them all.
    fn fill(&mut self, need: u8, rest: &[u8]) -> (usize, bool) {
        let have = usize::from(self.scratch_len);
        let need = usize::from(need);
        let n = need.saturating_sub(have).min(rest.len());
        let to = self.scratch.get_mut(have..have.saturating_add(n));
        if let (Some(to), Some(from)) = (to, rest.get(..n)) {
            to.copy_from_slice(from);
        }
        let have = have.saturating_add(n);
        self.scratch_len = u8::try_from(have).unwrap_or(u8::MAX);
        self.take(n);
        (n, have >= need)
    }

    /// `n` payload bytes were taken.
    fn take(&mut self, n: usize) {
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        self.current.left = self.current.left.saturating_sub(n);
    }

    fn scratch<const N: usize>(&self) -> [u8; N] {
        let mut out = [0u8; N];
        if let Some(from) = self.scratch.get(..N) {
            out.copy_from_slice(from);
        }
        out
    }

    fn payload<'a>(&mut self, rest: &'a [u8]) -> (usize, Turn<'a>) {
        let current = self.current;
        let header = current.header;
        match current.part {
            Part::PadLength => {
                let Some(&pad) = rest.first() else {
                    return (0, Turn::Starved);
                };
                self.take(1);
                let pad = u32::from(pad);
                // §6.1, §6.2: padding as long as the payload or longer.
                if pad >= header.len {
                    let error = H2Error::connection(ErrorCode::PROTOCOL_ERROR, Reason::BadPadding);
                    return (1, self.fail(error));
                }
                self.current.pad = pad;
                let left = self.current.left;
                let body = left.saturating_sub(pad);
                if header.kind == FrameType::Data {
                    self.current.part = Part::Body;
                    return (
                        1,
                        Turn::Event(Event::DataStart {
                            stream: header.stream,
                            flow_len: header.len,
                            data_len: body,
                            end_stream: header.has(flags::END_STREAM),
                        }),
                    );
                }
                if header.has(flags::PRIORITY) {
                    // The priority fields must fit before the padding.
                    if body < 5 {
                        let error =
                            H2Error::connection(ErrorCode::PROTOCOL_ERROR, Reason::BadPadding);
                        return (1, self.fail(error));
                    }
                    self.current.part = Part::PriorityFields;
                    return (1, Turn::Again);
                }
                self.current.part = Part::Body;
                match self.open_block(header, None, body) {
                    Ok(event) => (1, Turn::Event(event)),
                    Err(error) => (1, self.fail(error)),
                }
            }
            Part::PriorityFields => {
                let (n, done) = self.fill(5, rest);
                if !done {
                    return (n, if n == 0 { Turn::Starved } else { Turn::Again });
                }
                let priority = Priority::from_bytes(self.scratch());
                let body = self.current.left.saturating_sub(self.current.pad);
                self.current.part = Part::Body;
                match self.open_block(header, Some(priority), body) {
                    Ok(event) => (n, Turn::Event(event)),
                    Err(error) => (n, self.fail(error)),
                }
            }
            Part::Body => {
                let body = current.left.saturating_sub(current.pad);
                if body == 0 {
                    self.current.part = Part::Padding;
                    return (0, Turn::Again);
                }
                if rest.is_empty() {
                    return (0, Turn::Starved);
                }
                let n = usize::try_from(body).unwrap_or(usize::MAX).min(rest.len());
                let bytes = rest.get(..n).unwrap_or(&[]);
                self.take(n);
                let stream = header.stream;
                let event = if header.kind == FrameType::Data {
                    Event::Data {
                        stream,
                        data: bytes,
                    }
                } else {
                    Event::HeaderFragment {
                        stream,
                        fragment: bytes,
                    }
                };
                (n, Turn::Event(event))
            }
            Part::Padding => {
                if current.left == 0 {
                    return (0, self.finish());
                }
                if rest.is_empty() {
                    return (0, Turn::Starved);
                }
                let n = usize::try_from(current.left)
                    .unwrap_or(usize::MAX)
                    .min(rest.len());
                let padding = rest.get(..n).unwrap_or(&[]);
                self.take(n);
                // §6.1, §6.2: a receiver MAY treat non-zero padding as a
                // connection error. Reject, never repair (§1 rule 4).
                if padding.iter().any(|&byte| byte != 0) {
                    let error =
                        H2Error::connection(ErrorCode::PROTOCOL_ERROR, Reason::PaddingNotZero);
                    return (n, self.fail(error));
                }
                (n, Turn::Again)
            }
            Part::Fixed(need) => {
                let (n, done) = self.fill(need, rest);
                if !done {
                    return (n, if n == 0 { Turn::Starved } else { Turn::Again });
                }
                (n, self.fixed(header))
            }
            Part::Settings => {
                if current.left == 0 && self.scratch_len == 0 {
                    return (0, self.finish());
                }
                let (n, done) = self.fill(6, rest);
                if !done {
                    return (n, if n == 0 { Turn::Starved } else { Turn::Again });
                }
                self.scratch_len = 0;
                let [i0, i1, v0, v1, v2, v3] = self.scratch::<6>();
                let id = u16::from_be_bytes([i0, i1]);
                let value = u32::from_be_bytes([v0, v1, v2, v3]);
                match self.settings.apply(id, value) {
                    Ok(()) => (n, Turn::Again),
                    Err(error) => (n, self.fail(error)),
                }
            }
            Part::GoAwayDebug | Part::Skip => {
                if current.left == 0 {
                    return (0, self.finish());
                }
                if rest.is_empty() {
                    return (0, Turn::Starved);
                }
                let n = usize::try_from(current.left)
                    .unwrap_or(usize::MAX)
                    .min(rest.len());
                if current.part == Part::GoAwayDebug {
                    self.goaway.2.push(rest.get(..n).unwrap_or(&[]));
                }
                self.take(n);
                (n, Turn::Again)
            }
        }
    }

    /// A fixed payload is in scratch.
    fn fixed<'a>(&mut self, header: Header) -> Turn<'a> {
        let stream = header.stream;
        self.phase = Phase::Header;
        let event = match header.kind {
            FrameType::Priority => Event::Priority {
                stream,
                priority: Priority::from_bytes(self.scratch()),
            },
            FrameType::RstStream => Event::RstStream {
                stream,
                code: ErrorCode(u32::from_be_bytes(self.scratch())),
            },
            FrameType::Ping if header.has(flags::ACK) => Event::PingAck(self.scratch()),
            FrameType::Ping => Event::Ping(self.scratch()),
            FrameType::GoAway => {
                let [a, b, c, d, e, f, g, h] = self.scratch::<8>();
                self.goaway = (
                    StreamId::from_wire(u32::from_be_bytes([a, b, c, d])),
                    ErrorCode(u32::from_be_bytes([e, f, g, h])),
                    GoAwayDebug::EMPTY,
                );
                self.current.part = Part::GoAwayDebug;
                self.phase = Phase::Payload;
                return Turn::Again;
            }
            FrameType::WindowUpdate => {
                // §6.9: the reserved bit is ignored.
                let increment = u32::from_be_bytes(self.scratch()) & 0x7fff_ffff;
                if increment == 0 {
                    // §6.9: a stream error on a stream, a connection error
                    // on the connection's window.
                    if stream.is_zero() {
                        let error =
                            H2Error::connection(ErrorCode::PROTOCOL_ERROR, Reason::ZeroIncrement);
                        return self.fail(error);
                    }
                    Event::StreamError(H2Error::stream(
                        ErrorCode::PROTOCOL_ERROR,
                        stream,
                        Reason::ZeroIncrement,
                    ))
                } else {
                    Event::WindowUpdate { stream, increment }
                }
            }
            _ => return Turn::Again,
        };
        Turn::Event(event)
    }

    /// A payload is all taken: the frame's last event, and the next header.
    fn finish<'a>(&mut self) -> Turn<'a> {
        let header = self.current.header;
        self.phase = Phase::Header;
        let event = match header.kind {
            FrameType::Data => Event::DataEnd {
                stream: header.stream,
                end_stream: header.has(flags::END_STREAM),
            },
            FrameType::Headers | FrameType::Continuation => {
                if !header.has(flags::END_HEADERS) {
                    return Turn::Again;
                }
                let end_stream = self.block.is_some_and(|block| block.end_stream);
                self.block = None;
                Event::HeadersEnd {
                    stream: header.stream,
                    end_stream,
                }
            }
            FrameType::Settings => Event::Settings(self.settings),
            FrameType::GoAway => {
                let (last_stream, code, debug) = self.goaway;
                Event::GoAway {
                    last_stream,
                    code,
                    debug,
                }
            }
            _ => return Turn::Again,
        };
        Turn::Event(event)
    }
}
