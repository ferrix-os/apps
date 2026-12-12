//! RFC 7541 Appendix C, every error path, and the properties of
//! [`crate::check`] over the examples and the errors, cut every way.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use alloc::vec::Vec;

use crate::check::{Outcome, cut, round_trip, splitting_holds, transcript};
use crate::decoder::Decoder;
use crate::encoder::Encoder;
use crate::error::{Class, Error};
use crate::examples::{C2, C3, C4, C5, C6, Example};
use crate::field::{Field, FieldRef};
use crate::huffman;
use crate::integer;
use crate::limits::{INITIAL_TABLE_SIZE, Limits};
use crate::table::Table;
use crate::tables::HUFFMAN;

fn fields_of(example: &Example) -> Vec<Field> {
    example
        .fields
        .iter()
        .map(|&(name, value)| Field::new(name, value))
        .collect()
}

fn refs(example: &Example) -> impl Iterator<Item = FieldRef<'static>> + '_ {
    example
        .fields
        .iter()
        .map(|&(name, value)| FieldRef::new(name, value))
}

fn assert_table(table: &Table, example: &Example) {
    let entries: Vec<(&[u8], &[u8])> = table.iter().collect();
    let expected: Vec<(&[u8], &[u8])> = example
        .table
        .iter()
        .map(|&(name, value, _)| (name, value))
        .collect();
    assert_eq!(entries, expected, "{}: table", example.section);
    assert_eq!(
        table.size(),
        example.table_size,
        "{}: table size",
        example.section
    );
}

/// Decodes `input` as one block with a fresh decoder.
fn decode(limits: Limits, input: &[u8]) -> Result<Vec<Field>, Error> {
    let mut decoder = Decoder::new(limits);
    let mut fields = Vec::new();
    decoder.feed(input, &mut fields)?;
    decoder.end_block()?;
    Ok(fields)
}

fn error(limits: Limits, input: &[u8]) -> Error {
    match decode(limits, input) {
        Err(error) => error,
        Ok(fields) => panic!("{input:02x?} decoded to {fields:?}"),
    }
}

// C.1: integers.

#[test]
fn c1_integers_encode_and_decode_as_the_rfc_shows() {
    // C.1.1: 10 on a 5-bit prefix; C.1.2: 1337 on 5 bits; C.1.3: 42 on 8.
    let cases: [(u8, u64, &[u8]); 3] = [
        (5, 10, &[0b0000_1010]),
        (5, 1337, &[0b0001_1111, 0b1001_1010, 0b0000_1010]),
        (8, 42, &[0b0010_1010]),
    ];
    for (prefix, value, bytes) in cases {
        let mut out = Vec::new();
        integer::encode(&mut out, 0, prefix, value);
        assert_eq!(out, bytes);
        assert_eq!(
            integer::decode(bytes, prefix),
            Ok(Some((value as u32, bytes.len())))
        );
    }
    // The bits above the prefix are not the integer's.
    assert_eq!(integer::decode(&[0b1110_1010], 5), Ok(Some((10, 1))));
}

#[test]
fn integers_are_bounded_in_length_and_value() {
    let mut out = Vec::new();
    integer::encode(&mut out, 0, 7, u64::from(u32::MAX));
    assert_eq!(integer::decode(&out, 7), Ok(Some((u32::MAX, out.len()))));
    let mut out = Vec::new();
    integer::encode(&mut out, 0, 7, u64::from(u32::MAX) + 1);
    assert_eq!(integer::decode(&out, 7), Err(Error::IntegerOverflow));
    // Five continuation bytes of zeros are read; a sixth is not.
    assert_eq!(
        integer::decode(&[0x7f, 0x80, 0x80, 0x80, 0x80, 0x00], 7),
        Ok(Some((127, 6)))
    );
    assert_eq!(
        integer::decode(&[0x7f, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00], 7),
        Err(Error::IntegerTooLong)
    );
}

// C.2: one representation each, from an empty table.

#[test]
fn c2_representations_decode_as_the_rfc_shows() {
    for example in &C2 {
        let mut decoder = Decoder::new(Limits::DEFAULT);
        let mut fields = Vec::new();
        decoder.feed(example.encoded, &mut fields).unwrap();
        decoder.end_block().unwrap();
        let mut expected = fields_of(example);
        if example.section == "C.2.3" {
            expected[0].never_indexed = true;
        }
        assert_eq!(fields, expected, "{}", example.section);
        assert_table(decoder.table(), example);
    }
}

