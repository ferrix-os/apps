//! `fg-http` to `fg-files` on their channel (`docs/PROCESSES.md` §4.3): a
//! fetch in one message, the answer in a head and the contents in chunks.
//! Every message below is carried in a ticket envelope on the channel.
//! The requester never reuses a ticket, including after a timeout.
//! Each side reads the other's bytes as hostile: every length is checked
//! against the message and a bound before it is used.
//!
//! ```text
//! fetch    0x40, flags (1 directory, 2 hidden, 4 an etag, 8 takes brotli, 16
//!          takes gzip), segments (u8), etag's length
//!          (u16), then each segment's length (u8) and bytes, then the etag
//! head     0x41, kind (0 found, 1 not modified, 2 not found, 3 found as
//!          brotli, 4 found as gzip), etag (34),
//!          type's length (u8), contents' length (u32), the type
//! chunk    0x42, then up to CHUNK bytes of contents
//! ```

use alloc::string::String;
use alloc::vec::Vec;

use crate::{Accepts, Encoding, Fetched};

/// Attach the nonzero little-endian ticket to one message for the channel.
pub fn tagged(ticket: u64, payload: &[u8]) -> Result<Vec<u8>, Refused> {
    if ticket == 0 || payload.is_empty() || payload.len() > 65_528 {
        return Err(Refused);
    }
    let mut out = Vec::new();
    out.try_reserve_exact(payload.len().saturating_add(8))
        .map_err(|_| Refused)?;
    out.extend_from_slice(&ticket.to_le_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Read the ticket without interpreting the inner message. Old replies
/// are discarded before their declared sizes can cause any allocation.
pub fn split(message: &[u8]) -> Result<(u64, &[u8]), Refused> {
    let (ticket, payload) = message.split_at_checked(8).ok_or(Refused)?;
    let ticket = u64::from_le_bytes(ticket.try_into().map_err(|_| Refused)?);
    if ticket == 0 || payload.is_empty() || payload.len() > 65_528 {
        return Err(Refused);
    }
    Ok((ticket, payload))
}

/// The most bytes of contents in one chunk.
pub const CHUNK: usize = 60_000;
/// The largest file served this way: 16 MiB.
pub const MOST_CONTENTS: u32 = 16_777_216;
/// The most segments of a fetch.
pub const MOST_SEGMENTS: usize = 64;
/// The longest `If-None-Match` carried.
pub const MOST_ETAGS: usize = 1024;

const FETCH: u8 = 0x40;
const HEAD: u8 = 0x41;
const BODY: u8 = 0x42;

/// Why bytes are not a message of this protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused;

/// A fetch as `fg-files` reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The segments.
    pub segments: Vec<String>,
    /// Whether the path ended with `/`.
    pub directory: bool,
    /// Whether hidden names are served.
    pub hidden: bool,
    /// `If-None-Match`, if any.
    pub if_none_match: Option<Vec<u8>>,
    /// The encodings the client takes.
    pub accepts: Accepts,
}

/// Write a fetch.
///
/// # Errors
///
/// [`Refused`] for more segments, or a longer segment or etag, than the
/// protocol carries.
pub fn fetch(
    segments: &[String],
    directory: bool,
    hidden: bool,
    if_none_match: Option<&[u8]>,
    accepts: Accepts,
) -> Result<Vec<u8>, Refused> {
    let etag = if_none_match.unwrap_or(&[]);
    if segments.len() > MOST_SEGMENTS || etag.len() > MOST_ETAGS {
        return Err(Refused);
    }
    let mut out = Vec::new();
    let flags = u8::from(directory)
        | u8::from(hidden).wrapping_shl(1)
        | u8::from(if_none_match.is_some()).wrapping_shl(2)
        | u8::from(accepts.brotli).wrapping_shl(3)
        | u8::from(accepts.gzip).wrapping_shl(4);
    out.push(FETCH);
    out.push(flags);
    out.push(u8::try_from(segments.len()).map_err(|_| Refused)?);
    out.extend_from_slice(
        &u16::try_from(etag.len())
            .map_err(|_| Refused)?
            .to_le_bytes(),
    );
    for segment in segments {
        out.push(u8::try_from(segment.len()).map_err(|_| Refused)?);
        out.extend_from_slice(segment.as_bytes());
    }
    out.extend_from_slice(etag);
    Ok(out)
}

/// A reader over bytes.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], Refused> {
        let (head, rest) = self.0.split_at_checked(length).ok_or(Refused)?;
        self.0 = rest;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, Refused> {
        self.take(1)?.first().copied().ok_or(Refused)
    }
}

/// Read a fetch.
///
/// # Errors
///
/// [`Refused`] for anything that is not exactly one fetch.
pub fn read_fetch(bytes: &[u8]) -> Result<Request, Refused> {
    let mut input = In(bytes);
    if input.byte()? != FETCH {
        return Err(Refused);
    }
    let flags = input.byte()?;
    if flags & !0b1_1111 != 0 {
        return Err(Refused);
    }
    let count = usize::from(input.byte()?);
    let etag_length = input.take(2)?;
    let etag_length = usize::from(u16::from_le_bytes([
        etag_length.first().copied().unwrap_or(0),
        etag_length.get(1).copied().unwrap_or(0),
    ]));
    if count > MOST_SEGMENTS || etag_length > MOST_ETAGS {
        return Err(Refused);
    }
    let mut segments = Vec::new();
    for _ in 0..count {
        let length = usize::from(input.byte()?);
        let segment = core::str::from_utf8(input.take(length)?).map_err(|_| Refused)?;
        segments.push(String::from(segment));
    }
    let etag = input.take(etag_length)?;
    if !input.0.is_empty() {
        return Err(Refused);
    }
    Ok(Request {
        segments,
        directory: flags & 1 != 0,
        hidden: flags & 2 != 0,
        if_none_match: (flags & 4 != 0).then(|| etag.to_vec()),
        accepts: Accepts {
            brotli: flags & 8 != 0,
            gzip: flags & 16 != 0,
        },
    })
}

