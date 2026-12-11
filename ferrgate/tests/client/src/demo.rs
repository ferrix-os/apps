//! A test image of a client for a demonstration (never in a deployment): a
//! unit of the `demo` test's service on fg-net's `wire` link in netd's
//! place, like `fg-test-client-tls`. Once, after the guest's shell is up,
//! it GETs the demo site's `/`, `/style.css` and `/ferrgate.svg` over TLS
//! 1.3 (X25519MLKEM768 alone, the test leaf pinned) and writes each whole
//! response, status line, fields and body, exactly as received, to the
//! debug log in base64 lines of 76 characters between `DEMO-BEGIN <path>`
//! and `DEMO-END <path>`, two lines a second, under the debug log's flood
//! budget. Then it stays, quietly: a unit's end ends the whole service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_test_client::native::Wire;
use ferrgate_test_client::tls::{Client, pem};
use ferrgate_unit::{Unit, sleep};
use ferrix_rt::Kernel;
use ferrix_rt::native::lift_calls;
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The test chain's leaf, which the client pins.
const LEAF: &str = include_str!("../../../proc/tls/tests/data/leaf.pem");
/// The paths shown.
const PATHS: [&str; 3] = ["/", "/style.css", "/ferrgate.svg"];
/// How long it waits for the guest's shell, so the row sees every line.
const SETTLE: u64 = 14_000_000_000;
/// The pause between two lines: two a second.
const PACE: u64 = 500_000_000;
/// 2026-12-11 00:00 UTC, in nanoseconds: the test chain's making.
const CHAIN_MADE: u64 = 1_796_947_200_000_000_000;

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The realtime clock, or the test chain's day where a unit may not read
/// it; the pinned verifier takes no time from it.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        let nanos = lift_calls::clock_read(Kernel, 1).unwrap_or(CHAIN_MADE);
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(nanos)))
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-demo-client: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-demo-client: no `wire` link");
        return 2;
    };
    let mut wire = Wire::new(wire);
    ferrix_rt::notice!(
        "fg-demo-client start {}: at 10.0.2.2 on fg-net's wire",
        unit.generation
    );
    sleep(SETTLE);
    let mut answers: Vec<(&str, Vec<u8>)> = Vec::new();
    for path in PATHS {
        let provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
        let request = alloc::format!(
            "GET {path} HTTP/1.1\r\nHost: ferrgate.test\r\nConnection: close\r\n\r\n"
        );
        let answer = Client::new(provider, Arc::new(KernelClock), pem(LEAF))
            .and_then(|mut client| wire.get_tls(&mut client, request.as_bytes()));
        match answer {
            Ok(bytes) => answers.push((path, bytes)),
            Err(why) => ferrix_rt::notice!("fg-demo-client: GET {path} failed: {why}"),
        }
    }
    for (path, bytes) in &answers {
        ferrix_rt::notice!("DEMO-BEGIN {path}");
        sleep(PACE);
        let encoded = ferrgate_test_client::base64(bytes);
        for line in encoded.as_bytes().chunks(76) {
            ferrix_rt::notice!("{}", core::str::from_utf8(line).unwrap_or(""));
            sleep(PACE);
        }
        ferrix_rt::notice!("DEMO-END {path}");
        sleep(PACE);
    }
    ferrix_rt::notice!(
        "fg-demo-client: shown {} of {} answers",
        answers.len(),
        PATHS.len()
    );
    // A unit's end ends the service: stay, quietly.
    loop {
        sleep(60_000_000_000);
    }
}