#[test]
fn c2_the_encoder_writes_what_the_rfc_shows() {
    // C.2.1 (a literal added to the table) and C.2.4 (an index).
    for example in [&C2[0], &C2[3]] {
        let mut encoder = Encoder::http2(INITIAL_TABLE_SIZE);
        encoder.set_huffman(false);
        let mut out = Vec::new();
        encoder.encode(refs(example), &mut out);
        assert_eq!(out, example.encoded, "{}", example.section);
        assert_table(encoder.table(), example);
    }
    // C.2.3: a field that came never-indexed goes on never-indexed.
    let mut encoder = Encoder::http2(INITIAL_TABLE_SIZE);
    encoder.set_huffman(false);
    let mut out = Vec::new();
    let (name, value) = C2[2].fields[0];
    encoder.encode(
        [FieldRef {
            name,
            value,
            never_indexed: true,
        }],
        &mut out,
    );
    assert_eq!(out, C2[2].encoded);
    assert!(encoder.table().is_empty());
}

// C.3 to C.6: lists on one connection.

fn decode_run(examples: &[Example], limits: Limits) {
    let mut decoder = Decoder::new(limits);
    for example in examples {
        let mut fields = Vec::new();
        decoder.feed(example.encoded, &mut fields).unwrap();
        decoder.end_block().unwrap();
        assert_eq!(fields, fields_of(example), "{}", example.section);
        assert_table(decoder.table(), example);
    }
}

const SMALL_TABLE: Limits = Limits {
    header_table_size: 256,
    max_header_list_size: 32_768,
};

#[test]
fn c3_to_c6_decode_as_the_rfc_shows() {
    decode_run(&C3, Limits::DEFAULT);
    decode_run(&C4, Limits::DEFAULT);
    decode_run(&C5, SMALL_TABLE);
    decode_run(&C6, SMALL_TABLE);
}

#[test]
fn c3_and_c4_requests_encode_as_the_rfc_shows() {
    for (examples, huffman) in [(&C3, false), (&C4, true)] {
        let mut encoder = Encoder::http2(INITIAL_TABLE_SIZE);
        encoder.set_huffman(huffman);
        for example in examples {
            let mut out = Vec::new();
            encoder.encode(refs(example), &mut out);
            assert_eq!(out, example.encoded, "{}", example.section);
            assert_table(encoder.table(), example);
        }
    }
}

#[test]
fn c5_and_c6_responses_encode_as_the_rfc_shows_but_set_cookie() {
    for (examples, huffman) in [(&C5, false), (&C6, true)] {
        let mut encoder = Encoder::new(256, INITIAL_TABLE_SIZE);
        encoder.set_huffman(huffman);
        let mut decoder = Decoder::new(SMALL_TABLE);
        for example in examples {
            let mut out = Vec::new();
            if example.section.ends_with(".3") {
                // The RFC adds set-cookie to the table; ferrgate sends it
                // never-indexed. Everything before it is as the RFC's.
                let mut before = encoder.clone();
                let mut head = Vec::new();
                let count = example.fields.len() - 1;
                before.encode(refs(example).take(count), &mut head);
                encoder.encode(refs(example), &mut out);
                assert!(example.encoded.starts_with(&head), "{}", example.section);
                assert!(out.starts_with(&head));
                // Never indexed, the name static entry 55: 0001 1111, 55 - 15.
                assert_eq!(out[head.len()..][..2], [0x1f, 0x28]);
            } else {
                encoder.encode(refs(example), &mut out);
                let mut expected = example.encoded.to_vec();
                if example.section == "C.6.2" {
                    // "307" is 3 bytes Huffman-coded and 3 raw: the RFC
                    // codes it, ferrgate only where that is shorter.
                    assert_eq!(expected[1..5], [0x83, 0x64, 0x0e, 0xff]);
                    expected.splice(1..5, [0x03, b'3', b'0', b'7']);
                }
                assert_eq!(out, expected, "{}", example.section);
                assert_table(encoder.table(), example);
            }
            let mut fields = Vec::new();
            decoder.feed(&out, &mut fields).unwrap();
            decoder.end_block().unwrap();
            let names: Vec<&[u8]> = fields.iter().map(|field| field.name.as_slice()).collect();
            let expected: Vec<&[u8]> = example.fields.iter().map(|&(name, _)| name).collect();
            assert_eq!(names, expected);
            assert_eq!(encoder.table(), decoder.table());
        }
    }
}

