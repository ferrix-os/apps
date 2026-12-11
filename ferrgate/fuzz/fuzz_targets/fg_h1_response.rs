//! fg-proxy's upstream response parser, its limits at their defaults and
//! small: it never panics, and any cutting of the upstream's bytes gives the
//! same transcript as the whole and as one byte at a time
//! (`docs/PROTOCOLS.md` §1 rule 2, §2.5). The first byte chooses `HEAD` and
//! a cut; the rest is the stream.

#![no_main]

use ferrgate_http1::Limits;
use ferrgate_proxy::check::chunking_holds;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Some((&first, input)) = data.split_first() else {
        return;
    };
    let head_request = first & 1 == 1;
    let step = usize::from(first >> 1).max(1);
    assert!(chunking_holds(
        head_request,
        Limits::DEFAULT,
        input,
        &[step, 3]
    ));
    let small = Limits {
        header_field: 64,
        header_section: 256,
        header_count: 4,
        body: 64,
        chunk_extension: 16,
        trailer_count: 2,
        trailer_section: 64,
        ..Limits::DEFAULT
    };
    assert!(chunking_holds(head_request, small, input, &[step]));
});
