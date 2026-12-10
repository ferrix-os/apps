//! The path rules: no panic; an accepted path holds no `.`, `..` or empty
//! segment, every segment passes `check_segment`, and its encoding reads
//! back as itself (decoding once is idempotent).

#![no_main]

use ferrgate_pathrules::{CanonicalPath, Limits, Options, Slashes, check_segment};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    for slashes in [Slashes::Refuse, Slashes::Merge] {
        let options = Options {
            limits: Limits::DEFAULT,
            slashes,
        };
        let Ok(path) = CanonicalPath::parse(data, &options) else {
            continue;
        };
        for segment in path.segments() {
            assert!(check_segment(segment, &options.limits).is_ok());
        }
        let encoded = path.encode();
        let again = CanonicalPath::parse(encoded.as_bytes(), &options);
        assert_eq!(again.as_ref(), Ok(&path));
    }
});
