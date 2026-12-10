//! ferrgate's path rules (`docs/PROTOCOLS.md` §2.4, `docs/ROUTING.md` §3.2).
//!
//! A request target's path is decoded exactly once, into segments, and every
//! reading two servers could disagree on is refused rather than repaired:
//!
//! * a percent-encoding that is not `%` and two hex digits;
//! * an encoded `/`, `\`, NUL, `;`, `%`, `?` or `#`, and any encoded control
//!   byte: a separator that one reader decodes and another does not is two
//!   paths;
//! * a raw byte outside RFC 3986's `pchar`: a raw `\`, a control byte, a
//!   space, a byte above 0x7E;
//! * the segments `.` and `..`, raw or encoded, and a segment whose part before
//!   its first `;` is one of them (`..;x`, which a reader of path parameters
//!   takes for `..`);
//! * an empty segment (`//`), unless the listener merges them;
//! * more segments, or a longer segment, than the limits;
//! * a segment that does not decode to UTF-8.
//!
//! What is left is a [`CanonicalPath`]: segments with nothing to resolve.
//! Routing compares it, `fg-files` walks it, and an upstream receives it as
//! [`CanonicalPath::encode`] writes it, the one way ferrgate encodes. Below
//! `fg-http` no path string exists: [`check_segment`] is what `fg-files` holds
//! each segment to again, since it trusts nothing `fg-http` says.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// How many segments, and how long each, a path may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most segments (`limits.path_segments`).
    pub segments: usize,
    /// The most bytes of one decoded segment.
    pub segment_bytes: usize,
}

impl Limits {
    /// The defaults: 64 segments (`limits.path_segments`), 255 bytes each
    /// (`docs/ROUTING.md` §3.2).
    pub const DEFAULT: Limits = Limits {
        segments: 64,
        segment_bytes: 255,
    };
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What an empty segment (`//`) gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Slashes {
    /// Refused (the default): merging is a second reading of the path.
    #[default]
    Refuse,
    /// Merged: `/a//b` is `/a/b` (`paths.merge_slashes = true`).
    Merge,
}

/// How a path is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Options {
    /// The limits.
    pub limits: Limits,
    /// What `//` gets.
    pub slashes: Slashes,
}

/// Why a path is refused: each a reason code the access log records, and
/// each answered 400.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// It does not begin with `/`.
    NotAbsolute,
    /// A `%` not followed by two hex digits.
    BadPercent,
    /// An encoded `/`, `\`, NUL, `;`, `%`, `?` or `#`.
    EncodedSeparator,
    /// An encoded control byte.
    EncodedControl,
    /// A raw byte that is not a `pchar`: `\`, a control, a space, above 0x7E.
    RawByte,
    /// A `.` or `..` segment, raw or encoded, or one before a `;`.
    DotSegment,
    /// An empty segment, `//`.
    EmptySegment,
    /// More segments than the limit.
    TooManySegments,
    /// A segment longer than the limit.
    SegmentTooLong,
    /// A segment that does not decode to UTF-8.
    NotUtf8,
}

impl Refusal {
    /// Its reason code, as the access log records it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Refusal::NotAbsolute => "path-not-absolute",
            Refusal::BadPercent => "path-bad-percent",
            Refusal::EncodedSeparator => "path-encoded-separator",
            Refusal::EncodedControl => "path-encoded-control",
            Refusal::RawByte => "path-raw-byte",
            Refusal::DotSegment => "path-dot-segment",
            Refusal::EmptySegment => "path-empty-segment",
            Refusal::TooManySegments => "path-too-many-segments",
            Refusal::SegmentTooLong => "path-segment-too-long",
            Refusal::NotUtf8 => "path-not-utf8",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// A path decoded once and checked: segments with nothing left to resolve.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalPath {
    segments: Vec<String>,
    slash: bool,
}

/// Whether `byte` stands raw in a segment, as read and as written: RFC 3986's
/// unreserved bytes, its `sub-delims`, `:` and `@`.
const fn is_pchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b'!'
                | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
        )
}

/// A hex digit's value.
const fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte.wrapping_sub(b'0')),
        b'a'..=b'f' => Some(byte.wrapping_sub(b'a').wrapping_add(10)),
        b'A'..=b'F' => Some(byte.wrapping_sub(b'A').wrapping_add(10)),
        _ => None,
    }
}

/// The digits [`CanonicalPath::encode`] writes, upper case.
const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// A decoded byte no segment may hold: a separator one reader decodes and
/// another does not.
const fn is_encoded_separator(byte: u8) -> bool {
    matches!(byte, b'/' | b'\\' | 0 | b';' | b'%' | b'?' | b'#')
}

/// Whether a segment is `.` or `..`, or one of them before its first `;`.
fn is_dot(segment: &str) -> bool {
    let stem = segment.split(';').next().unwrap_or(segment);
    stem == "." || stem == ".."
}

/// Decode one raw segment.
fn decode_segment(raw: &[u8], limits: &Limits) -> Result<String, Refusal> {
    // Bounded before allocated: no decoded segment is longer than its raw
    // form, and a raw form three times the limit cannot decode under it.
    if raw.len() > limits.segment_bytes.saturating_mul(3) {
        return Err(Refusal::SegmentTooLong);
    }
    let mut decoded = Vec::with_capacity(raw.len());
    let mut bytes = raw.iter();
    while let Some(&byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().copied().and_then(hex);
            let low = bytes.next().copied().and_then(hex);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(Refusal::BadPercent);
            };
            let value = high.wrapping_mul(16) | low;
            if is_encoded_separator(value) {
                return Err(Refusal::EncodedSeparator);
            }
            if value < 0x20 || value == 0x7F {
                return Err(Refusal::EncodedControl);
            }
            decoded.push(value);
        } else if is_pchar(byte) {
            decoded.push(byte);
        } else {
            return Err(Refusal::RawByte);
        }
    }
    let segment = String::from_utf8(decoded).map_err(|_| Refusal::NotUtf8)?;
    if is_dot(&segment) {
        return Err(Refusal::DotSegment);
    }
    if segment.len() > limits.segment_bytes {
        return Err(Refusal::SegmentTooLong);
    }
    Ok(segment)
}