// Huffman.

#[test]
fn every_byte_round_trips_through_the_huffman_code() {
    let all: Vec<u8> = (0..=255).collect();
    let mut coded = Vec::new();
    huffman::encode(&all, &mut coded);
    assert_eq!(coded.len(), huffman::encoded_len(&all));
    // As a literal value, never indexed, name index 1: decoded back whole.
    let mut block = Vec::new();
    integer::encode(&mut block, 0x10, 4, 1);
    integer::encode(&mut block, 0x80, 7, coded.len() as u64);
    block.extend_from_slice(&coded);
    let fields = decode(Limits::DEFAULT, &block).unwrap();
    assert_eq!(fields[0].value, all);
    assert!(fields[0].never_indexed);
    // Each byte alone too, every padding length met on the way.
    for byte in 0..=255u8 {
        let mut coded = Vec::new();
        huffman::encode(&[byte], &mut coded);
        let mut block = vec![0x01, 0x80 | coded.len() as u8];
        block.extend_from_slice(&coded);
        assert_eq!(decode(Limits::DEFAULT, &block).unwrap()[0].value, [byte]);
    }
}

fn huffman_value(coded: &[u8]) -> Vec<u8> {
    let mut block = vec![0x01, 0x80 | coded.len() as u8];
    block.extend_from_slice(coded);
    block
}

#[test]
fn huffman_errors() {
    // EOS's code (30 ones) and two bits of padding.
    assert_eq!(HUFFMAN[256], (0x3fff_ffff, 30));
    let eos = huffman_value(&[0xff, 0xff, 0xff, 0xff]);
    assert_eq!(error(Limits::DEFAULT, &eos), Error::HuffmanEos);
    // A whole byte of padding: 8 bits.
    let long = huffman_value(&[0xff]);
    assert_eq!(error(Limits::DEFAULT, &long), Error::HuffmanPaddingTooLong);
    // A symbol and then a byte of ones: 8 + its own padding.
    let mut coded = Vec::new();
    huffman::encode(b"a", &mut coded);
    coded.push(0xff);
    assert_eq!(
        error(Limits::DEFAULT, &huffman_value(&coded)),
        Error::HuffmanPaddingTooLong
    );
    // '0' is 00000 (5 bits); padding 000 is not EOS's prefix.
    assert_eq!(HUFFMAN[usize::from(b'0')], (0x0, 5));
    let zeros = huffman_value(&[0x00]);
    assert_eq!(error(Limits::DEFAULT, &zeros), Error::HuffmanPaddingNotEos);
    // An empty Huffman string is no padding at all: allowed.
    assert_eq!(
        decode(Limits::DEFAULT, &[0x01, 0x80]).unwrap(),
        [Field::new(":authority", "")]
    );
}

// The other errors, one by one.

#[test]
fn indices() {
    assert_eq!(error(Limits::DEFAULT, &[0x80]), Error::ZeroIndex);
    assert_eq!(error(Limits::DEFAULT, &[0xbe]), Error::BadIndex);
    // A literal's name index past the tables.
    assert_eq!(error(Limits::DEFAULT, &[0x7e, 0x00]), Error::BadIndex);
    assert_eq!(error(Limits::DEFAULT, &[0x0f, 0x2f, 0x00]), Error::BadIndex);
    // 61 is the last static entry; 62 is the newest dynamic one.
    assert_eq!(
        decode(Limits::DEFAULT, &[0xbd]).unwrap(),
        [Field::new("www-authenticate", "")]
    );
    let fields = decode(Limits::DEFAULT, &[0x40, 0x01, b'a', 0x01, b'b', 0xbe]).unwrap();
    assert_eq!(fields, [Field::new("a", "b"), Field::new("a", "b")]);
    // The integer errors reach the decoder too.
    assert_eq!(
        error(Limits::DEFAULT, &[0xff, 0xff, 0xff, 0xff, 0xff, 0x0f]),
        Error::IntegerOverflow
    );
    assert_eq!(
        error(Limits::DEFAULT, &[0xff, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00]),
        Error::IntegerTooLong
    );
}

