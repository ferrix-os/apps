//! ferrgate's sealed site bundle (`docs/ROUTING.md` §3.6): static content in
//! one file of ferrgate's own format, built on the host from a directory, its
//! SHA-256 named where it is configured, and handed to `fg-files` read-only
//! (Ferrix's NS-5a data image, ledger 11576 M2). Content cannot change without
//! a new bundle.
//!
//! The format, all integers little-endian:
//!
//! ```text
//! header   64 bytes   "FGBUNDL1", version 1 (u32), count (u32),
//!                     index offset, strings offset, strings length,
//!                     data offset, data length (u64 each), 8 zero bytes
//! index    48 bytes an entry, sorted by path, strictly:
//!                     path offset (u32), path length (u16), type length (u8),
//!                     0 (u8), type offset (u32), 0 (u32),
//!                     data offset (u64), data length (u64), etag (16 bytes)
//! strings  the paths and the content types
//! data     the contents
//! ```
//!
//! A path is its segments joined by `/`, with no leading `/`, each segment one
//! `ferrgate-pathrules` takes ([`ferrgate_pathrules::check_segment`]). An
//! etag is the first 16 bytes of the content's SHA-256.
//!
//! [`Bundle::open`] checks the digest of the whole first, then every field of
//! every entry, once: offsets within their regions, paths checked and sorted,
//! types printable. After that a lookup is a bounded binary search
//! ([`Bundle::find`]) that cannot read outside the bundle. [`build`] writes
//! one, as the host's bundle builder and the self-test do.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use ferrgate_pathrules::{Limits, check_segment};

/// The magic a bundle begins with.
pub const MAGIC: &[u8; 8] = b"FGBUNDL1";
/// The format's version.
pub const VERSION: u32 = 1;
/// The header's size.
pub const HEADER: usize = 64;
/// An index entry's size.
pub const ENTRY: usize = 48;
/// The most entries a bundle holds.
pub const MOST_ENTRIES: usize = 65_536;
/// The longest path, in bytes.
pub const MOST_PATH: usize = 4096;
/// The longest content type, in bytes.
pub const MOST_TYPE: usize = 127;

/// Why a bundle is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Its SHA-256 is not the one configured.
    Digest,
    /// Too short for its header, or a wrong magic or version.
    Header,
    /// A region (index, strings, data) outside the bundle, or an index of
    /// the wrong size, or too many entries.
    Region,
    /// An entry's path, type or data outside its region.
    Entry,
    /// A path that is not checked segments joined by `/`.
    Path,
    /// A content type that is not printable ASCII.
    Type,
    /// Paths not in strictly ascending order, or one twice.
    Order,
    /// Memory for building could not be had.
    Exhausted,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Error::Digest => "bundle digest differs",
            Error::Header => "bundle header bad",
            Error::Region => "bundle region bad",
            Error::Entry => "bundle entry out of range",
            Error::Path => "bundle path bad",
            Error::Type => "bundle content type bad",
            Error::Order => "bundle paths out of order",
            Error::Exhausted => "bundle memory exhausted",
        })
    }
}

/// A little-endian `u16` at `at`.
fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let field = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(field.try_into().ok()?))
}

/// A little-endian `u32` at `at`.
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let field = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes(field.try_into().ok()?))
}

/// A little-endian `u64` at `at`, as a `usize`.
fn usize_at(bytes: &[u8], at: usize) -> Option<usize> {
    let field = bytes.get(at..at.checked_add(8)?)?;
    usize::try_from(u64::from_le_bytes(field.try_into().ok()?)).ok()
}

/// `length` bytes at `offset` of `region`.
fn slice(region: &[u8], offset: usize, length: usize) -> Option<&[u8]> {
    region.get(offset..offset.checked_add(length)?)
}

/// One file of a bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct File<'a> {
    /// Its path: segments joined by `/`.
    pub path: &'a str,
    /// Its content type.
    pub content_type: &'a str,
    /// Its contents.
    pub contents: &'a [u8],
    /// Its etag: the first 16 bytes of the contents' SHA-256.
    pub etag: [u8; 16],
}

/// A bundle, checked.
#[derive(Debug, Clone, Copy)]
pub struct Bundle<'a> {
    index: &'a [u8],
    strings: &'a [u8],
    data: &'a [u8],
    count: usize,
}

/// Whether `path` is checked segments joined by `/`.
fn path_ok(path: &str) -> bool {
    let limits = Limits::DEFAULT;
    !path.is_empty()
        && path.len() <= MOST_PATH
        && path.split('/').count() <= limits.segments
        && path
            .split('/')
            .all(|segment| check_segment(segment, &limits).is_ok())
}

