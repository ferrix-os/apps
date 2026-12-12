//! Why a header block is refused: a closed list, each with the reason code
//! the access log records (`docs/LOGS-AND-LODE.md`, `FG_REASON`).

use core::fmt;

/// How the connection layer answers an [`Error`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// A `COMPRESSION_ERROR` (RFC 9113 §4.3): the block cannot be read.
    Compression,
    /// The header list passed our limit: `ENHANCE_YOUR_CALM`-class
    /// (`docs/PROTOCOLS.md` §3.2). The block was well formed as far as it
    /// was read, but it was not read to its end, so the table is out of step
    /// with the peer's and the connection cannot go on either.
    HeaderListTooLarge,
}

/// Why a header block is refused. Every one ends the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// An integer with more than 5 continuation bytes.
    IntegerTooLong,
    /// An integer past `u32::MAX`.
    IntegerOverflow,
    /// An indexed field of index 0 (RFC 7541 §6.1).
    ZeroIndex,
    /// An index past the static and dynamic tables.
    BadIndex,
    /// The `EOS` symbol inside a Huffman string (RFC 7541 §5.2).
    HuffmanEos,
    /// Huffman padding longer than 7 bits.
    HuffmanPaddingTooLong,
    /// Huffman padding that is not the most significant bits of `EOS`.
    HuffmanPaddingNotEos,
    /// A dynamic table size update above our `SETTINGS_HEADER_TABLE_SIZE`
    /// (RFC 7541 §6.3).
    TableSizeOverLimit,
    /// A dynamic table size update after a field of the block (RFC 7541
    /// §4.2).
    TableSizeUpdateLate,
    /// The first block after our table size was lowered did not begin with a
    /// size update (RFC 7541 §4.2).
    TableSizeUpdateMissing,
    /// The block ended inside a representation.
    Truncated,
    /// The header list passed `max_header_list_size`.
    HeaderListTooLarge,
}

impl Error {
    /// How the connection layer answers it.
    #[must_use]
    pub const fn class(self) -> Class {
        match self {
            Error::HeaderListTooLarge => Class::HeaderListTooLarge,
            _ => Class::Compression,
        }
    }

    /// Its reason code, as the access log records it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Error::IntegerTooLong => "hpack.integer_too_long",
            Error::IntegerOverflow => "hpack.integer_overflow",
            Error::ZeroIndex => "hpack.zero_index",
            Error::BadIndex => "hpack.bad_index",
            Error::HuffmanEos => "hpack.huffman_eos",
            Error::HuffmanPaddingTooLong => "hpack.huffman_padding_too_long",
            Error::HuffmanPaddingNotEos => "hpack.huffman_padding_not_eos",
            Error::TableSizeOverLimit => "hpack.table_size_over_limit",
            Error::TableSizeUpdateLate => "hpack.table_size_update_late",
            Error::TableSizeUpdateMissing => "hpack.table_size_update_missing",
            Error::Truncated => "hpack.truncated",
            Error::HeaderListTooLarge => "hpack.header_list_too_large",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}