fn size_update(size: u64) -> Vec<u8> {
    let mut out = Vec::new();
    integer::encode(&mut out, 0x20, 5, size);
    out
}

#[test]
fn table_size_updates() {
    // Up to our setting, and as many as come before the first field.
    let mut block = size_update(4096);
    block.extend(size_update(0));
    block.extend(size_update(100));
    block.push(0x82);
    assert_eq!(decode(Limits::DEFAULT, &block).unwrap().len(), 1);
    assert_eq!(
        error(Limits::DEFAULT, &size_update(4097)),
        Error::TableSizeOverLimit
    );
    // After a field: late.
    let mut late = vec![0x82];
    late.extend(size_update(0));
    assert_eq!(error(Limits::DEFAULT, &late), Error::TableSizeUpdateLate);
    // A size update in a later block is fine; the table follows it.
    let mut decoder = Decoder::new(Limits::DEFAULT);
    let mut fields = Vec::new();
    decoder
        .feed(&[0x40, 0x01, b'a', 0x01, b'b'], &mut fields)
        .unwrap();
    decoder.end_block().unwrap();
    assert_eq!(decoder.table().len(), 1);
    decoder.feed(&size_update(0), &mut fields).unwrap();
    decoder.end_block().unwrap();
    assert!(decoder.table().is_empty());
    assert_eq!(decoder.table().capacity(), 0);
}

#[test]
fn a_lowered_table_size_must_be_signalled_first() {
    let mut decoder = Decoder::new(Limits::DEFAULT);
    decoder.set_table_size_limit(1024);
    let mut fields = Vec::new();
    assert_eq!(
        decoder.feed(&[0x82], &mut fields),
        Err(Error::TableSizeUpdateMissing)
    );
    // An empty block owes it as much.
    let mut decoder = Decoder::new(Limits::DEFAULT);
    decoder.set_table_size_limit(1024);
    assert_eq!(decoder.end_block(), Err(Error::TableSizeUpdateMissing));
    // Signalled, above the new limit: refused; at or below it: taken.
    let mut decoder = Decoder::new(Limits::DEFAULT);
    decoder.set_table_size_limit(1024);
    assert_eq!(
        decoder.feed(&size_update(2048), &mut fields),
        Err(Error::TableSizeOverLimit)
    );
    let mut decoder = Decoder::new(Limits::DEFAULT);
    decoder.set_table_size_limit(1024);
    let mut block = size_update(512);
    block.push(0x82);
    decoder.feed(&block, &mut fields).unwrap();
    decoder.end_block().unwrap();
    assert_eq!(decoder.table().capacity(), 512);
    // A raised limit owes nothing.
    let mut decoder = Decoder::new(Limits::DEFAULT);
    decoder.set_table_size_limit(8192);
    decoder.feed(&[0x82], &mut fields).unwrap();
    decoder.end_block().unwrap();
}

#[test]
fn a_block_must_end_between_representations() {
    for input in [
        &[0x40][..],
        &[0x40, 0x01],
        &[0x40, 0x01, b'a'],
        &[0x40, 0x01, b'a', 0x02, b'b'],
        &[0xff],
        &[0x01, 0x83, 0x00],
        &[0x3f],
    ] {
        assert_eq!(
            error(Limits::DEFAULT, input),
            Error::Truncated,
            "{input:02x?}"
        );
    }
}

#[test]
fn eviction_follows_section_4_4() {
    // A 100-byte table: "a: b" is 34; three fit two.
    let limits = Limits {
        header_table_size: 100,
        max_header_list_size: 32_768,
    };
    let mut block = Vec::new();
    for value in *b"123" {
        block.extend([0x40, 0x01, b'a', 0x01, value]);
    }
    let mut decoder = Decoder::new(limits);
    let mut fields = Vec::new();
    decoder.feed(&block, &mut fields).unwrap();
    let entries: Vec<(&[u8], &[u8])> = decoder.table().iter().collect();
    assert_eq!(entries, [(&b"a"[..], &b"3"[..]), (b"a", b"2")]);
    assert_eq!(decoder.table().size(), 68);
    // An entry larger than the table empties it, naming an entry it evicts.
    let mut big = vec![0x7e, 0x60];
    big.extend([b'x'; 0x60]);
    decoder.feed(&big, &mut fields).unwrap();
    decoder.end_block().unwrap();
    assert!(decoder.table().is_empty());
    assert_eq!(fields.last().unwrap().name, b"a");
    assert_eq!(fields.last().unwrap().value.len(), 0x60);
}

