//! Parse, write for an upstream, parse again: every accepted head reads back
//! as the same request (`docs/VERIFICATION.md` §2.2, the smuggling oracle).

#![no_main]

use ferrgate_http1::Options;
use ferrgate_http1::check::upstream_round_trip;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    assert!(upstream_round_trip(&Options::default(), data));
});
