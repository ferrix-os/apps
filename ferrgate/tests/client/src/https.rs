//! A test image of a TLS client (never in a deployment): a unit of the test
//! service on fg-net's `wire` link in netd's place, like `fg-test-client`,
//! asking `https://ferrgate.test/` at 10.0.2.15:443 once a second with a
//! rustls client on provider A offering `X25519MLKEM768` alone, the test
//! chain's leaf pinned. Every third ask a second client offers classical
//! X25519 alone and must be refused (ferrgate's TLS.md D-4). Each ask it
//! also GETs `/app/hello`, the proxied route, with an `X-Forwarded-For` of
//! its own that ferrgate must drop; a service with no proxied route answers
//! 404 and nothing is said. It never ends: a unit's end ends the whole
//! service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec;
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_test_client::native::Wire;
use ferrgate_test_client::tls::{Client, NAME, pem};
use ferrgate_unit::{Unit, sleep};
use ferrix_rt::Kernel;
use ferrix_rt::native::lift_calls;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The test chain's leaf, which the client pins.
const LEAF: &str = include_str!("../../../proc/tls/tests/data/leaf.pem");
/// How many times it asks.
const ASKS: u32 = 120;
/// The request.
const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\nConnection: close\r\n\r\n";

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The realtime clock.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        // The pinned verifier takes no time from it; rustls asks all the
        // same. A unit's realtime read was refused under max (d11f-https-2):
        // then the day the test chain was made, inside its validity.
        let nanos = lift_calls::clock_read(Kernel, 1).unwrap_or(CHAIN_MADE);
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(nanos)))
    }
}

/// 2026-12-11 00:00 UTC, in nanoseconds: the test chain's making.
const CHAIN_MADE: u64 = 1_796_947_200_000_000_000;

/// Provider A, offering the hybrid group alone (`classical` false) or
/// classical X25519 alone.
fn provider(classical: bool) -> CryptoProvider {
    let mut provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
    if classical {
        provider.kx_groups = vec![ferrgate_tlsglue::x25519_group(
            &ferrgate_provider_a::PROVIDER,
            &RANDOM,
        )];
    }
    provider
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client-tls: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-test-client-tls: no `wire` link");
        return 2;
    };
    let mut wire = Wire::new(wire);
    ferrix_rt::notice!(
        "fg-test-client-tls start {}: at 10.0.2.2 on fg-net's wire",
        unit.generation
    );
    for ask in 0..ASKS {
        hybrid(&mut wire, ask);
        proxy(&mut wire, ask);
        routing(&mut wire, ask);
        redirect(&mut wire, ask);
        if ask.is_multiple_of(3) {
            classical(&mut wire, ask);
        }
        sleep(1_000_000_000);
    }
    // A unit's end ends the service: stay, quietly.
    loop {
        sleep(60_000_000_000);
    }
}

/// The proxied request: the client's own `X-Forwarded-For`, which ferrgate
/// must drop.
const PROXIED: &[u8] = b"GET /app/hello HTTP/1.1\r\nHost: ferrgate.test\r\nX-Forwarded-For: 10.6.6.6\r\nConnection: close\r\n\r\n";

/// One HTTPS GET on the proxied route, and its line.
fn proxy(wire: &mut Wire, ask: u32) {
    let mut client = match Client::new(provider(false), Arc::new(KernelClock), pem(LEAF)) {
        Ok(client) => client,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client-tls: client refused: {why}");
            return;
        }
    };
    match wire.get_tls(&mut client, PROXIED) {
        Ok(answer) => {
            let judged = ferrgate_test_client::proxied(&answer);
            if judged.status == "HTTP/1.1 404 Not Found" {
                // A service with no proxied route.
                return;
            }
            if judged.relayed() {
                ferrix_rt::notice!(
                    "fg-test-client-tls: GET https://ferrgate.test/app/hello answered {} by the upstream through fg-proxy as GET /hello, forwarded for 10.0.2.2 over https alone, its Server and X-Powered-By dropped, x-served-by set (ask {ask})",
                    judged.status
                );
            } else {
                ferrix_rt::notice!(
                    "fg-test-client-tls: GET https://ferrgate.test/app/hello answered `{}`, forwarding {}, upstream fields {}, x-served-by {} (ask {ask}): {}",
                    judged.status,
                    if judged.forwarded {
                        "as sent"
                    } else {
                        "NOT as sent"
                    },
                    if judged.dropped { "dropped" } else { "KEPT" },
                    if judged.marked { "set" } else { "MISSING" },
                    alloc::string::String::from_utf8_lossy(
                        answer.get(..answer.len().min(400)).unwrap_or(&[])
                    )
                );
            }
        }
        Err(why) => {
            ferrix_rt::notice!(
                "fg-test-client-tls: GET https://ferrgate.test/app/hello failed: {why} (ask {ask})"
            );
        }
    }
}

