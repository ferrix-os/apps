//! The upstream's response, read strictly (`docs/PROTOCOLS.md` §2.5): a
//! sans-IO parser fed bytes and asked for events, byte-at-a-time correct as
//! the request parser is.
//!
//! * **Head.** CRLF lines only, within the limits, by `ferrgate-http1`'s
//!   scanner. A status line `HTTP/1.1 NNN reason`, the version the one
//!   ferrgate sent, a code 100 to 599. Field lines as the request side reads
//!   them: a token, a colon, a value of field bytes; no obsolete folding.
//! * **Interim responses.** `100` and `103` are read and dropped; any other
//!   `1xx` (`101` included: the MVP asks for no upgrade) is refused.
//! * **Framing** (RFC 9112 §6.3), with the request side's refusals: no body
//!   for a response to `HEAD`, a `204` or a `304`; `Transfer-Encoding` must
//!   be exactly `chunked`, and with `Content-Length` too is refused; one
//!   `Content-Length` of 1 to 18 digits; with neither, the body runs to the
//!   connection's close.
//! * **Hop-by-hop fields** (`Connection`, `Keep-Alive`, `Proxy-Connection`,
//!   `TE`, `Trailer`, `Transfer-Encoding`, `Upgrade`,
//!   `Proxy-Authenticate`), those `Connection` names, and the framing fields
//!   are removed: the client's response is framed by ferrgate.
//! * **After it.** A body that ends where its framing says is followed by
//!   nothing: a byte after it means the connection is not reused.
//!
//! A refused response is a 502 to the client, and its connection closes.

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_http1::chunked::{Chunk, Chunked};
use ferrgate_http1::scan::{Scan, Scanner};
use ferrgate_http1::syntax::{is_field_byte, is_ows, is_token, list, trim_ows};
use ferrgate_http1::{Field, Limits};

/// Why an upstream's response was refused: each a 502, its connection closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamRefusal {
    /// The head broke a shape rule: a bare CR or LF, a line or the section
    /// over its limit, too many fields.
    Shape(ferrgate_http1::Refusal),
    /// The status line is not `HTTP/1.1 NNN reason`.
    BadStatusLine,
    /// An interim status other than `100` and `103`, or a code under 100 or
    /// over 599.
    BadStatus,
    /// A field line that is not one, or obsolete folding.
    BadField,
    /// `Content-Length` twice, not digits, or with `Transfer-Encoding`.
    BadContentLength,
    /// A `Transfer-Encoding` that is not exactly `chunked`.
    BadTransferEncoding,
    /// The chunked body broke a rule.
    Chunk(ferrgate_http1::Refusal),
    /// The body was longer than the response limit.
    BodyTooLarge,
    /// The connection closed before the head or the body's end.
    Truncated,
    /// Memory for the response could not be had.
    Exhausted,
}

/// How the body of a response is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    /// No body.
    None,
    /// This many bytes.
    Length(u64),
    /// Chunked.
    Chunked,
    /// To the connection's close.
    Close,
}

/// A response head, as the client will be given it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamHead {
    /// The status, 200 to 599 (or a final `1xx` never: interim ones are
    /// dropped).
    pub status: u16,
    /// The end-to-end fields, names lower case, in order.
    pub fields: Vec<Field>,
    /// The body's framing.
    pub framing: BodyFraming,
    /// The `Content-Length` it gave, also where no body follows (a response
    /// to `HEAD` says the length a `GET` would have had).
    pub length: Option<u64>,
    /// Whether the upstream keeps the connection open after it.
    pub persist: bool,
}

/// What the parser says of the input it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Everything given was taken; more is needed.
    NeedMore,
    /// An interim response, read and dropped: its status.
    Interim(u16),
    /// The final response's head.
    Head(UpstreamHead),
    /// Body data: `length` bytes of the input from `start`.
    Data {
        /// Where the data begins in the input.
        start: usize,
        /// How many bytes.
        length: usize,
    },
    /// The response ended. `clean` is false when bytes followed it, or it
    /// ran to the close: the connection is not reused.
    End {
        /// Whether the connection may carry another request.
        reusable: bool,
    },
    /// The response was refused.
    Refused(UpstreamRefusal),
}

