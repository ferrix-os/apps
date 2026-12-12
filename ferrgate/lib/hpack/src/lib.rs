//! ferrgate's HPACK (RFC 7541; `docs/PROTOCOLS.md` §1, §3.2).
//!
//! A [`Decoder`] is a value fed a header block's fragments (the payloads of a
//! `HEADERS` frame and its `CONTINUATION`s) and told where the block ends. It
//! holds no handle and calls no kernel, so the host's tests, Miri and the
//! fuzzers drive every state of it. Its rules (`docs/PROTOCOLS.md` §1, §3.2):
//!
//! * **Fragment-at-a-time correct.** A field is handed out as soon as its
//!   last byte arrives, and any split of a block into fragments, down to one
//!   byte each, gives the same fields and the same verdict ([`check`] holds it
//!   to that).
//! * **Bounded before allocated.** The header list's size (each field's name,
//!   value and 32 bytes, RFC 7541 §4.1) is counted while the block is decoded.
//!   A literal's length is checked against what is left of
//!   [`Limits::max_header_list_size`] before a byte of it is copied, and a
//!   block that would pass the limit stops there, before the rest is decoded
//!   or stored, with [`Error::HeaderListTooLarge`], which the connection layer
//!   answers `ENHANCE_YOUR_CALM`-class rather than as a compression error.
//! * **Reject, never repair.** An integer of more than 5 continuation bytes or
//!   past 32 bits, index 0 or an index past the tables, Huffman padding longer
//!   than 7 bits or not of ones, `EOS` in a string, a table size update above
//!   our `SETTINGS_HEADER_TABLE_SIZE` or after a field, and a block that ends
//!   inside a representation are each an [`Error`] with a reason code. HPACK's
//!   state is the connection's, so an error ends the connection: the decoder
//!   answers every later call with the same error.
//!
//! The decoder does not judge HTTP: pseudo-headers, upper-case names and
//! connection-specific fields are the HTTP/2 layer's to refuse. A [`Field`]
//! is its name and value as bytes, and whether it came never-indexed.
//!
//! An [`Encoder`] uses the static table, a dynamic table bounded by the
//! peer's setting and by ours (with the size updates that follows), Huffman
//! coding where it is shorter, and the never-indexed representation for
//! `authorization`, `proxy-authorization`, `set-cookie`, `cookie` values
//! longer than 20 bytes, and any field that arrived never-indexed (RFC 7541
//! §6.2.3, §7.1.3), so a compression oracle in the table cannot reach them.
//!
//! The static table and the Huffman code are generated from the RFC's text
//! by `tools/hpack_tables.py`, never typed.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used))]

extern crate alloc;

pub mod decoder;
pub mod encoder;
pub mod error;
pub mod field;
pub mod limits;
pub mod table;

pub mod huffman;
mod integer;
mod tables;

pub mod check;

pub use decoder::Decoder;
pub use encoder::Encoder;
pub use error::{Class, Error};
pub use field::{Field, FieldRef};
pub use limits::{INITIAL_TABLE_SIZE, Limits};
pub use table::Table;

#[cfg(test)]
mod examples;
#[cfg(test)]
mod tests;

/// Write the prefixed integer common to HPACK and QPACK (RFC 7541 §5.1).
/// The caller supplies the field's high bits in `flags`.
pub fn encode_prefixed<const BITS: u8>(out: &mut alloc::vec::Vec<u8>, flags: u8, value: u64) {
    const { assert!(BITS >= 1 && BITS <= 8) };
    integer::encode(out, flags, BITS, value);
}