// The header list limit.

fn list_limit(size: usize) -> Limits {
    Limits {
        header_table_size: INITIAL_TABLE_SIZE,
        max_header_list_size: size,
    }
}

#[test]
fn the_header_list_is_counted_as_it_is_decoded() {
    // ":method: GET" is 7 + 3 + 32 = 42.
    assert_eq!(decode(list_limit(42), &[0x82]).unwrap().len(), 1);
    let error = error(list_limit(41), &[0x82]);
    assert_eq!(error, Error::HeaderListTooLarge);
    assert_eq!(error.class(), Class::HeaderListTooLarge);
    assert_eq!(Error::BadIndex.class(), Class::Compression);
    // Two fit 84, not 83; the first is handed out before the second fails.
    let mut decoder = Decoder::new(list_limit(83));
    let mut fields = Vec::new();
    assert_eq!(
        decoder.feed(&[0x82, 0x82], &mut fields),
        Err(Error::HeaderListTooLarge)
    );
    assert_eq!(fields.len(), 1);
    // The count starts again with each block.
    let mut decoder = Decoder::new(list_limit(42));
    for _ in 0..3 {
        decoder.feed(&[0x82], &mut fields).unwrap();
        decoder.end_block().unwrap();
    }
}

#[test]
fn a_literal_is_refused_on_its_length_before_its_bytes() {
    let limits = list_limit(100);
    // A raw value of 2^20 bytes, its length alone sent: refused at once.
    let mut block = vec![0x01];
    integer::encode(&mut block, 0x00, 7, 1 << 20);
    assert_eq!(error(limits, &block), Error::HeaderListTooLarge);
    // A raw name of 69 bytes: 69 + 32 passes 100 before the value is read.
    let mut block = vec![0x00];
    integer::encode(&mut block, 0x00, 7, 69);
    assert_eq!(error(limits, &block), Error::HeaderListTooLarge);
    // A value of 100 - 32 - 10 = 58 bytes after ":authority" fits; 59 not.
    for (length, fits) in [(58usize, true), (59, false)] {
        let mut block = vec![0x01];
        integer::encode(&mut block, 0x00, 7, length as u64);
        block.extend(core::iter::repeat_n(b'x', length));
        assert_eq!(decode(limits, &block).is_ok(), fits, "{length}");
    }
    // A Huffman value whose length alone proves it too long: at least
    // (8 * 300 - 7) / 30 = 80 symbols.
    let mut block = vec![0x01];
    integer::encode(&mut block, 0x80, 7, 300);
    assert_eq!(error(limits, &block), Error::HeaderListTooLarge);
    // A Huffman value that passes the bound as it decodes: 'a' is 5 bits,
    // so 40 bytes are 64 symbols, past 58.
    let mut coded = Vec::new();
    huffman::encode(&[b'a'; 64], &mut coded);
    assert_eq!(coded.len(), 40);
    let mut block = vec![0x01];
    integer::encode(&mut block, 0x80, 7, coded.len() as u64);
    block.extend(&coded);
    assert_eq!(error(limits, &block), Error::HeaderListTooLarge);
    // A literal's name index naming a name too long for what is left.
    assert_eq!(
        error(list_limit(40), &[0x0f, 0x0d]),
        Error::HeaderListTooLarge
    );
}

#[test]
fn a_failed_decoder_stays_failed() {
    let mut decoder = Decoder::new(Limits::DEFAULT);
    let mut fields = Vec::new();
    assert_eq!(decoder.feed(&[0x80], &mut fields), Err(Error::ZeroIndex));
    assert_eq!(decoder.feed(&[0x82], &mut fields), Err(Error::ZeroIndex));
    assert_eq!(decoder.end_block(), Err(Error::ZeroIndex));
    assert!(fields.is_empty());
}