/// The parser's state.
#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// Reading a head.
    Head,
    /// Reading a body of this many bytes still to come.
    Length(u64),
    /// Reading a chunked body.
    Chunked,
    /// Reading to the close.
    Close,
    /// The response ended; `reusable` as said.
    Done,
    /// Refused.
    Failed,
}

/// One response being read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResponseParser {
    state: State,
    limits: Limits,
    head_request: bool,
    scanner: Scanner,
    head: Vec<u8>,
    chunked: Chunked,
    persist: bool,
    body: u64,
}

/// The fields a response's head never passes on.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "content-length",
];

impl ResponseParser {
    /// A parser for the response to a request that was `HEAD` or not, under
    /// `limits` (their header and body numbers apply to the response).
    #[must_use]
    pub fn new(head_request: bool, limits: Limits) -> ResponseParser {
        ResponseParser {
            state: State::Head,
            limits,
            head_request,
            scanner: Scanner::new(&limits),
            head: Vec::new(),
            chunked: Chunked::new(&limits),
            persist: false,
            body: 0,
        }
    }

    /// Read from `input`: how many bytes were taken, and what they gave.
    pub fn advance(&mut self, input: &[u8]) -> (usize, Event) {
        match self.state {
            State::Head => self.head_bytes(input),
            State::Length(left) => {
                if left == 0 {
                    return self.done(input.is_empty());
                }
                if input.is_empty() {
                    return (0, Event::NeedMore);
                }
                let length =
                    usize::try_from(left).map_or(input.len(), |left| left.min(input.len()));
                let rest = left.saturating_sub(u64::try_from(length).unwrap_or(u64::MAX));
                self.state = State::Length(rest);
                (length, Event::Data { start: 0, length })
            }
            State::Chunked => match self.chunked.advance(input) {
                (taken, Chunk::NeedMore) => (taken, Event::NeedMore),
                (taken, Chunk::Data { start, length }) => (taken, Event::Data { start, length }),
                (taken, Chunk::End) => {
                    let after = input.get(taken..).unwrap_or_default();
                    let (_, event) = self.done(after.is_empty());
                    (taken, event)
                }
                (taken, Chunk::Refused(refusal)) => {
                    self.state = State::Failed;
                    let refusal = if refusal == ferrgate_http1::Refusal::BodyTooLarge {
                        UpstreamRefusal::BodyTooLarge
                    } else {
                        UpstreamRefusal::Chunk(refusal)
                    };
                    (taken, Event::Refused(refusal))
                }
            },
            State::Close => {
                if input.is_empty() {
                    return (0, Event::NeedMore);
                }
                let length = u64::try_from(input.len()).unwrap_or(u64::MAX);
                match self.body.checked_add(length) {
                    Some(total) if total <= self.limits.body => {
                        self.body = total;
                        (
                            input.len(),
                            Event::Data {
                                start: 0,
                                length: input.len(),
                            },
                        )
                    }
                    _ => {
                        self.state = State::Failed;
                        (0, Event::Refused(UpstreamRefusal::BodyTooLarge))
                    }
                }
            }
            State::Done => (
                0,
                Event::End {
                    reusable: input.is_empty() && self.persist,
                },
            ),
            State::Failed => (0, Event::Refused(UpstreamRefusal::Truncated)),
        }
    }

    /// The upstream closed its side: what that means here.
    pub fn closed(&mut self) -> Event {
        match self.state {
            State::Close => {
                self.state = State::Done;
                self.persist = false;
                Event::End { reusable: false }
            }
            State::Done => Event::End { reusable: false },
            _ => {
                self.state = State::Failed;
                Event::Refused(UpstreamRefusal::Truncated)
            }
        }
    }

