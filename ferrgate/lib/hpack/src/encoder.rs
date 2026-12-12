//! The encoder: fields in, a header block out (RFC 7541 §6).
//!
//! Each field is, in order of preference: an index, when the static or
//! dynamic table holds it whole; a literal added to the dynamic table, its
//! name an index when a table holds the name; or, when the entry would not
//! fit the table or the field must not be indexed, a literal left out of it.
//! A string is Huffman-coded when that is shorter.
//!
//! A field is sent never-indexed (§6.2.3) when it came that way or is one of
//! those whose values are secrets (§7.1.3, `docs/PROTOCOLS.md` §3.2):
//! `authorization`, `proxy-authorization`, `set-cookie`, and `cookie` longer
//! than 20 bytes. A shorter `cookie` is still kept out of the table, as a
//! literal without indexing: a short value is the easier one to guess
//! (§7.1.3), so no cookie is ever compared against the table.

use alloc::vec::Vec;

use crate::field::{FieldRef, field_size};
use crate::huffman;
use crate::integer;
use crate::limits::INITIAL_TABLE_SIZE;
use crate::table::{Table, static_find};

/// How a field may be represented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Indexing {
    /// Indexed, or added to the table.
    Allowed,
    /// A literal without indexing.
    Never,
    /// A never-indexed literal.
    NeverIndexed,
}

/// The cookie values sent never-indexed are those longer than this.
const SHORT_COOKIE: usize = 20;

/// How `field` may be represented.
pub(crate) fn indexing(field: FieldRef<'_>) -> Indexing {
    let name = field.name;
    if field.never_indexed
        || name.eq_ignore_ascii_case(b"authorization")
        || name.eq_ignore_ascii_case(b"proxy-authorization")
        || name.eq_ignore_ascii_case(b"set-cookie")
    {
        Indexing::NeverIndexed
    } else if name.eq_ignore_ascii_case(b"cookie") {
        if field.value.len() > SHORT_COOKIE {
            Indexing::NeverIndexed
        } else {
            Indexing::Never
        }
    } else {
        Indexing::Allowed
    }
}

/// A connection's HPACK encoder.
#[derive(Debug, Clone)]
pub struct Encoder {
    table: Table,
    /// Our own bound on the table, whatever the peer allows.
    max_table_size: usize,
    /// The size updates owed at the next block: the smallest size since the
    /// last block, and the size now (RFC 7541 §4.2).
    pending: Option<(usize, usize)>,
    huffman: bool,
}

impl Encoder {
    /// An encoder for a peer whose table starts at `peer_table_size` (in
    /// HTTP/2, [`INITIAL_TABLE_SIZE`]), holding its table at
    /// `max_table_size` at most. When that is smaller, the first block opens
    /// with the size update that says so.
    #[must_use]
    pub fn new(peer_table_size: usize, max_table_size: usize) -> Encoder {
        let chosen = peer_table_size.min(max_table_size);
        Encoder {
            table: Table::new(peer_table_size),
            max_table_size,
            pending: (chosen != peer_table_size).then_some((chosen, chosen)),
            huffman: true,
        }
    }

    /// An encoder for HTTP/2's initial table size, held at `max_table_size`.
    #[must_use]
    pub fn http2(max_table_size: usize) -> Encoder {
        Encoder::new(INITIAL_TABLE_SIZE, max_table_size)
    }

    /// The dynamic table, as the peer's decoder holds it after the blocks
    /// written so far.
    #[must_use]
    pub fn table(&self) -> &Table {
        &self.table
    }

    /// Whether strings are Huffman-coded where that is shorter (on by
    /// default).
    pub fn set_huffman(&mut self, huffman: bool) {
        self.huffman = huffman;
    }

    /// The peer's `SETTINGS_HEADER_TABLE_SIZE`, as we acknowledge it: the
    /// table follows it, within our own bound, from the next block.
    pub fn set_peer_table_size(&mut self, size: usize) {
        let chosen = size.min(self.max_table_size);
        let capacity = self.table.capacity();
        let smallest = self.pending.map_or(capacity, |(smallest, _)| smallest);
        let smallest = smallest.min(chosen);
        self.pending = if smallest == capacity && chosen == capacity {
            None
        } else {
            Some((smallest, chosen))
        };
    }

    /// Writes a header block of `fields` to `out`, opening with the size
    /// updates owed.
    pub fn encode<'a>(
        &mut self,
        fields: impl IntoIterator<Item = FieldRef<'a>>,
        out: &mut Vec<u8>,
    ) {
        if let Some((smallest, size)) = self.pending.take() {
            if smallest != size {
                self.size_update(smallest, out);
            }
            self.size_update(size, out);
        }
        for field in fields {
            self.field(field, out);
        }
    }

    fn size_update(&mut self, size: usize, out: &mut Vec<u8>) {
        integer::encode(out, 0x20, 5, wide(size));
        self.table.set_capacity(size);
    }

    fn field(&mut self, field: FieldRef<'_>, out: &mut Vec<u8>) {
        let (name, value) = (field.name, field.value);
        let indexing = indexing(field);
        let (static_full, static_name) = static_find(name, value);
        let (dynamic_full, dynamic_name) = self.table.find(name, value);
        if indexing == Indexing::Allowed
            && let Some(index) = static_full.or(dynamic_full)
        {
            integer::encode(out, 0x80, 7, wide(index));
            return;
        }
        let name_index = static_name.or(dynamic_name).unwrap_or(0);
        match indexing {
            Indexing::Allowed if field_size(name.len(), value.len()) <= self.table.capacity() => {
                integer::encode(out, 0x40, 6, wide(name_index));
                self.literal_name(name_index, name, out);
                self.string(value, out);
                self.table.insert(name.to_vec(), value.to_vec());
            }
            Indexing::NeverIndexed => {
                integer::encode(out, 0x10, 4, wide(name_index));
                self.literal_name(name_index, name, out);
                self.string(value, out);
            }
            Indexing::Allowed | Indexing::Never => {
                integer::encode(out, 0x00, 4, wide(name_index));
                self.literal_name(name_index, name, out);
                self.string(value, out);
            }
        }
    }

    fn literal_name(&self, name_index: usize, name: &[u8], out: &mut Vec<u8>) {
        if name_index == 0 {
            self.string(name, out);
        }
    }

    /// A string literal (RFC 7541 §5.2).
    fn string(&self, data: &[u8], out: &mut Vec<u8>) {
        let coded = huffman::encoded_len(data);
        if self.huffman && coded < data.len() {
            integer::encode(out, 0x80, 7, wide(coded));
            huffman::encode(data, out);
        } else {
            integer::encode(out, 0x00, 7, wide(data.len()));
            out.extend_from_slice(data);
        }
    }
}

fn wide(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}
