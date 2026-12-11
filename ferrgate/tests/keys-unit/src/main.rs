//! `fg-keys-test`: a test image of the key holder as a unit of the service
//! (never in a deployment), its key the host tests' public test key from a
//! test TPM until Ferrix's NS-13 key store exists. It holds the `to` end of
//! `fg-tls`'s `keys` link and answers each request on it, one at a time,
//! with `ferrgate-keys`'s protocol: no private key crosses the link, only
//! transcript hashes in and signatures out. It never ends: a unit's end ends
//! the whole service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_unit::{Unit, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::handle::{Deadline, Object as _};
use ferrix_rt::native::lift_calls;

ferrix_rt::entry!(main);

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-keys-test: {why}");
            return 1;
        }
    };
    let Some(keys) = unit.end("keys") else {
        ferrix_rt::notice!("fg-keys-test: no `keys` link");
        return 2;
    };
    let (mut holder, client) = match ferrgate_test_keys::start(&RANDOM) {
        Ok(started) => started,
        Err(why) => {
            ferrix_rt::notice!("fg-keys-test: {why}");
            return 3;
        }
    };
    ferrix_rt::notice!(
        "fg-keys-test start {}: test key unsealed from a test TPM, the chain's leaf carries it; serving fg-tls",
        unit.generation
    );
    let mut request = vec![0_u8; 4096];
    let mut served: u64 = 0;
    loop {
        match read(&keys, &mut request) {
            Ok(Some((length, _))) => {
                let millis = now().checked_div(1_000_000).unwrap_or(0);
                let answer = holder.serve(client, millis, request.get(..length).unwrap_or(&[]));
                let _ = keys.write(&answer);
                served = served.saturating_add(1);
                if served == 1 {
                    ferrix_rt::notice!("fg-keys-test: first signature request answered");
                }
            }
            Ok(None) => {
                let _ = keys.wait_one(
                    Signals::READABLE | Signals::PEER_CLOSED,
                    Deadline::At(now().saturating_add(1_000_000_000)),
                );
            }
            Err(why) => {
                ferrix_rt::notice!("fg-keys-test: {why}");
                return 4;
            }
        }
    }
}
