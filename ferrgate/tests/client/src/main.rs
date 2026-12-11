//! A test image of a client (never in a deployment): a unit of the test
//! service, holding the `from` end of fg-net's `wire` link in netd's place.
//! It runs its own Ferrix TCP/IP stack at 10.0.2.2, asks 10.0.2.15:80 for
//! `/` once a second, and says what came back, so a request is seen served
//! end to end by fg-net, fg-http and fg-files, each a process of its own.
//! It never ends: a unit's end ends the whole service.

#![no_std]
#![no_main]

extern crate alloc;

use ferrgate_heap as _;
use ferrgate_test_client::native::Wire;
use ferrgate_unit::{Unit, sleep};

ferrix_rt::entry!(main);

/// How many times it asks.
const ASKS: u32 = 120;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-test-client: no `wire` link");
        return 2;
    };
    let mut wire = Wire::new(wire);
    ferrix_rt::notice!(
        "fg-test-client start {}: at 10.0.2.2 on fg-net's wire",
        unit.generation
    );
    for ask in 0..ASKS {
        let answer =
            wire.get(b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\nConnection: close\r\n\r\n");
        let verdict = ferrgate_test_client::verdict(&answer);
        let (status, marked) = (verdict.status, verdict.marked);
        if verdict.served() {
            ferrix_rt::notice!(
                "fg-test-client: GET / answered {status} through fg-net, fg-http and fg-files, {} bytes, the bundle's page (ask {ask})",
                answer.len()
            );
        } else {
            ferrix_rt::notice!(
                "fg-test-client: GET / answered `{status}`, {} bytes, the page {} (ask {ask})",
                answer.len(),
                if marked { "found" } else { "not found" }
            );
        }
        sleep(1_000_000_000);
    }
    // A unit's end ends the service: stay, quietly.
    loop {
        sleep(60_000_000_000);
    }
}
