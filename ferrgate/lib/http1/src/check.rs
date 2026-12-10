//! The parser's properties, as functions the host tests and the fuzz targets
//! share (`docs/VERIFICATION.md` §2.1-§2.2):
//!
//! * **Chunking independence** ([`chunking_holds`]): any split of an input
//!   into chunks gives the same [`Transcript`] as the whole input, and as the
//!   input fed one byte at a time.
//! * **The upstream round trip** ([`upstream_round_trip`]): an accepted head,
//!   written for an upstream and read back, is the same request.

use alloc::vec::Vec;

use crate::head::{Field, RequestHead};
use crate::limits::Options;
use crate::parser::{Event, RequestParser};
use crate::refusal::Refusal;
use crate::upstream::write_head;

/// What a parser made of an input: its events, each body's data joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// A head.
    Head(RequestHead),
    /// Body data, joined across [`Event::Data`]s.
    Body(Vec<u8>),
    /// A body's end.
    End,
    /// A refusal, after which nothing was read.
    Refused(Refusal),
}

/// Every [`Item`] of an input, in order.
pub type Transcript = Vec<Item>;

/// Feed `chunks` to a parser, one after another, and record what it says.
pub fn transcript<'a>(options: &Options, chunks: impl IntoIterator<Item = &'a [u8]>) -> Transcript {
    let mut parser = RequestParser::new(options.clone());
    let mut items = Transcript::new();
    for chunk in chunks {
        let mut rest = chunk;
        // Every event but NeedMore either takes a byte or moves the parser to
        // a state that takes one next; this bound only guards the guard.
        let mut turns = rest.len().saturating_mul(4).saturating_add(16);
        while turns > 0 {
            turns = turns.saturating_sub(1);
            let (taken, event) = parser.advance(rest);
            rest = rest.get(taken..).unwrap_or(&[]);
            match event {
                Event::NeedMore => break,
                Event::Head(head) => items.push(Item::Head(*head)),
                Event::Data(data) => match items.last_mut() {
                    Some(Item::Body(body)) => body.extend_from_slice(data),
                    _ => items.push(Item::Body(data.to_vec())),
                },
                Event::End => items.push(Item::End),
                Event::Refused(refusal) => {
                    items.push(Item::Refused(refusal));
                    return items;
                }
            }
        }
    }
    items
}

/// `input` cut at `cuts` (offsets, in any order; those past the end are
/// ignored).
#[must_use]
pub fn cut<'a>(input: &'a [u8], cuts: &[usize]) -> Vec<&'a [u8]> {
    let mut points: Vec<usize> = cuts
        .iter()
        .copied()
        .filter(|&point| point > 0 && point < input.len())
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut chunks = Vec::with_capacity(points.len().saturating_add(1));
    let mut from = 0;
    for point in points {
        chunks.push(input.get(from..point).unwrap_or(&[]));
        from = point;
    }
    chunks.push(input.get(from..).unwrap_or(&[]));
    chunks
}

/// Whether `input` gives the same transcript whole, cut at `cuts`, and one
/// byte at a time.
#[must_use]
pub fn chunking_holds(options: &Options, input: &[u8], cuts: &[usize]) -> bool {
    let whole = transcript(options, [input]);
    let pieces = transcript(options, cut(input, cuts));
    let bytes = transcript(options, input.chunks(1));
    whole == pieces && whole == bytes
}

/// Whether two heads are the same request to an upstream: the same method,
/// path, query, host and end-to-end fields, and the same framing.
#[must_use]
pub fn same_request(one: &RequestHead, other: &RequestHead) -> bool {
    one.method == other.method
        && one.path == other.path
        && one.query == other.query
        && one.authority == other.authority
        && one.fields == other.fields
        && one.framing == other.framing
}

/// For every head `input` gives, whether writing it for an upstream and
/// reading that back gives the same request. Refusals and bodies are not
/// compared: only what is accepted goes upstream.
#[must_use]
pub fn upstream_round_trip(options: &Options, input: &[u8]) -> bool {
    let extra: [Field; 0] = [];
    transcript(options, [input]).iter().all(|item| {
        let Item::Head(head) = item else {
            return true;
        };
        let mut written = Vec::new();
        let host = alloc::format!("{}", head.authority);
        if write_head(head, &host, &extra, head.framing, &mut written).is_err() {
            return false;
        }
        let mut upstream = options.clone();
        upstream.http10 = true;
        upstream.host_port = None;
        let back = transcript(&upstream, [written.as_slice()]);
        matches!(back.first(), Some(Item::Head(again)) if same_request(head, again))
    })
}
