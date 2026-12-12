use super::*;
use ferrgate_hpack::encode_prefixed;

fn decode<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
    limit: usize,
) -> Result<Vec<Field>, Error> {
    let mut decoder = Decoder::new(limit);
    for chunk in chunks {
        decoder.feed(chunk)?;
    }
    decoder.finish()
}

fn splits(bytes: &[u8], limit: usize, expected: Result<Vec<Field>, Error>) {
    assert_eq!(decode([bytes], limit), expected);
    assert_eq!(decode(bytes.chunks(1), limit), expected);
    for at in 0..=bytes.len() {
        let (left, right) = bytes.split_at(at);
        assert_eq!(decode([left, right], limit), expected, "split at {at}");
    }
}

#[test]
fn rfc_9204_b1_literal_with_name_reference() {
    splits(
        b"\0\0\x51\x0b/index.html",
        48,
        Ok(vec![Field::new(":path", "/index.html")]),
    );
}

#[test]
fn rfc_7541_c4_huffman_string_and_qpack_static_fields() {
    // :method GET, :scheme https, :path /, :authority www.example.com.
    let bytes = b"\0\0\xd1\xd7\xc1\x50\x8c\xf1\xe3\xc2\xe5\xf2\x3a\x6b\xa0\xab\x90\xf4\xff";
    let fields = vec![
        Field::new(":method", "GET"),
        Field::new(":scheme", "https"),
        Field::new(":path", "/"),
        Field::new(":authority", "www.example.com"),
    ];
    let size = fields.iter().map(Field::size).sum::<usize>();
    assert_eq!(
        encode(fields.iter().map(Field::as_ref), size).unwrap(),
        bytes
    );
    splits(bytes, size, Ok(fields));
    splits(bytes, size.saturating_sub(1), Err(Error::SectionTooLarge));
}

#[test]
fn every_static_index_is_zero_based_and_has_a_literal_equivalent() {
    for (index, &(name, value)) in table::TABLE.iter().enumerate() {
        let mut bytes = vec![0, 0];
        encode_prefixed::<6>(&mut bytes, 0xc0, index as u64);
        let mut field = Field::new(name, value);
        splits(&bytes, field.size(), Ok(vec![field.clone()]));
        field.never_indexed = true;
        let literal = encode([field.as_ref()], field.size()).unwrap();
        assert_eq!(literal[2] & 0xf0, 0x70);
        splits(&literal, field.size(), Ok(vec![field]));
    }
    assert_eq!(table::TABLE[41].1, b"public, max-age=31536000");
    assert_eq!(table::TABLE[52].1, b"text/html; charset=utf-8");
    assert_eq!(table::TABLE[54].1, b"text/plain;charset=utf-8");
    assert_eq!(
        table::TABLE[85].1,
        b"script-src 'none'; object-src 'none'; base-uri 'none'"
    );
    splits(&[0, 0, 0xff, 36], 1000, Err(Error::BadIndex));
    splits(&[0, 0, 0x5f, 84], 1000, Err(Error::BadIndex));
}

#[test]
fn unknown_literal_name_huffman_and_raw() {
    let fields = vec![
        Field::new("x-custom-header", "aaaaaaaaa"),
        Field::new(b"\xff".to_vec(), b"\xfe".to_vec()),
        Field::new("", ""),
    ];
    let bytes = encode(fields.iter().map(Field::as_ref), 512).unwrap();
    assert_eq!(bytes[2] & 0xf8, 0x28);
    assert!(bytes.ends_with(&[0x21, 0xff, 1, 0xfe, 0x20, 0]));
    splits(&bytes, 512, Ok(fields));
}

#[test]
fn sensitive_fields_stay_literal_and_propagate_n() {
    let mut fields = vec![
        Field::new("authorization", ""),
        Field::new("proxy-authorization", "secret"),
        Field::new("cookie", ""),
        Field::new("set-cookie", ""),
        Field::new("x-private", "secret"),
    ];
    fields.last_mut().unwrap().never_indexed = true;
    let bytes = encode(fields.iter().map(Field::as_ref), 512).unwrap();
    for field in &mut fields {
        field.never_indexed = true;
    }
    splits(&bytes, 512, Ok(fields));
}

#[test]
fn nonzero_insert_count_negative_base_and_dynamic_forms() {
    for bytes in [&[1, 0][..], &[0xff, 0, 0], &[3, 0x81, 0x10, 0x11]] {
        splits(bytes, 4096, Err(Error::DynamicReference));
    }
    splits(&[0, 0x80], 4096, Err(Error::NegativeBase));
    for first in [0x80, 0xbf, 0x40, 0x60, 0x10, 0, 8] {
        splits(&[0, 0, first], 4096, Err(Error::DynamicReference));
    }
}

