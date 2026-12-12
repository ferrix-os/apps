//! QPACK splittings and round trips. Never-indexed fields must stay so,
//! and a decoder-stream cancellation may span any number of fragments.
#![no_main]

use ferrgate_qpack::{Decoder, DecoderStream, Error, Field, MAX_FIELD_SECTION_SIZE, encode};
use libfuzzer_sys::fuzz_target;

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

fuzz_target!(|bytes: &[u8]| {
    let Some((&cut, input)) = bytes.split_first() else {
        return;
    };
    let (a, b) = input.split_at(usize::from(cut).min(input.len()));
    for limit in [MAX_FIELD_SECTION_SIZE, 512] {
        let decoded = decode([input], limit);
        assert_eq!(decoded, decode(input.chunks(1), limit));
        assert_eq!(decoded, decode([a, b], limit));
        if let Ok(fields) = decoded {
            assert!(fields.iter().map(Field::size).sum::<usize>() <= limit);
            let wire = encode(fields.iter().map(Field::as_ref), limit).unwrap();
            let back = decode(wire.chunks(1), limit).unwrap();
            assert_eq!(fields.len(), back.len());
            for (field, result) in fields.iter().zip(back) {
                assert_eq!(field.name, result.name);
                assert_eq!(field.value, result.value);
                assert!(!field.never_indexed || result.never_indexed);
            }
        }
    }

    let mut stream = DecoderStream::default();
    let split = stream.feed(a).and_then(|()| stream.feed(b));
    assert_eq!(split, DecoderStream::default().feed(input));
});