    /// The response ended; `nothing_after` when no byte follows it yet.
    fn done(&mut self, nothing_after: bool) -> (usize, Event) {
        self.state = State::Done;
        if !nothing_after {
            self.persist = false;
        }
        (
            0,
            Event::End {
                reusable: self.persist,
            },
        )
    }

    /// Head bytes, one at a time through the scanner.
    fn head_bytes(&mut self, input: &[u8]) -> (usize, Event) {
        for (index, &byte) in input.iter().enumerate() {
            let taken = index.saturating_add(1);
            match self.scanner.byte(byte) {
                Scan::More => {
                    if self.head.try_reserve(1).is_err() {
                        self.state = State::Failed;
                        return (taken, Event::Refused(UpstreamRefusal::Exhausted));
                    }
                    self.head.push(byte);
                }
                Scan::Refused(refusal) => {
                    self.state = State::Failed;
                    return (taken, Event::Refused(UpstreamRefusal::Shape(refusal)));
                }
                Scan::Complete => {
                    self.head.push(byte);
                    let head = core::mem::take(&mut self.head);
                    self.scanner = Scanner::new(&self.limits);
                    return (taken, self.finish_head(&head));
                }
            }
        }
        (input.len(), Event::NeedMore)
    }

    /// A whole head read: an interim response, or the final one's head.
    fn finish_head(&mut self, head: &[u8]) -> Event {
        match parse_head(head, self.head_request) {
            Err(refusal) => {
                self.state = State::Failed;
                Event::Refused(refusal)
            }
            Ok(Parsed::Interim(status)) => Event::Interim(status),
            Ok(Parsed::Final(parsed)) => {
                self.persist = parsed.persist;
                self.state = match parsed.framing {
                    BodyFraming::None => State::Length(0),
                    BodyFraming::Length(length) if length > self.limits.body => {
                        self.state = State::Failed;
                        return Event::Refused(UpstreamRefusal::BodyTooLarge);
                    }
                    BodyFraming::Length(length) => State::Length(length),
                    BodyFraming::Chunked => State::Chunked,
                    BodyFraming::Close => State::Close,
                };
                Event::Head(parsed)
            }
        }
    }
}

/// A head read.
enum Parsed {
    /// `100` or `103`.
    Interim(u16),
    /// The final response.
    Final(UpstreamHead),
}

/// The lines of a scanned head, without their CRLFs.
fn lines(head: &[u8]) -> impl Iterator<Item = &[u8]> {
    head.split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

/// Read a whole response head.
fn parse_head(head: &[u8], head_request: bool) -> Result<Parsed, UpstreamRefusal> {
    let mut lines = lines(head);
    let status = status_line(lines.next().ok_or(UpstreamRefusal::BadStatusLine)?)?;
    let mut raw: Vec<(String, Vec<u8>)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let field = field_line(line)?;
        raw.try_reserve(1).map_err(|_| UpstreamRefusal::Exhausted)?;
        raw.push(field);
    }
    if (100..200).contains(&status) {
        return match status {
            100 | 103 => Ok(Parsed::Interim(status)),
            _ => Err(UpstreamRefusal::BadStatus),
        };
    }

    let mut lengths = raw.iter().filter(|(name, _)| name == "content-length");
    let length = match (lengths.next(), lengths.next()) {
        (None, _) => None,
        (Some((_, value)), None) => Some(content_length(value)?),
        (Some(_), Some(_)) => return Err(UpstreamRefusal::BadContentLength),
    };
    let mut codings = raw.iter().filter(|(name, _)| name == "transfer-encoding");
    let chunked = match (codings.next(), codings.next()) {
        (None, _) => false,
        (Some((_, value)), None) if value.eq_ignore_ascii_case(b"chunked") => true,
        _ => return Err(UpstreamRefusal::BadTransferEncoding),
    };
    if chunked && length.is_some() {
        return Err(UpstreamRefusal::BadContentLength);
    }

    let mut persist = true;
    let mut named: Vec<String> = Vec::new();
    for (_, value) in raw.iter().filter(|(name, _)| name == "connection") {
        for token in list(value) {
            if !is_token(token) {
                return Err(UpstreamRefusal::BadField);
            }
            if token.eq_ignore_ascii_case(b"close") {
                persist = false;
            }
            named.push(
                token
                    .iter()
                    .map(|byte| char::from(byte.to_ascii_lowercase()))
                    .collect(),
            );
        }
    }

    let no_body = head_request || status == 204 || status == 304;
    let framing = if no_body {
        BodyFraming::None
    } else if chunked {
        BodyFraming::Chunked
    } else if let Some(length) = length {
        BodyFraming::Length(length)
    } else {
        persist = false;
        BodyFraming::Close
    };

    let mut fields = Vec::new();
    for (name, value) in raw {
        if HOP_BY_HOP.contains(&name.as_str()) || named.contains(&name) {
            continue;
        }
        fields
            .try_reserve(1)
            .map_err(|_| UpstreamRefusal::Exhausted)?;
        fields.push(Field { name, value });
    }
    Ok(Parsed::Final(UpstreamHead {
        status,
        fields,
        framing,
        length,
        persist,
    }))
}

