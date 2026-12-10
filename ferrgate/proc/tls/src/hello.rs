//! `fg-tls`'s own bounded look at a connection's first record, before rustls
//! sees a byte of it (docs/TLS.md §4.2: "our own checks before rustls"): the
//! record must be a TLS handshake record no longer than 2^14 bytes holding
//! one whole ClientHello, and the ClientHello's server name is read here, for
//! the HTTP side and for isolation groups later (PROCESSES.md §4.4).
//!
//! A ClientHello split over several records is refused: RFC 8446 allows it,
//! browsers do not send it, and rustls's RUSTSEC-2024-0399 was a panic on
//! one. A refusal here ends the connection with no answer, as a malformed
//! record does.
//!
//! The parse follows RFC 8446 §4.1.2 and RFC 6066 §3, reading public bytes
//! only, no key yet derived.

use alloc::string::String;

/// The largest TLS plaintext record (RFC 8446 §5.1).
pub const MAX_RECORD: usize = 1 << 14;

/// A record header's length.
pub const HEADER: usize = 5;

/// What the first bytes say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Peek {
    /// Not yet the whole first record.
    NeedMore,
    /// A whole ClientHello, and its server name if it gave one.
    Hello {
        /// The `host_name` of its `server_name` extension, lowercased.
        server_name: Option<String>,
    },
    /// Not a ClientHello this server reads.
    Refused(&'static str),
}

/// Read `count` bytes off the front of `input`.
fn take<'a>(input: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (head, rest) = input.split_at_checked(count)?;
    *input = rest;
    Some(head)
}

/// A big-endian length of `width` bytes (1, 2 or 3) off the front.
fn length(input: &mut &[u8], width: usize) -> Option<usize> {
    let bytes = take(input, width)?;
    Some(
        bytes
            .iter()
            .fold(0_usize, |sum, byte| (sum << 8) | usize::from(*byte)),
    )
}

/// A vector with a `width`-byte length prefix, off the front.
fn vector<'a>(input: &mut &'a [u8], width: usize) -> Option<&'a [u8]> {
    let count = length(input, width)?;
    take(input, count)
}

/// Look at the first bytes a client sent.
#[must_use]
pub fn peek(bytes: &[u8]) -> Peek {
    let mut input = bytes;
    let Some(header) = take(&mut input, HEADER) else {
        return Peek::NeedMore;
    };
    let [content_type, major, _minor, high, low] = header else {
        return Peek::NeedMore;
    };
    if *content_type != 22 {
        return Peek::Refused("first record is not a handshake record");
    }
    if *major != 3 {
        return Peek::Refused("record version is not 3.x");
    }
    let record_length = usize::from(u16::from_be_bytes([*high, *low]));
    if record_length > MAX_RECORD {
        return Peek::Refused("first record longer than 2^14 bytes");
    }
    let Some(record) = take(&mut input, record_length) else {
        return Peek::NeedMore;
    };
    client_hello(record).map_or(
        Peek::Refused("not one whole well-formed ClientHello"),
        |server_name| Peek::Hello { server_name },
    )
}

/// The ClientHello filling `record`: `None` if it is malformed, else
/// `Some` of its server name, if it gave one.
fn client_hello(record: &[u8]) -> Option<Option<String>> {
    let mut input = record;
    let kind = take(&mut input, 1)?;
    if kind != [1] {
        return None;
    }
    let body = vector(&mut input, 3)?;
    // Exactly one handshake message: no fragment, nothing after it.
    if !input.is_empty() {
        return None;
    }
    let mut body = body;
    let _legacy_version = take(&mut body, 2)?;
    let _random = take(&mut body, 32)?;
    let _session_id = vector(&mut body, 1)?;
    let _cipher_suites = vector(&mut body, 2)?;
    let _compression = vector(&mut body, 1)?;
    let mut extensions = vector(&mut body, 2)?;
    if !body.is_empty() {
        return None;
    }
    let mut server_name = None;
    let mut seen_sni = false;
    while !extensions.is_empty() {
        let kind = length(&mut extensions, 2)?;
        let data = vector(&mut extensions, 2)?;
        if kind == 0 {
            if seen_sni {
                return None;
            }
            seen_sni = true;
            server_name = Some(host_name(data)?);
        }
    }
    Some(server_name)
}

/// RFC 6066 §3's `ServerNameList`: one `host_name`, ASCII letters, digits,
/// hyphens and dots, at most 253 bytes; lowercased.
fn host_name(data: &[u8]) -> Option<String> {
    let mut data = data;
    let mut list = vector(&mut data, 2)?;
    if !data.is_empty() {
        return None;
    }
    let kind = take(&mut list, 1)?;
    let name = vector(&mut list, 2)?;
    if kind != [0] || !list.is_empty() || name.is_empty() || name.len() > 253 {
        return None;
    }
    if !name
        .iter()
        .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-' || *byte == b'.')
    {
        return None;
    }
    Some(
        name.iter()
            .map(|byte| char::from(byte.to_ascii_lowercase()))
            .collect(),
    )
}

/// Whether `name` (lowercase) is one of `names`: an exact name, or a
/// `*.` name matching exactly one leftmost label (TLS.md §6).
#[must_use]
pub fn matches(names: &[String], name: &str) -> bool {
    names.iter().any(|pattern| {
        pattern.strip_prefix("*.").map_or_else(
            || pattern.eq_ignore_ascii_case(name),
            |parent| {
                name.split_once('.').is_some_and(|(label, rest)| {
                    !label.is_empty() && rest.eq_ignore_ascii_case(parent)
                })
            },
        )
    })
}
