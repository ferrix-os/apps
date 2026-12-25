//! `fg-files`'s answers (`docs/ROUTING.md` §3): a fetch of checked segments
//! from the sealed bundle, as `fg-http` asks for it.
//!
//! `fg-files` trusts nothing `fg-http` says: every segment is held to the
//! path rules again ([`ferrgate_pathrules::check_segment`]), a hidden name is
//! 404 unless the route allows it (`.well-known` always), and a path ending
//! in `/` is its `index.html`. A found file carries its type, a strong etag,
//! and its contents; `If-None-Match` naming its etag (or `*`) is 304. Only
//! `GET` and `HEAD` are fetches; the route answers 405 for the rest before it
//! asks.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_bundle::{Bundle, File};
use ferrgate_pathrules::{Limits, check_segment};

/// The name a directory is served as.
pub const INDEX: &str = "index.html";

/// A fetch, as `fg-http` sends it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch<'a> {
    /// The path's segments below the route's root.
    pub segments: &'a [String],
    /// Whether the path ended with `/`.
    pub directory: bool,
    /// Whether the route serves hidden names.
    pub hidden: bool,
    /// `If-None-Match`'s value, if the request had one.
    pub if_none_match: Option<&'a [u8]>,
    /// The encodings the client takes.
    pub accepts: Accepts,
}

/// The encodings a client takes (`Accept-Encoding`), of those a bundle can
/// hold a file in: beside `app.js`, an `app.js.br` or `app.js.gz` made when the
/// bundle was. Nothing is compressed here, so what is secret in an answer can
/// never be measured by its length.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Accepts {
    /// `br`.
    pub brotli: bool,
    /// `gzip`.
    pub gzip: bool,
}

impl Accepts {
    /// Read the field's value (RFC 9110 §12.5.3). A coding with `q=0`, or one
    /// only `*` stands for, is not taken: the plain file is always right.
    #[must_use]
    pub fn read(value: &[u8]) -> Accepts {
        let mut accepts = Accepts::default();
        for item in value.split(|&byte| byte == b',') {
            let mut parts = item.split(|&byte| byte == b';').map(trim);
            let coding = parts.next().unwrap_or(&[]);
            let refused = parts.any(|part| {
                let weight = part.strip_prefix(b"q=").or(part.strip_prefix(b"Q="));
                weight.is_some_and(|weight| weight.iter().all(|&byte| byte == b'0' || byte == b'.'))
            });
            if coding.eq_ignore_ascii_case(b"br") {
                accepts.brotli = !refused;
            } else if coding.eq_ignore_ascii_case(b"gzip") {
                accepts.gzip = !refused;
            }
        }
        accepts
    }
}

/// How a file's bytes are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Encoding {
    /// As they are.
    #[default]
    Plain,
    /// Brotli.
    Brotli,
    /// Gzip.
    Gzip,
}

impl Encoding {
    /// Its name in `Content-Encoding`.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        match self {
            Encoding::Plain => None,
            Encoding::Brotli => Some("br"),
            Encoding::Gzip => Some("gzip"),
        }
    }
}

/// What `fg-files` answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer<'a> {
    /// 200: the file.
    Found {
        /// The file.
        file: File<'a>,
        /// Its etag, quoted.
        etag: [u8; 34],
        /// Its content type: the plain file's, whichever encoding is sent.
        content_type: &'a str,
        /// How `file`'s bytes are encoded.
        encoding: Encoding,
    },
    /// 304: the client's copy is current.
    NotModified {
        /// The file's etag, quoted.
        etag: [u8; 34],
    },
    /// 404: no such file, a hidden one, or a segment refused again.
    NotFound,
}

/// An etag, as `"` and 32 hex digits and `"`.
#[must_use]
pub fn quoted_etag(etag: &[u8; 16]) -> [u8; 34] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [b'"'; 34];
    for (at, &byte) in etag.iter().enumerate() {
        let high = HEX
            .get(usize::from(byte.wrapping_shr(4)))
            .copied()
            .unwrap_or(b'0');
        let low = HEX.get(usize::from(byte & 0x0F)).copied().unwrap_or(b'0');
        let place = at.saturating_mul(2).saturating_add(1);
        if let Some(slot) = out.get_mut(place) {
            *slot = high;
        }
        if let Some(slot) = out.get_mut(place.saturating_add(1)) {
            *slot = low;
        }
    }
    out
}

/// Whether `If-None-Match`'s `value` matches `etag` (RFC 9110 §13.1.2): `*`,
/// or a list naming it (a weak `W/` form compares too, weakly, as the method
/// is a GET or HEAD).
fn none_match(value: &[u8], etag: &[u8; 34]) -> bool {
    let value = trim(value);
    if value == b"*" {
        return true;
    }
    value
        .split(|&byte| byte == b',')
        .map(trim)
        .any(|candidate| {
            let candidate = candidate.strip_prefix(b"W/").unwrap_or(candidate);
            candidate == etag.as_slice()
        })
}