/// `HTTP/1.1 NNN reason`: the code.
fn status_line(line: &[u8]) -> Result<u16, UpstreamRefusal> {
    let rest = line
        .strip_prefix(b"HTTP/1.1 ")
        .ok_or(UpstreamRefusal::BadStatusLine)?;
    let (code, reason) = match rest {
        [a, b, c] => ([*a, *b, *c], &[][..]),
        [a, b, c, b' ', reason @ ..] => ([*a, *b, *c], reason),
        _ => return Err(UpstreamRefusal::BadStatusLine),
    };
    if !code.iter().all(u8::is_ascii_digit)
        || !reason
            .iter()
            .all(|&byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7f))
    {
        return Err(UpstreamRefusal::BadStatusLine);
    }
    let status = code.iter().fold(0_u16, |sum, digit| {
        sum.saturating_mul(10)
            .saturating_add(u16::from(digit.saturating_sub(b'0')))
    });
    if !(100..=599).contains(&status) {
        return Err(UpstreamRefusal::BadStatus);
    }
    Ok(status)
}

/// A field line: its name lower case and its value trimmed.
fn field_line(line: &[u8]) -> Result<(String, Vec<u8>), UpstreamRefusal> {
    if line.first().copied().is_some_and(is_ows) {
        return Err(UpstreamRefusal::BadField);
    }
    let colon = line
        .iter()
        .position(|&byte| byte == b':')
        .ok_or(UpstreamRefusal::BadField)?;
    let name = line.get(..colon).ok_or(UpstreamRefusal::BadField)?;
    if !is_token(name) {
        return Err(UpstreamRefusal::BadField);
    }
    let value = trim_ows(line.get(colon.saturating_add(1)..).unwrap_or_default());
    if !value.iter().all(|&byte| is_field_byte(byte)) {
        return Err(UpstreamRefusal::BadField);
    }
    let lower: String = name
        .iter()
        .map(|byte| char::from(byte.to_ascii_lowercase()))
        .collect();
    Ok((lower, value.to_vec()))
}

/// A `Content-Length`: 1 to 18 digits.
fn content_length(value: &[u8]) -> Result<u64, UpstreamRefusal> {
    if value.is_empty() || value.len() > 18 || !value.iter().all(u8::is_ascii_digit) {
        return Err(UpstreamRefusal::BadContentLength);
    }
    Ok(value.iter().fold(0_u64, |sum, digit| {
        sum.saturating_mul(10)
            .saturating_add(u64::from(digit.saturating_sub(b'0')))
    }))
}