#[test]
fn error_codes_are_distinct_and_named_for_hpack() {
    let all = [
        Error::IntegerTooLong,
        Error::IntegerOverflow,
        Error::ZeroIndex,
        Error::BadIndex,
        Error::HuffmanEos,
        Error::HuffmanPaddingTooLong,
        Error::HuffmanPaddingNotEos,
        Error::TableSizeOverLimit,
        Error::TableSizeUpdateLate,
        Error::TableSizeUpdateMissing,
        Error::Truncated,
        Error::HeaderListTooLarge,
    ];
    let mut codes: Vec<&str> = all.iter().map(|error| error.code()).collect();
    assert!(codes.iter().all(|code| code.starts_with("hpack.")));
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), all.len());
    assert_eq!(Error::IntegerOverflow.to_string(), "hpack.integer_overflow");
}

#[test]
fn limits_within_ceilings() {
    assert!(Limits::DEFAULT.within_ceilings());
    assert!(Limits::CEILING.within_ceilings());
    assert!(!list_limit(Limits::CEILING.max_header_list_size + 1).within_ceilings());
}

// The encoder.

fn encode_one(encoder: &mut Encoder, name: &str, value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    encoder.encode([FieldRef::new(name.as_bytes(), value.as_bytes())], &mut out);
    out
}

#[test]
fn secrets_are_never_indexed() {
    let mut encoder = Encoder::http2(INITIAL_TABLE_SIZE);
    encoder.set_huffman(false);
    // authorization, static name 23: 0001 1111, 23 - 15 = 8.
    assert_eq!(
        encode_one(&mut encoder, "authorization", "Basic x")[..2],
        [0x1f, 0x08]
    );
    // set-cookie, static 55.
    assert_eq!(
        encode_one(&mut encoder, "set-cookie", "a=b")[..2],
        [0x1f, 0x28]
    );
    // proxy-authorization, static 49.
    assert_eq!(
        encode_one(&mut encoder, "proxy-authorization", "x")[..2],
        [0x1f, 0x22]
    );
    // cookie, static 32: never indexed past 20 bytes, not indexed below.
    let long = "session=0123456789abcdef";
    assert_eq!(encode_one(&mut encoder, "cookie", long)[..2], [0x1f, 0x11]);
    assert_eq!(encode_one(&mut encoder, "cookie", "a=b")[..2], [0x0f, 0x11]);
    assert!(encoder.table().is_empty());
    // Sent twice, a secret is still a literal: nothing to match.
    assert_eq!(
        encode_one(&mut encoder, "authorization", "Basic x")[..2],
        [0x1f, 0x08]
    );
    // Anything else is indexed, and the second time sent as an index.
    assert_eq!(encode_one(&mut encoder, "user-agent", "x")[0], 0x40 | 58);
    assert_eq!(encode_one(&mut encoder, "user-agent", "x"), [0xbe]);
}

#[test]
fn a_field_larger_than_the_table_is_not_indexed() {
    let mut encoder = Encoder::new(64, 64);
    encoder.set_huffman(false);
    let out = encode_one(&mut encoder, "x-long", &"v".repeat(40));
    assert_eq!(out[0], 0x00);
    assert!(encoder.table().is_empty());
}

#[test]
fn the_encoder_signals_its_table_size() {
    // Our bound below the peer's: the first block says so, the next not.
    let mut encoder = Encoder::http2(256);
    assert_eq!(
        encode_one(&mut encoder, ":method", "GET"),
        [0x3f, 0xe1, 0x01, 0x82]
    );
    assert_eq!(encode_one(&mut encoder, ":method", "GET"), [0x82]);
    // The peer lowers to 0 and raises to 4096 between blocks: both said,
    // the smallest first, within our bound.
    encoder.set_peer_table_size(0);
    encoder.set_peer_table_size(4096);
    let out = encode_one(&mut encoder, ":method", "GET");
    assert_eq!(out, [0x20, 0x3f, 0xe1, 0x01, 0x82]);
    // A setting that changes nothing says nothing.
    encoder.set_peer_table_size(1024);
    encoder.set_peer_table_size(256);
    assert_eq!(encode_one(&mut encoder, ":method", "GET"), [0x82]);
}

