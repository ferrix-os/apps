//! The decoder's and encoder's properties, as functions the host tests and
//! the fuzz targets share (`docs/VERIFICATION.md` §2.1-§2.2):
//!
//! * **Splitting independence** ([`splitting_holds`]): a run of header
//!   blocks gives the same [`Transcript`] whole, cut into fragments anywhere,
//!   and one byte at a time.
//! * **The round trip** ([`round_trip`]): fields encoded and decoded again
//!   are the same fields, a field the encoder protects comes back
//!   never-indexed, and after each block the encoder's table is the
//!   decoder's.

use alloc::vec::Vec;

use crate::decoder::Decoder;
use crate::encoder::{Encoder, Indexing, indexing};
use crate::error::Error;
use crate::field::Field;
use crate::limits::{INITIAL_TABLE_SIZE, Limits};

/// What a decoder made of a header block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The block's fields.
    Block(Vec<Field>),
    /// The fields before the error, and the error; nothing after it is read.
    Failed(Vec<Field>, Error),
}

/// Every block's [`Outcome`], in order, up to the first failure.
pub type Transcript = Vec<Outcome>;

/// Feeds each block's fragments to one decoder, ending each block after
/// them, and records what it says.
pub fn transcript<'a, B>(limits: Limits, blocks: impl IntoIterator<Item = B>) -> Transcript
where
    B: IntoIterator<Item = &'a [u8]>,
{
    let mut decoder = Decoder::new(limits);
    let mut outcomes = Transcript::new();
    for block in blocks {
        let mut fields = Vec::new();
        let mut result = Ok(());
        for fragment in block {
            result = decoder.feed(fragment, &mut fields);
            if result.is_err() {
                break;
            }
        }
        match result.and_then(|()| decoder.end_block()) {
            Ok(()) => outcomes.push(Outcome::Block(fields)),
            Err(error) => {
                outcomes.push(Outcome::Failed(fields, error));
                return outcomes;
            }
        }
    }
    outcomes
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
    let mut pieces = Vec::with_capacity(points.len().saturating_add(1));
    let mut from = 0;
    for point in points {
        pieces.push(input.get(from..point).unwrap_or(&[]));
        from = point;
    }
    pieces.push(input.get(from..).unwrap_or(&[]));
    pieces
}

/// Whether `blocks` give the same transcript whole, each cut at `cuts`, and
/// one byte at a time.
#[must_use]
pub fn splitting_holds(limits: Limits, blocks: &[&[u8]], cuts: &[usize]) -> bool {
    let whole = transcript(limits, blocks.iter().map(|&block| [block]));
    let pieces = transcript(limits, blocks.iter().map(|&block| cut(block, cuts)));
    let bytes = transcript(limits, blocks.iter().map(|&block| block.chunks(1)));
    whole == pieces && whole == bytes
}

/// Whether `blocks` of fields, encoded by one encoder and decoded by one
/// decoder, come back the same: names and values equal, never-indexed where
/// they were sent so or the encoder protects them, and after each block the
/// two tables alike. Before block `i`, the peer's table size becomes
/// `sizes[i]` when there is one, as a `SETTINGS` change acknowledged on both
/// sides; the encoder holds its table at `max_table_size`.
#[must_use]
pub fn round_trip(
    blocks: &[Vec<Field>],
    sizes: &[usize],
    max_table_size: usize,
    huffman: bool,
) -> bool {
    let mut encoder = Encoder::new(INITIAL_TABLE_SIZE, max_table_size);
    encoder.set_huffman(huffman);
    let mut decoder = Decoder::new(Limits {
        header_table_size: INITIAL_TABLE_SIZE,
        max_header_list_size: usize::MAX,
    });
    for (at, block) in blocks.iter().enumerate() {
        if let Some(&size) = sizes.get(at) {
            encoder.set_peer_table_size(size);
            decoder.set_table_size_limit(size);
        }
        let mut encoded = Vec::new();
        encoder.encode(block.iter().map(Field::as_ref), &mut encoded);
        let mut fields = Vec::new();
        if decoder.feed(&encoded, &mut fields).is_err() || decoder.end_block().is_err() {
            return false;
        }
        let same = fields.len() == block.len()
            && fields.iter().zip(block).all(|(back, sent)| {
                back.name == sent.name
                    && back.value == sent.value
                    && back.never_indexed == (indexing(sent.as_ref()) == Indexing::NeverIndexed)
            });
        if !same || encoder.table() != decoder.table() {
            return false;
        }
    }
    true
}