/// Whether `content_type` is printable ASCII, not empty.
fn type_ok(content_type: &[u8]) -> bool {
    !content_type.is_empty()
        && content_type.len() <= MOST_TYPE
        && content_type.iter().all(|&byte| matches!(byte, 0x20..=0x7E))
}

/// How `path` compares with `segments` joined by `/`, byte by byte.
fn compare(path: &str, segments: &[String]) -> Ordering {
    let joined = segments.iter().enumerate().flat_map(|(at, segment)| {
        let slash: &[u8] = if at == 0 { b"" } else { b"/" };
        slash.iter().chain(segment.as_bytes()).copied()
    });
    path.bytes().cmp(joined)
}

impl<'a> Bundle<'a> {
    /// Check `bytes` against `digest`, then every field of it.
    ///
    /// # Errors
    ///
    /// The first thing wrong with it.
    pub fn open(bytes: &'a [u8], digest: &[u8; 32]) -> Result<Bundle<'a>, Error> {
        if ferrix_sha256::digest(bytes) != *digest {
            return Err(Error::Digest);
        }
        let header = bytes.get(..HEADER).ok_or(Error::Header)?;
        if header.get(..8) != Some(MAGIC.as_slice()) || u32_at(header, 8) != Some(VERSION) {
            return Err(Error::Header);
        }
        let field = |at: usize| usize_at(header, at).ok_or(Error::Header);
        let count =
            usize::try_from(u32_at(header, 12).ok_or(Error::Header)?).map_err(|_| Error::Header)?;
        if count > MOST_ENTRIES {
            return Err(Error::Region);
        }
        let index_length = count.checked_mul(ENTRY).ok_or(Error::Region)?;
        let index = slice(bytes, field(16)?, index_length).ok_or(Error::Region)?;
        let strings = slice(bytes, field(24)?, field(32)?).ok_or(Error::Region)?;
        let data = slice(bytes, field(40)?, field(48)?).ok_or(Error::Region)?;
        let bundle = Bundle {
            index,
            strings,
            data,
            count,
        };
        let mut previous: Option<&str> = None;
        for at in 0..count {
            let file = bundle.entry(at)?;
            if !path_ok(file.path) {
                return Err(Error::Path);
            }
            if previous.is_some_and(|previous| previous >= file.path) {
                return Err(Error::Order);
            }
            previous = Some(file.path);
        }
        Ok(bundle)
    }

    /// How many files it holds.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Whether it holds none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The `at`th entry, every field in range.
    fn entry(&self, at: usize) -> Result<File<'a>, Error> {
        let start = at.checked_mul(ENTRY).ok_or(Error::Entry)?;
        let entry = slice(self.index, start, ENTRY).ok_or(Error::Entry)?;
        let number = |offset| u32_at(entry, offset).and_then(|value| usize::try_from(value).ok());
        let path_offset = number(0).ok_or(Error::Entry)?;
        let path_length = usize::from(u16_at(entry, 4).ok_or(Error::Entry)?);
        let type_length = usize::from(*entry.get(6).ok_or(Error::Entry)?);
        let type_offset = number(8).ok_or(Error::Entry)?;
        let data_offset = usize_at(entry, 16).ok_or(Error::Entry)?;
        let data_length = usize_at(entry, 24).ok_or(Error::Entry)?;
        let etag: [u8; 16] = entry
            .get(32..48)
            .and_then(|etag| etag.try_into().ok())
            .ok_or(Error::Entry)?;
        let path = slice(self.strings, path_offset, path_length).ok_or(Error::Entry)?;
        let path = core::str::from_utf8(path).map_err(|_| Error::Path)?;
        let content_type = slice(self.strings, type_offset, type_length).ok_or(Error::Entry)?;
        if !type_ok(content_type) {
            return Err(Error::Type);
        }
        let content_type = core::str::from_utf8(content_type).map_err(|_| Error::Type)?;
        let contents = slice(self.data, data_offset, data_length).ok_or(Error::Entry)?;
        Ok(File {
            path,
            content_type,
            contents,
            etag,
        })
    }

    /// The file at `segments`, by binary search: at most `log2(count) + 1`
    /// entries read.
    #[must_use]
    pub fn find(&self, segments: &[String]) -> Option<File<'a>> {
        let mut low = 0_usize;
        let mut high = self.count;
        while low < high {
            let middle = low.saturating_add(high.saturating_sub(low).checked_div(2).unwrap_or(0));
            let file = self.entry(middle).ok()?;
            match compare(file.path, segments) {
                Ordering::Less => low = middle.saturating_add(1),
                Ordering::Greater => high = middle,
                Ordering::Equal => return Some(file),
            }
        }
        None
    }
}

