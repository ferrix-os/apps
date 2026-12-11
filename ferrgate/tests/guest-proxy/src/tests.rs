//! The guest's proxy self-test, run on the host.

extern crate std;

use std::borrow::ToOwned;
use std::string::String;
use std::vec::Vec;

#[test]
fn the_guest_proxy_self_test_passes_on_the_host() {
    let mut lines: Vec<String> = Vec::new();
    let passed = crate::run(1_765_400_000, &mut |line| lines.push(line.to_owned()));
    assert!(passed, "{lines:#?}");
    assert_eq!(
        lines,
        [
            "fg-proxy-selftest: upstream request is ferrgate's, the client's forwarding fields \
             dropped",
            "fg-proxy-selftest: response relayed, Server and X-Powered-By dropped, secure \
             headers added",
            "fg-proxy-selftest: malformed upstream answered 502, its connection closed",
            "fg-proxy-selftest: slow upstream answered 504 at its first-byte deadline",
            "fg-proxy-selftest: pool reused its connection and held its cap",
            "fg-proxy-selftest: passed",
        ]
    );
}
