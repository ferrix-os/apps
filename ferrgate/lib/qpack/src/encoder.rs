//! Encode one complete field section (RFC 9204 §4.5).

use crate::{Error, FieldRef, MAX_FIELD_SECTION_SIZE, table::TABLE};
use alloc::{vec, vec::Vec};
use ferrgate_hpack::{
    encode_prefixed,
    encoder::{Indexing, indexing},
    field::field_size,
    huffman,
};

/// Use the smaller of the peer's maximum and our local limit.
/// Preserve N on forwarded fields, and set it on credentials and cookies.
pub fn encode<'a>(
    fields: impl IntoIterator<Item = FieldRef<'a>>,
    max_size: usize,
) -> Result<Vec<u8>, Error> {
    let mut remaining = max_size.min(MAX_FIELD_SECTION_SIZE);
    // Required Insert Count and Delta Base.
    let mut out = vec![0, 0];
    for field in fields {
        remaining = remaining
            .checked_sub(field_size(field.name.len(), field.value.len()))
            .ok_or(Error::SectionTooLarge)?;
        put(field, &mut out);
    }
    Ok(out)
}

fn put(field: FieldRef<'_>, out: &mut Vec<u8>) {
    let sensitive = indexing(field) != Indexing::Allowed;
    let mut name_index = None;
    for (index, &(name, value)) in TABLE.iter().enumerate() {
        if name != field.name {
            continue;
        }
        if !sensitive && value == field.value {
            encode_prefixed::<6>(out, 0xc0, index as u64);
            return;
        }
        name_index.get_or_insert(index);
    }
    if let Some(index) = name_index {
        let flags = if sensitive { 0x70 } else { 0x50 };
        encode_prefixed::<4>(out, flags, index as u64);
    } else {
        let flags = if sensitive { 0x30 } else { 0x20 };
        string::<3>(out, flags, field.name);
    }
    string::<7>(out, 0, field.value);
}

fn string<const BITS: u8>(out: &mut Vec<u8>, flags: u8, bytes: &[u8]) {
    let coded = huffman::encoded_len(bytes);
    if coded < bytes.len() {
        encode_prefixed::<BITS>(out, flags | (1 << BITS), coded as u64);
        huffman::encode(bytes, out);
    } else {
        encode_prefixed::<BITS>(out, flags, bytes.len() as u64);
        out.extend_from_slice(bytes);
    }
}