/// A file to put in a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// Its path: segments joined by `/`.
    pub path: String,
    /// Its content type.
    pub content_type: String,
    /// Its contents.
    pub contents: Vec<u8>,
}

/// Bytes being laid out, every allocation fallible.
struct Out(Vec<u8>);

impl Out {
    fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.0
            .try_reserve(bytes.len())
            .map_err(|_| Error::Exhausted)?;
        self.0.extend_from_slice(bytes);
        Ok(())
    }

    fn u64(&mut self, value: usize) -> Result<(), Error> {
        let value = u64::try_from(value).map_err(|_| Error::Region)?;
        self.put(&value.to_le_bytes())
    }
}

/// The length of the bundle at the start of `bytes`, as its header says
/// (its data region ends it), for a bundle handed in whole pages whose rest
/// is zero. `None` for anything that is not a bundle's header, or a length
/// past `bytes`.
#[must_use]
pub fn length(bytes: &[u8]) -> Option<usize> {
    let header = bytes.get(..HEADER)?;
    if header.get(..8) != Some(MAGIC.as_slice()) {
        return None;
    }
    let end = [(16_usize, None), (24, Some(32)), (40, Some(48))]
        .into_iter()
        .map(|(offset, length)| {
            let start = usize_at(header, offset)?;
            let size = match length {
                Some(at) => usize_at(header, at)?,
                None => usize::try_from(u32_at(header, 12)?)
                    .ok()?
                    .checked_mul(ENTRY)?,
            };
            start.checked_add(size)
        })
        .try_fold(HEADER, |most, end| Some(most.max(end?)))?;
    (end <= bytes.len()).then_some(end)
}

/// Build a bundle of `files`, in any order: they are checked and sorted by
/// path. Its digest is `ferrix_sha256::digest` of what this returns.
///
/// # Errors
///
/// A path or a type [`Bundle::open`] would refuse, a path twice, too many
/// files, or no memory.
pub fn build(files: &[Source]) -> Result<Vec<u8>, Error> {
    if files.len() > MOST_ENTRIES {
        return Err(Error::Region);
    }
    let mut order: Vec<&Source> = Vec::new();
    order
        .try_reserve(files.len())
        .map_err(|_| Error::Exhausted)?;
    for file in files {
        if !path_ok(&file.path) {
            return Err(Error::Path);
        }
        if !type_ok(file.content_type.as_bytes()) {
            return Err(Error::Type);
        }
        order.push(file);
    }
    order.sort_unstable_by(|one, other| one.path.cmp(&other.path));
    if order
        .windows(2)
        .any(|pair| matches!(pair, [one, other] if one.path == other.path))
    {
        return Err(Error::Order);
    }
    let mut strings = Out(Vec::new());
    let mut data = Out(Vec::new());
    let mut index = Out(Vec::new());
    for file in &order {
        let path_offset = u32::try_from(strings.0.len()).map_err(|_| Error::Region)?;
        strings.put(file.path.as_bytes())?;
        let type_offset = u32::try_from(strings.0.len()).map_err(|_| Error::Region)?;
        strings.put(file.content_type.as_bytes())?;
        let path_length = u16::try_from(file.path.len()).map_err(|_| Error::Path)?;
        let type_length = u8::try_from(file.content_type.len()).map_err(|_| Error::Type)?;
        index.put(&path_offset.to_le_bytes())?;
        index.put(&path_length.to_le_bytes())?;
        index.put(&[type_length, 0])?;
        index.put(&type_offset.to_le_bytes())?;
        index.put(&[0; 4])?;
        index.u64(data.0.len())?;
        index.u64(file.contents.len())?;
        let digest = ferrix_sha256::digest(&file.contents);
        index.put(digest.get(..16).ok_or(Error::Exhausted)?)?;
        data.put(&file.contents)?;
    }
    let strings_offset = HEADER.checked_add(index.0.len()).ok_or(Error::Region)?;
    let data_offset = strings_offset
        .checked_add(strings.0.len())
        .ok_or(Error::Region)?;
    let count = u32::try_from(order.len()).map_err(|_| Error::Region)?;
    let mut out = Out(Vec::new());
    out.put(MAGIC)?;
    out.put(&VERSION.to_le_bytes())?;
    out.put(&count.to_le_bytes())?;
    out.u64(HEADER)?;
    out.u64(strings_offset)?;
    out.u64(strings.0.len())?;
    out.u64(data_offset)?;
    out.u64(data.0.len())?;
    out.put(&[0; 8])?;
    out.put(&index.0)?;
    out.put(&strings.0)?;
    out.put(&data.0)?;
    Ok(out.0)
}

#[cfg(test)]
mod tests;