/// Host routing: a Host that is not the handshake's name (421), and a
/// name the certificate covers that no router has (404).
fn routing(wire: &mut Wire, ask: u32) {
    for (sni, what) in [
        (
            NAME,
            "a request for a.sites.test on a connection for ferrgate.test",
        ),
        (
            "a.sites.test",
            "a request for a.sites.test, a name no router has,",
        ),
    ] {
        let Ok(mut client) = Client::named(provider(false), Arc::new(KernelClock), pem(LEAF), sni)
        else {
            return;
        };
        let request = b"GET / HTTP/1.1\r\nHost: a.sites.test\r\nConnection: close\r\n\r\n";
        match wire.get_tls(&mut client, request) {
            Ok(answer) => ferrix_rt::notice!(
                "fg-test-client-tls: {what} answered {} (ask {ask})",
                ferrgate_test_client::verdict(&answer).status
            ),
            Err(why) => {
                ferrix_rt::notice!("fg-test-client-tls: {what} failed: {why} (ask {ask})");
            }
        }
    }
}

/// The cleartext listener: a redirect to https, when the service has one.
fn redirect(wire: &mut Wire, ask: u32) {
    let answer =
        wire.get(b"GET /hello?x=1 HTTP/1.1\r\nHost: ferrgate.test\r\nConnection: close\r\n\r\n");
    if answer.is_empty() {
        // No cleartext listener in this service.
        return;
    }
    let location = ferrgate_test_client::field(&answer, b"location").unwrap_or("none");
    ferrix_rt::notice!(
        "fg-test-client-tls: GET http://ferrgate.test/hello?x=1 answered {} to {location} (ask {ask})",
        ferrgate_test_client::verdict(&answer).status
    );
}

/// One HTTPS GET with the hybrid group, and its line.
fn hybrid(wire: &mut Wire, ask: u32) {
    let mut client = match Client::new(provider(false), Arc::new(KernelClock), pem(LEAF)) {
        Ok(client) => client,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client-tls: client refused: {why}");
            return;
        }
    };
    match wire.get_tls(&mut client, REQUEST) {
        Ok(answer) => {
            let verdict = ferrgate_test_client::verdict(&answer);
            let group = client.group().unwrap_or_default();
            let suite = client.suite().unwrap_or_default();
            if verdict.served() {
                ferrix_rt::notice!(
                    "fg-test-client-tls: GET https://ferrgate.test/ answered {} over TLS 1.3 {group} {suite} through fg-net, fg-tls, fg-http and fg-files, the bundle's page (ask {ask})",
                    verdict.status
                );
            } else {
                ferrix_rt::notice!(
                    "fg-test-client-tls: GET https://ferrgate.test/ answered `{}` over {group} {suite}, {} bytes, the page {} (ask {ask})",
                    verdict.status,
                    answer.len(),
                    if verdict.marked { "found" } else { "not found" }
                );
            }
        }
        Err(why) => {
            ferrix_rt::notice!(
                "fg-test-client-tls: GET https://ferrgate.test/ failed: {why} (ask {ask})"
            );
        }
    }
}

/// One handshake offering classical X25519 alone, and its line: refused, or
/// not.
fn classical(wire: &mut Wire, ask: u32) {
    let mut client = match Client::new(provider(true), Arc::new(KernelClock), pem(LEAF)) {
        Ok(client) => client,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client-tls: classical client refused locally: {why}");
            return;
        }
    };
    match wire.get_tls(&mut client, REQUEST) {
        // The server's handshake_failure alert: a refusal by TLS, not a
        // connection lost or a timeout.
        Err(why) if !client.established && why.contains("HandshakeFailure") => ferrix_rt::notice!(
            "fg-test-client-tls: a client offering classical X25519 alone was refused: {why} (ask {ask})"
        ),
        Err(why) if !client.established => ferrix_rt::notice!(
            "fg-test-client-tls: a client offering classical X25519 alone got no verdict: {why} (ask {ask})"
        ),
        _ => ferrix_rt::notice!(
            "fg-test-client-tls: a client offering classical X25519 alone was ANSWERED over {} (ask {ask})",
            client.group().unwrap_or_default()
        ),
    }
}
