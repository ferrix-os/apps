//! The HTTP/1.1 request parser, its limits at their defaults and small: it
//! never panics, and any cutting of the input gives the same transcript as
//! the whole input and as one byte at a time (`docs/PROTOCOLS.md` §1 rule 2).
//! The first two bytes choose the cuts; the rest is the stream.

#![no_main]

use ferrgate_http1::check::chunking_holds;
use ferrgate_http1::{Limits, Options};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let (cuts, input) = data.split_at(data.len().min(2));
    let points: Vec<usize> = cuts.iter().map(|&cut| usize::from(cut)).collect();
    assert!(chunking_holds(&Options::default(), input, &points));
    let small = Options {
        limits: Limits {
            request_target: 64,
            header_field: 64,
            header_section: 256,
            header_count: 4,
            body: 64,
            chunk_extension: 16,
            trailer_count: 2,
            trailer_section: 64,
            ..Limits::DEFAULT
        },
        ..Options::default()
    };
    assert!(chunking_holds(&small, input, &points));
});
