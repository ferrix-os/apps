//! A test image of a TLS client (never in a deployment): a unit of the test
//! service on fg-net's `wire` link in netd's place, like `fg-test-client`,
//! asking `https://ferrgate.test/` at 10.0.2.15:443 once a second with a
//! rustls client on provider A offering `X25519MLKEM768` alone, the test
//! chain's leaf pinned. In turn with it, every fourth ask, a client offers
//! classical X25519 alone and must be refused (ferrgate's TLS.md D-4). Each ask it
//! also GETs `/app/hello`, the proxied route, with an `X-Forwarded-For` of
//! its own that ferrgate must drop; a service with no proxied route answers
//! 404 and nothing is said. It never ends: a unit's end ends the whole
//! service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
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
/// A GET slower than this, in milliseconds, is not counted served: the
/// doorbells hold it to tens of milliseconds.
const SLOW: u64 = 900;
/// How many times it asks.
const ASKS: u32 = 240;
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
    // The debug log refuses a process that writes too fast (its flood
    // marker): one ask of each kind in turn, after the page, every 2 s, so
    // each line comes again every 8 s and stays under the limit.
    for ask in 0..ASKS {
        hybrid(&mut wire, ask);
        match ask & 3 {
            0 => proxy(&mut wire, ask),
            1 => routing(&mut wire, ask),
            2 => redirect(&mut wire, ask),
            _ => classical(&mut wire, ask),
        }
        sleep(2_000_000_000);
    }
    // A unit's end ends the service: stay, quietly.
    loop {
        sleep(60_000_000_000);
    }
}

/// The proxied request: the client's own `X-Forwarded-For`, which ferrgate
/// must drop.
const PROXIED: &[u8] = b"GET /app/hello HTTP/1.1\r\nHost: ferrgate.test\r\nX-Forwarded-For: 10.6.6.6\r\nConnection: close\r\n\r\n";

/// One HTTPS request on the proxied route: what came back, or why not.
fn ask_proxy(wire: &mut Wire, request: &[u8]) -> Result<Vec<u8>, alloc::string::String> {
    let mut client = Client::new(provider(false), Arc::new(KernelClock), pem(LEAF))?;
    wire.get_tls(&mut client, request)
}

/// A POST of `length` bytes to the proxied route; with `sent` false its
/// head alone, which says the length (refused before any body is read, so
/// none is sent into a closing connection).
fn post(length: usize, sent: bool) -> Vec<u8> {
    let mut request = alloc::format!(
        "POST /app/echo HTTP/1.1\r\nHost: ferrgate.test\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    if sent {
        request.resize(request.len().saturating_add(length), b'b');
    }
    request
}

/// The proxied route: a GET, a 3000-byte body carried up whole, a 40000-
/// byte one refused 413; one line for all, said only when all hold.
fn proxy(wire: &mut Wire, ask: u32) {
    let get = match ask_proxy(wire, PROXIED) {
        Ok(answer) => answer,
        Err(why) => {
            ferrix_rt::notice!(
                "fg-test-client-tls: GET https://ferrgate.test/app/hello failed: {why} (ask {ask})"
            );
            return;
        }
    };
    let judged = ferrgate_test_client::proxied(&get);
    if judged.status == "HTTP/1.1 404 Not Found" {
        // A service with no proxied route.
        return;
    }
    let carried = ask_proxy(wire, &post(3000, true)).unwrap_or_default();
    let carried_ok = carried
        .windows(38)
        .any(|window| window == b"POST /echo HTTP/1.1; x-forwarded-for 1")
        && carried
            .windows(16)
            .any(|window| window == b"body 3000 bytes\n");
    let long = ask_proxy(wire, &post(40_000, false)).unwrap_or_default();
    let refused = ferrgate_test_client::verdict(&long).status;
    if judged.relayed() && carried_ok && refused == "HTTP/1.1 413 Content Too Large" {
        ferrix_rt::notice!(
            "fg-test-client-tls: GET https://ferrgate.test/app/hello answered {} by the upstream through fg-proxy as GET /hello, forwarded for 10.0.2.2 over https alone, its Server and X-Powered-By dropped, x-served-by set; a 3000-byte body carried up whole, a 40000-byte one refused 413 (ask {ask})",
            judged.status
        );
    } else {
        ferrix_rt::notice!(
            "fg-test-client-tls: the proxied route: GET `{}`, forwarding {}, upstream fields {}, x-served-by {}; 3000-byte body {}; 40000-byte body `{refused}` (ask {ask}): {}",
            judged.status,
            if judged.forwarded {
                "as sent"
            } else {
                "NOT as sent"
            },
            if judged.dropped { "dropped" } else { "KEPT" },
            if judged.marked { "set" } else { "MISSING" },
            if carried_ok { "carried" } else { "NOT carried" },
            alloc::string::String::from_utf8_lossy(
                carried.get(..carried.len().min(300)).unwrap_or(&[])
            )
        );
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
    let started = ferrgate_unit::now();
    let asked = wire.get_tls(&mut client, REQUEST);
    let millis = ferrgate_unit::now()
        .saturating_sub(started)
        .checked_div(1_000_000)
        .unwrap_or(0);
    match asked {
        Ok(answer) => {
            let verdict = ferrgate_test_client::verdict(&answer);
            let group = client.group().unwrap_or_default();
            let suite = client.suite().unwrap_or_default();
            if verdict.served() && millis <= SLOW {
                ferrix_rt::notice!(
                    "fg-test-client-tls: GET https://ferrgate.test/ answered {} over TLS 1.3 {group} {suite} through fg-net, fg-tls, fg-http and fg-files, the bundle's page in {millis} ms (ask {ask})",
                    verdict.status
                );
            } else if verdict.served() {
                // The doorbells' check: a handshake and a request cross four
                // processes a few times, each woken by its peer's bell; a
                // sleeper woken only by its ceiling makes it seconds.
                ferrix_rt::notice!(
                    "fg-test-client-tls: a GET took {millis} ms, past {SLOW} ms (ask {ask})"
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