/// `bytes` without spaces and tabs around it.
fn trim(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|&byte| byte != b' ' && byte != b'\t')
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&byte| byte != b' ' && byte != b'\t')
        .map_or(start, |last| last.saturating_add(1));
    bytes.get(start..end).unwrap_or(&[])
}

/// Answer `fetch` from `bundle`.
#[must_use]
pub fn answer<'a>(bundle: &Bundle<'a>, fetch: &Fetch<'_>) -> Answer<'a> {
    let limits = Limits::DEFAULT;
    if fetch
        .segments
        .iter()
        .any(|segment| check_segment(segment, &limits).is_err())
    {
        return Answer::NotFound;
    }
    let hidden =
        fetch.segments.iter().enumerate().any(|(at, segment)| {
            segment.starts_with('.') && !(at == 0 && segment == ".well-known")
        });
    if hidden && !fetch.hidden {
        return Answer::NotFound;
    }
    let mut path: Vec<String> = Vec::new();
    if path
        .try_reserve(fetch.segments.len().saturating_add(1))
        .is_err()
    {
        return Answer::NotFound;
    }
    path.extend(fetch.segments.iter().cloned());
    if fetch.directory || fetch.segments.is_empty() {
        path.push(String::from(INDEX));
    }
    let Some(plain) = bundle.find(&path) else {
        return Answer::NotFound;
    };
    let mut encoded = |suffix: &str| {
        let name = path.last_mut()?;
        let whole = name.len();
        name.push_str(suffix);
        let found = bundle.find(&path);
        path.last_mut()?.truncate(whole);
        found
    };
    let (file, encoding) = None
        .or_else(|| {
            let brotli = fetch.accepts.brotli.then(|| encoded(".br")).flatten()?;
            Some((brotli, Encoding::Brotli))
        })
        .or_else(|| {
            let gzip = fetch.accepts.gzip.then(|| encoded(".gz")).flatten()?;
            Some((gzip, Encoding::Gzip))
        })
        .unwrap_or((plain, Encoding::Plain));
    let etag = quoted_etag(&file.etag);
    if fetch
        .if_none_match
        .is_some_and(|value| none_match(value, &etag))
    {
        return Answer::NotModified { etag };
    }
    Answer::Found {
        file,
        etag,
        content_type: plain.content_type,
        encoding,
    }
}

pub mod wire;

/// A file `fg-http` was given: owned, since it may have crossed a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// 200: the file.
    Found {
        /// Its content type.
        content_type: String,
        /// Its etag, quoted.
        etag: [u8; 34],
        /// How its contents are encoded.
        encoding: Encoding,
        /// Its contents.
        contents: Vec<u8>,
    },
    /// 304: the client's copy is current.
    NotModified {
        /// The etag, quoted.
        etag: [u8; 34],
    },
    /// 404.
    NotFound,
    /// 503: `fg-files` did not answer, or answered nothing a fetch has.
    Unavailable,
}

/// Where `fg-http`'s static route gets its files: the bundle in the same
/// process (tests, the self-test), or `fg-files` over its channel.
pub trait Files {
    /// Start a stream's fetch. A channel implementation can return a
    /// unique ticket instead of waiting for the reply. A local bundle
    /// always answers immediately.
    fn start(&self, _stream: u64, fetch: &Fetch<'_>) -> FetchResult {
        FetchResult::Immediate(self.fetch(fetch))
    }

    /// Answer `fetch`.
    fn fetch(&self, fetch: &Fetch<'_>) -> Fetched;
}

/// A local answer or the ticket of a queued channel request.
pub enum FetchResult {
    /// Complete in this turn.
    Immediate(Fetched),
    /// A unique nonzero ticket on the files link.
    Queued(u64),
}

impl Files for Bundle<'_> {
    fn fetch(&self, fetch: &Fetch<'_>) -> Fetched {
        fetched(&answer(self, fetch))
    }
}

/// An answer made owned.
#[must_use]
pub fn fetched(answer: &Answer<'_>) -> Fetched {
    match answer {
        Answer::Found {
            file,
            etag,
            content_type,
            encoding,
        } => {
            let mut contents = Vec::new();
            if contents.try_reserve(file.contents.len()).is_err() {
                return Fetched::Unavailable;
            }
            contents.extend_from_slice(file.contents);
            Fetched::Found {
                content_type: String::from(*content_type),
                etag: *etag,
                encoding: *encoding,
                contents,
            }
        }
        Answer::NotModified { etag } => Fetched::NotModified { etag: *etag },
        Answer::NotFound => Fetched::NotFound,
    }
}

#[cfg(test)]
mod tests;
