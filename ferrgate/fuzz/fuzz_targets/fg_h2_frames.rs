//! The HTTP/2 frame reader, under its default limits and small ones: it
//! never panics, never sticks, and any cutting of the input gives the same
//! transcript as the whole input and as one byte at a time
//! (`docs/PROTOCOLS.md` §1 rule 2). The first two bytes choose the cuts; the
//! rest is the stream, read both raw (mostly a bad preface) and after a
//! client's preface and empty SETTINGS, so the frames themselves are reached.

#![no_main]

use ferrgate_http2::Limits;
use ferrgate_http2::check::{chunking_holds, client};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let (cuts, input) = data.split_at(data.len().min(2));
    let points: Vec<usize> = cuts.iter().map(|&cut| usize::from(cut)).collect();
    let small = Limits {
        max_header_block: 64,
        continuation_frames: 2,
        ..Limits::DEFAULT
    };
    assert!(chunking_holds(&Limits::DEFAULT, input, &points));
    let framed = client(input);
    let shifted: Vec<usize> = points.iter().map(|&point| point.saturating_add(33)).collect();
    assert!(chunking_holds(&Limits::DEFAULT, &framed, &shifted));
    assert!(chunking_holds(&small, &framed, &shifted));
});
