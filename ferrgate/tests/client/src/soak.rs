//! A test image of a TLS client that soaks ferrgate (never in a
//! deployment): a unit of the test service on fg-net's `wire` link in
//! netd's place. It holds 20 idle connections, then asks
//! `https://ferrgate.test/` on 1000 connections one after another; among
//! them it cuts 20 handshakes part-way and opens 140 connections, 14 at a
//! time, that pipeline a thousand requests each and read nothing. Every GET must be
//! answered 200, and the service must stay up throughout (a unit's end
//! restarts it whole, this client with it, so a restart is never counted
//! past): the N150's fg-net ran out of memory after some 85 connections
//! through a relay (finding FG-F1), and this is that case's row.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_test_client::native::Wire;
use ferrgate_test_client::tls::{Client, pem};
use ferrgate_unit::{Unit, sleep};
use ferrix_rt::Kernel;
use ferrix_rt::native::lift_calls;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The test chain's leaf, which the client pins.
const LEAF: &str = include_str!("../../../proc/tls/tests/data/leaf.pem");
/// Connections asked one after another.
const CONNECTIONS: u32 = 1000;
/// Idle connections held throughout.
const HELD: usize = 20;
/// The demo site's page, which every answer must carry.
const PAGE: &[u8] = b"<title>ferrgate: Ferrix's web server</title>";
/// The request.
const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\nConnection: close\r\n\r\n";
/// Clients that read nothing, opened together ten times.
const FLOODERS: usize = 14;
/// The request a client that reads nothing pipelines, kept alive.
const PIPELINED: &[u8] = b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n";

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The realtime clock, or the day the test chain was made.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        let nanos = lift_calls::clock_read(Kernel, 1).unwrap_or(1_796_947_200_000_000_000);
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(nanos)))
    }
}

fn provider() -> CryptoProvider {
    ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM)
}

fn client() -> Option<Client> {
    Client::new(provider(), Arc::new(KernelClock), pem(LEAF)).ok()
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client-soak: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-test-client-soak: no `wire` link");
        return 2;
    };
    let mut wire = Wire::new(wire);
    ferrix_rt::notice!(
        "fg-test-client-soak start {}: {CONNECTIONS} sequential HTTPS connections, {HELD} held idle",
        unit.generation
    );
    // Its start: a service that restarted runs it again, and its count with
    // it, so a restart is seen in its generation.
    let generation = unit.generation;
    if generation > 0 {
        // The service restarted: a unit ended, the soak failed.
        loop {
            ferrix_rt::notice!(
                "fg-test-client-soak: FAILED: start {generation}: the service restarted"
            );
            sleep(2_000_000_000);
        }
    }
    let (mut served, mut failed, mut cut, mut flooded) = (0_u32, 0_u32, 0_u32, 0_u32);
    let mut first_failure = alloc::string::String::new();
    for at in 0..CONNECTIONS {
        if at.is_multiple_of(100) {
            wire.hold(HELD);
        }
        if at % 50 == 25
            && let Some(mut hello) = client()
        {
            // Half of a ClientHello, or all of it, then gone.
            wire.cut(&mut hello, if cut.is_multiple_of(2) { 200 } else { 8192 });
            cut = cut.saturating_add(1);
        }
        if at % 100 == 50 {
            // Fourteen at once, each asking for some 2 MiB and reading none.
            let mut readers: alloc::vec::Vec<Client> =
                (0..FLOODERS).filter_map(|_| client()).collect();
            flooded = flooded.saturating_add(
                u32::try_from(wire.flood(&mut readers, PIPELINED, 1000, 3_000)).unwrap_or(0),
            );
        }
        let Some(mut asker) = client() else {
            failed = failed.saturating_add(1);
            continue;
        };
        match wire.get_tls(&mut asker, REQUEST) {
            Ok(answer)
                if ferrgate_test_client::verdict(&answer).status == "HTTP/1.1 200 OK"
                    && answer.windows(PAGE.len()).any(|window| window == PAGE) =>
            {
                served = served.saturating_add(1);
            }
            Ok(answer) => {
                failed = failed.saturating_add(1);
                if first_failure.is_empty() {
                    first_failure = alloc::format!(
                        "connection {at} answered `{}`",
                        ferrgate_test_client::verdict(&answer).status
                    );
                }
            }
            Err(why) => {
                failed = failed.saturating_add(1);
                if first_failure.is_empty() {
                    first_failure = alloc::format!("connection {at} failed: {why}");
                }
                // Each failure said, for the trace: at most 20 in a run.
                if failed <= 20 {
                    ferrix_rt::notice!("fg-test-client-soak: connection {at}: {why}");
                }
            }
        }
        if (at + 1).is_multiple_of(100) {
            ferrix_rt::notice!(
                "fg-test-client-soak: {} connections asked, {served} served, {failed} failed, {cut} cut, {flooded} that read nothing",
                at + 1
            );
        }
    }
    // The verdict, said every 2 s (the row reads lines said after its shell).
    loop {
        if failed == 0 && served == CONNECTIONS && generation == 0 && cut == 20 && flooded == 140 {
            ferrix_rt::notice!(
                "fg-test-client-soak: {CONNECTIONS} sequential HTTPS connections all answered 200 with {HELD} idle held, {cut} handshakes cut and {flooded} clients that read nothing; the service never restarted"
            );
        } else {
            ferrix_rt::notice!(
                "fg-test-client-soak: FAILED: start {generation}, {served} served, {failed} failed ({first_failure}), {cut} cut, {flooded} that read nothing"
            );
        }
        sleep(2_000_000_000);
    }
}
