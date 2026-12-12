//! QPACK with no dynamic table (RFC 9204, D-24, docs/PROTOCOLS.md §4.2).
//!
//! A [`Decoder`] belongs to one field section. It consumes fragments
//! immediately and releases fields only at a valid end, in wire order.
//! It needs no connection state. Set both SETTINGS_QPACK_MAX_TABLE_CAPACITY
//! and SETTINGS_QPACK_BLOCKED_STREAMS to zero. A peer can open its instruction
//! streams even then. The HTTP/3 layer enforces their uniqueness and lifetime,
//! checks field semantics and controls stream and connection budgets.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used))]

extern crate alloc;

mod decoder;
mod encoder;
mod integer;
mod streams;
mod table;

pub use decoder::Decoder;
pub use encoder::encode;
pub use ferrgate_hpack::{Field, FieldRef};
pub use streams::{DecoderStream, encoder_stream};

/// Uncompressed field section limit, including 32 bytes per field.
pub const MAX_FIELD_SECTION_SIZE: usize = 32 * 1024;

/// Reasons for refusal. The HTTP/3 layer handles the local resource limit
/// separately from the three QPACK connection errors (RFC 9204 §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The uncompressed field section would exceed its local or peer limit.
    SectionTooLarge,
    /// A nonzero required insert count or a reference to the disabled dynamic table.
    DynamicReference,
    /// The sign bit would produce a negative base with zero required inserts.
    NegativeBase,
    /// A static table index outside 0 through 98.
    BadIndex,
    /// A prefixed integer exceeds 62 bits or nine continuation bytes.
    IntegerOverflow,
    /// A Huffman string has invalid padding or contains the EOS symbol.
    InvalidHuffman,
    /// A field section ended inside the prefix, a field or a string.
    Truncated,
    /// The peer sent an instruction while the maximum table capacity is zero.
    EncoderStream,
    /// The peer acknowledged an unsent insert or section, or sent an invalid cancellation.
    DecoderStream,
}

impl Error {
    /// QPACK connection error code, or `None` for the local size policy.
    #[must_use]
    pub const fn connection_error(self) -> Option<u64> {
        match self {
            Self::SectionTooLarge => None,
            Self::EncoderStream => Some(0x201),
            Self::DecoderStream => Some(0x202),
            _ => Some(0x200),
        }
    }

    /// Stable reason for the access log.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::SectionTooLarge => "qpack.section_too_large",
            Self::DynamicReference => "qpack.dynamic_reference",
            Self::NegativeBase => "qpack.negative_base",
            Self::BadIndex => "qpack.bad_index",
            Self::IntegerOverflow => "qpack.integer_overflow",
            Self::InvalidHuffman => "qpack.invalid_huffman",
            Self::Truncated => "qpack.truncated",
            Self::EncoderStream => "qpack.encoder_stream",
            Self::DecoderStream => "qpack.decoder_stream",
        }
    }
}

#[cfg(test)]
mod tests;