/// Hold one decoded segment to the rules again: what `fg-files` does with
/// every segment it is asked for, trusting nothing `fg-http` says.
///
/// # Errors
///
/// The rule the segment breaks.
pub fn check_segment(segment: &str, limits: &Limits) -> Result<(), Refusal> {
    if segment.is_empty() {
        return Err(Refusal::EmptySegment);
    }
    if segment.len() > limits.segment_bytes {
        return Err(Refusal::SegmentTooLong);
    }
    if is_dot(segment) {
        return Err(Refusal::DotSegment);
    }
    for &byte in segment.as_bytes() {
        if byte == b'/' || byte == b'\\' || byte == 0 || byte == b'?' || byte == b'#' {
            return Err(Refusal::EncodedSeparator);
        }
        if byte < 0x20 || byte == 0x7F {
            return Err(Refusal::EncodedControl);
        }
    }
    Ok(())
}

impl CanonicalPath {
    /// The root, `/`.
    #[must_use]
    pub const fn root() -> CanonicalPath {
        CanonicalPath {
            segments: Vec::new(),
            slash: true,
        }
    }

    /// Decode `raw`, a request target's path (the bytes before any `?`).
    ///
    /// # Errors
    ///
    /// The first rule `raw` breaks, reading from its start.
    pub fn parse(raw: &[u8], options: &Options) -> Result<CanonicalPath, Refusal> {
        let Some((&b'/', body)) = raw.split_first() else {
            return Err(Refusal::NotAbsolute);
        };
        let mut segments = Vec::new();
        let mut pieces = body.split(|&byte| byte == b'/').peekable();
        let mut slash = false;
        while let Some(piece) = pieces.next() {
            let last = pieces.peek().is_none();
            if piece.is_empty() {
                if last {
                    slash = true;
                    continue;
                }
                match options.slashes {
                    Slashes::Refuse => return Err(Refusal::EmptySegment),
                    Slashes::Merge => continue,
                }
            }
            if segments.len() >= options.limits.segments {
                return Err(Refusal::TooManySegments);
            }
            segments.push(decode_segment(piece, &options.limits)?);
        }
        if segments.is_empty() {
            slash = true;
        }
        Ok(CanonicalPath { segments, slash })
    }

    /// Its segments, decoded.
    #[must_use]
    pub fn segments(&self) -> &[String] {
        &self.segments
    }

    /// Whether it ends with `/`: the root, or `/a/`.
    #[must_use]
    pub const fn ends_with_slash(&self) -> bool {
        self.slash
    }

    /// Whether it is the root.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }

    /// Write it the one way ferrgate encodes: unreserved bytes, sub-delims,
    /// `:` and `@` raw, every other byte as `%` and two upper-case hex digits.
    pub fn encode_into(&self, out: &mut String) {
        if self.segments.is_empty() {
            out.push('/');
            return;
        }
        for segment in &self.segments {
            out.push('/');
            for &byte in segment.as_bytes() {
                if is_pchar(byte) {
                    out.push(char::from(byte));
                } else {
                    out.push('%');
                    let high = HEX
                        .get(usize::from(byte.wrapping_shr(4)))
                        .copied()
                        .unwrap_or(b'0');
                    let low = HEX.get(usize::from(byte & 0x0F)).copied().unwrap_or(b'0');
                    out.push(char::from(high));
                    out.push(char::from(low));
                }
            }
        }
        if self.slash {
            out.push('/');
        }
    }

    /// [`CanonicalPath::encode_into`] a new string.
    #[must_use]
    pub fn encode(&self) -> String {
        let mut out = String::new();
        self.encode_into(&mut out);
        out
    }

    /// The path below `prefix`, segment by segment, never by slicing a
    /// string: `/a/b` under `["a"]` is `/b`; `/ab` is not under `["a"]`.
    /// The rest of a path that was canonical is canonical, so nothing needs
    /// checking again.
    #[must_use]
    pub fn strip_prefix<S: AsRef<str>>(&self, prefix: &[S]) -> Option<CanonicalPath> {
        let rest = self.segments.get(prefix.len()..)?;
        let under = self
            .segments
            .iter()
            .zip(prefix)
            .all(|(mine, theirs)| mine.as_str() == theirs.as_ref());
        under.then(|| CanonicalPath {
            segments: rest.to_vec(),
            slash: self.slash || rest.is_empty(),
        })
    }

    /// Whether a segment begins with `.`: a hidden name, which a static route
    /// serves only when it allows them. With `well_known`, a first segment
    /// `.well-known` is not counted (`docs/PROTOCOLS.md` §2.4).
    #[must_use]
    pub fn has_hidden(&self, well_known: bool) -> bool {
        self.segments.iter().enumerate().any(|(at, segment)| {
            segment.starts_with('.') && !(well_known && at == 0 && segment == ".well-known")
        })
    }
}

impl fmt::Display for CanonicalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

/// Whether `byte` may stand raw in a query, which ferrgate passes on as it
/// came: a visible ASCII byte other than `#`. A control byte, a space, a byte
/// above 0x7E or a fragment is refused.
#[must_use]
pub const fn is_query_byte(byte: u8) -> bool {
    matches!(byte, 0x21..=0x7E) && byte != b'#'
}

#[cfg(test)]
mod tests;