#[test]
fn huffman_is_used_only_where_shorter() {
    let mut encoder = Encoder::http2(INITIAL_TABLE_SIZE);
    // "www.example.com" is 12 bytes coded (C.4.1); control bytes code long.
    let out = encode_one(&mut encoder, ":authority", "www.example.com");
    assert_eq!(out[1], 0x80 | 12);
    let out = encode_one(&mut encoder, "x-bin", "\u{1}\u{2}\u{3}");
    assert_eq!(out[out.len() - 4], 3);
}

// The properties.

fn example_runs() -> Vec<(Limits, Vec<&'static [u8]>)> {
    let mut runs = Vec::new();
    for (examples, limits) in [
        (&C3[..], Limits::DEFAULT),
        (&C4[..], Limits::DEFAULT),
        (&C5[..], SMALL_TABLE),
        (&C6[..], SMALL_TABLE),
    ] {
        runs.push((
            limits,
            examples.iter().map(|example| example.encoded).collect(),
        ));
    }
    for example in &C2 {
        runs.push((Limits::DEFAULT, vec![example.encoded]));
    }
    runs
}

#[test]
fn any_split_gives_the_same_transcript() {
    let mut runs = example_runs();
    // The error inputs too, and the examples under limits they break.
    let errors: [&[u8]; 8] = [
        &[0x80],
        &[0xff, 0xff, 0xff, 0xff, 0xff, 0x0f],
        &[0xff, 0x80, 0x80, 0x80, 0x80, 0x80, 0x00],
        &[0x01, 0x84, 0xff, 0xff, 0xff, 0xff],
        &[0x01, 0x81, 0xff],
        &[0x01, 0x81, 0x00],
        &[0x82, 0x20],
        &[0x40, 0x01, b'a'],
    ];
    for input in errors {
        runs.push((Limits::DEFAULT, vec![input]));
    }
    for limit in [0, 40, 100, 150, 200] {
        runs.push((
            list_limit(limit),
            C4.iter().map(|example| example.encoded).collect(),
        ));
        runs.push((
            Limits {
                header_table_size: 256,
                max_header_list_size: limit,
            },
            C6.iter().map(|example| example.encoded).collect(),
        ));
    }
    for (limits, blocks) in &runs {
        let longest = blocks.iter().map(|block| block.len()).max().unwrap_or(0);
        for first in 0..=longest {
            for second in [first + 1, first + 3, first + 7, longest / 2] {
                assert!(
                    splitting_holds(*limits, blocks, &[first, second]),
                    "{blocks:02x?} cut at {first}, {second}"
                );
            }
        }
    }
}

#[test]
fn the_transcript_of_c4_is_the_rfc_lists() {
    let blocks: Vec<&[u8]> = C4.iter().map(|example| example.encoded).collect();
    let outcomes = transcript(
        Limits::DEFAULT,
        blocks.iter().map(|&block| cut(block, &[3, 9])),
    );
    let expected: Vec<Outcome> = C4
        .iter()
        .map(|example| Outcome::Block(fields_of(example)))
        .collect();
    assert_eq!(outcomes, expected);
}

#[test]
fn fields_round_trip() {
    let mut blocks: Vec<Vec<Field>> = Vec::new();
    for examples in [&C3, &C4, &C5, &C6] {
        blocks.extend(examples.iter().map(fields_of));
    }
    blocks.push(vec![
        Field::new("authorization", "Bearer abc"),
        Field::new("cookie", "a=b"),
        Field::new("cookie", "session=0123456789abcdefghij"),
        Field {
            name: b"x-secret".to_vec(),
            value: b"s".to_vec(),
            never_indexed: true,
        },
        Field::new("x-bytes", (0..=255u8).collect::<Vec<u8>>()),
        Field::new("", ""),
        Field::new("x-big", "v".repeat(5000)),
    ]);
    blocks.push(blocks[0].clone());
    for huffman in [false, true] {
        for max in [0, 64, 256, 4096] {
            assert!(round_trip(&blocks, &[], max, huffman));
            assert!(round_trip(
                &blocks,
                &[4096, 0, 100, 4096, 300],
                max,
                huffman
            ));
        }
    }
}