/// A found file's kind in the head.
const fn found_kind(encoding: Encoding) -> u8 {
    match encoding {
        Encoding::Plain => 0,
        Encoding::Brotli => 3,
        Encoding::Gzip => 4,
    }
}

/// The encoding a head's kind says a found file has.
const fn kind_found(kind: u8) -> Option<Encoding> {
    match kind {
        0 => Some(Encoding::Plain),
        3 => Some(Encoding::Brotli),
        4 => Some(Encoding::Gzip),
        _ => None,
    }
}

/// Write an answer: its head, then its contents' chunks, each a message.
#[must_use]
pub fn answer(fetched: &Fetched) -> Vec<Vec<u8>> {
    let mut head = Vec::new();
    head.push(HEAD);
    let empty = [b'"'; 34];
    let (kind, etag, content_type, contents): (u8, &[u8; 34], &str, &[u8]) = match fetched {
        Fetched::Found {
            content_type,
            etag,
            encoding,
            contents,
        } => (found_kind(*encoding), etag, content_type, contents),
        Fetched::NotModified { etag } => (1, etag, "", &[]),
        Fetched::NotFound | Fetched::Unavailable => (2, &empty, "", &[]),
    };
    let type_bytes = content_type
        .as_bytes()
        .get(..content_type.len().min(127))
        .unwrap_or(&[]);
    head.push(kind);
    head.extend_from_slice(etag);
    head.push(u8::try_from(type_bytes.len()).unwrap_or(0));
    head.extend_from_slice(
        &u32::try_from(contents.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    head.extend_from_slice(type_bytes);
    let mut messages = alloc::vec![head];
    for chunk in contents.chunks(CHUNK) {
        let mut message = Vec::with_capacity(chunk.len().saturating_add(1));
        message.push(BODY);
        message.extend_from_slice(chunk);
        messages.push(message);
    }
    messages
}

/// An answer being read: its head, then chunks until its contents are whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    kind: u8,
    etag: [u8; 34],
    content_type: String,
    expected: usize,
    contents: Vec<u8>,
}

impl Reading {
    /// Read an answer's head.
    ///
    /// # Errors
    ///
    /// [`Refused`] for anything that is not one head, or contents past the
    /// bound.
    pub fn head(bytes: &[u8]) -> Result<Reading, Refused> {
        let mut input = In(bytes);
        if input.byte()? != HEAD {
            return Err(Refused);
        }
        let kind = input.byte()?;
        if kind > 4 {
            return Err(Refused);
        }
        let etag: [u8; 34] = input.take(34)?.try_into().map_err(|_| Refused)?;
        let type_length = usize::from(input.byte()?);
        let length = input.take(4)?;
        let length = u32::from_le_bytes(length.try_into().map_err(|_| Refused)?);
        if length > MOST_CONTENTS || (kind_found(kind).is_none() && length != 0) {
            return Err(Refused);
        }
        let content_type = core::str::from_utf8(input.take(type_length)?).map_err(|_| Refused)?;
        if !input.0.is_empty() || !content_type.bytes().all(|byte| matches!(byte, 0x20..=0x7E)) {
            return Err(Refused);
        }
        let expected = usize::try_from(length).map_err(|_| Refused)?;
        let mut contents = Vec::new();
        contents.try_reserve(expected).map_err(|_| Refused)?;
        Ok(Reading {
            kind,
            etag,
            content_type: String::from(content_type),
            expected,
            contents,
        })
    }

    /// Whether the contents are whole.
    #[must_use]
    pub fn whole(&self) -> bool {
        self.contents.len() == self.expected
    }

    /// Read a chunk.
    ///
    /// # Errors
    ///
    /// [`Refused`] for a message that is not a chunk, or past the contents'
    /// length.
    pub fn chunk(&mut self, bytes: &[u8]) -> Result<(), Refused> {
        let Some((&BODY, chunk)) = bytes.split_first() else {
            return Err(Refused);
        };
        if chunk.is_empty() || self.contents.len().saturating_add(chunk.len()) > self.expected {
            return Err(Refused);
        }
        self.contents.extend_from_slice(chunk);
        Ok(())
    }

    /// The answer, once whole.
    #[must_use]
    pub fn done(self) -> Fetched {
        if !self.whole() {
            return Fetched::Unavailable;
        }
        if let Some(encoding) = kind_found(self.kind) {
            return Fetched::Found {
                content_type: self.content_type,
                etag: self.etag,
                encoding,
                contents: self.contents,
            };
        }
        match self.kind {
            1 => Fetched::NotModified { etag: self.etag },
            _ => Fetched::NotFound,
        }
    }
}