#[test]
fn positive_base_can_fill_62_bits_but_never_overflow() {
    let mut wire = vec![0];
    encode_prefixed::<7>(&mut wire, 0, 0x3fff_ffff_ffff_ffff);
    splits(&wire, 0, Ok(vec![]));
    let mut too_big = vec![0];
    encode_prefixed::<7>(&mut too_big, 0, 0x4000_0000_0000_0000);
    splits(&too_big, 0, Err(Error::IntegerOverflow));
    let mut runaway = vec![0, 0x7f];
    runaway.extend_from_slice(&[0x80; 9]);
    splits(&runaway, 0, Err(Error::IntegerOverflow));
}

#[test]
fn truncated_prefix_indices_lengths_and_strings() {
    for bytes in [
        &[][..],
        &[0],
        &[0, 127],
        &[0, 0, 255],
        &[0, 0, 0x5f],
        &[0, 0, 0x50],
        &[0, 0, 0x27],
        &[0, 0, 0x22, 1],
        &[0, 0, 0x20, 127],
        &[0, 0, 0x50, 0x82, 1],
    ] {
        splits(bytes, 512, Err(Error::Truncated));
    }
}

#[test]
fn huffman_padding_and_eos_are_rejected_in_both_strings() {
    for bytes in [
        &[0, 0, 0x50, 0x81, 0xff][..],
        &[0, 0, 0x29, 0],
        &[0, 0, 0x50, 0x84, 0xff, 0xff, 0xff, 0xff],
    ] {
        splits(bytes, 512, Err(Error::InvalidHuffman));
    }
}

#[test]
fn wire_lengths_and_actual_output_are_bounded_independently() {
    // The limit allows three decoded bytes. Four zeroes take only three
    // Huffman bytes and so pass the initial wire-length guard.
    splits(
        &[0, 0, 0x20, 0x83, 0, 0, 15],
        35,
        Err(Error::SectionTooLarge),
    );
    splits(
        &[0, 0, 0x20, 0x83, 0, 0, 15],
        36,
        Ok(vec![Field::new("", "0000")]),
    );
    for flags in [0, 0x80] {
        let mut wire = vec![0, 0, 0x20];
        encode_prefixed::<7>(&mut wire, flags, 0x3fff_ffff_ffff_ffff);
        splits(&wire, usize::MAX, Err(Error::SectionTooLarge));
    }
    let bytes = vec![0xff; MAX_FIELD_SECTION_SIZE];
    let field = FieldRef::new(b"x", &bytes);
    assert_eq!(encode([field], usize::MAX), Err(Error::SectionTooLarge));
    let mut wire = vec![0, 0];
    wire.extend_from_slice(&[0xc1; 1000]);
    assert_eq!(
        decode([wire.as_slice()], usize::MAX),
        Err(Error::SectionTooLarge)
    );
}

#[test]
fn field_failure_is_sticky_and_never_releases_a_partial_section() {
    let mut decoder = Decoder::default();
    let err = decoder.feed(&[0, 0, 0xc0, 0x10]).unwrap_err();
    assert_eq!(err.connection_error(), Some(0x200));
    assert_eq!(decoder.feed(&[]), Err(err));
    assert_eq!(decoder.finish(), Err(err));
    assert_eq!(Error::SectionTooLarge.connection_error(), None);
}

#[test]
fn no_encoder_instructions_and_only_stream_cancellations() {
    assert_eq!(encoder_stream(&[]), Ok(()));
    for byte in [0, 0x20, 0x40, 0x80] {
        assert_eq!(encoder_stream(&[byte]), Err(Error::EncoderStream));
    }
    let mut cancels = vec![0x40];
    encode_prefixed::<6>(&mut cancels, 0x40, 0x3fff_ffff_ffff_ffff);
    cancels.push(0x41);
    for at in 0..=cancels.len() {
        let mut stream = DecoderStream::default();
        let (left, right) = cancels.split_at(at);
        stream.feed(left).unwrap();
        stream.feed(right).unwrap();
        assert_eq!(stream.feed(&[0x80]), Err(Error::DecoderStream));
        assert_eq!(stream.feed(&[0x40]), Err(Error::DecoderStream));
    }
    for byte in [0, 1, 0x80, 0xff] {
        assert_eq!(
            DecoderStream::default().feed(&[byte]),
            Err(Error::DecoderStream)
        );
    }
    let mut invalid = Vec::new();
    encode_prefixed::<6>(&mut invalid, 0x40, 0x4000_0000_0000_0000);
    assert_eq!(
        DecoderStream::default().feed(&invalid),
        Err(Error::DecoderStream)
    );
}
