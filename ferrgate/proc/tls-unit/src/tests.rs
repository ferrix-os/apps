//! The stage driven by hand: a rustls client (the test client's) on one
//! side, the plaintext side read and written directly, the key holder (the
//! test image's start, the public test key) behind a local channel.

extern crate std;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;
use std::sync::Mutex;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::{ClientId, Holder};
use ferrgate_proto::{Alpn, Endpoint, Message, Name};
use ferrgate_ring::Kind;
use ferrgate_stage::{Out, Record, Stage};
use ferrgate_test_client::tls::Client;
use ferrgate_tls::Site;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::time_provider::TimeProvider;

use super::{EARLY_MS, MOST_EARLY, TlsStage, pem};

const LEAF: &str = include_str!("../../tls/tests/data/leaf.pem");
const CA: &str = include_str!("../../tls/tests/data/ca.pem");

/// SHA-256 over a counter: a test's generator.
#[derive(Debug)]
struct Counter(AtomicU64);

impl Random for Counter {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        for chunk in out.chunks_mut(32) {
            let count = self.0.fetch_add(1, Ordering::Relaxed);
            let mut block = [0_u8; 32];
            ferrgate_provider_a::PROVIDER
                .sha256
                .hash(&count.to_le_bytes(), &mut block);
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        Ok(())
    }
}

static RANDOM: Counter = Counter(AtomicU64::new(1));

/// The test chain's validity holds at this time.
#[derive(Debug)]
struct Clock;

impl TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(
            since.as_secs(),
        )))
    }
}

/// The holder in this process, behind its protocol.
#[derive(Debug)]
struct Local(Mutex<(Holder<'static>, ClientId)>);

impl KeyChannel for Local {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        let mut held = self.0.lock().map_err(|_| ChannelError)?;
        let (holder, client) = &mut *held;
        let client = *client;
        Ok(holder.serve(client, 0, request))
    }
}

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

fn stage() -> TlsStage {
    let site = Site {
        names: vec!["ferrgate.test".into(), "*.sites.test".into()],
        chain: vec![
            CertificateDer::from(pem(LEAF)),
            CertificateDer::from(pem(CA)),
        ],
        key: ferrgate_test_keys::KEY,
    };
    let held = ferrgate_test_keys::start(&RANDOM).unwrap();
    let config = ferrgate_tls::server_config(
        provider(false),
        Arc::new(Clock),
        &site,
        Arc::new(Local(Mutex::new(held))),
    )
    .unwrap();
    TlsStage::new(config)
}

fn client(classical: bool) -> Client {
    Client::new(provider(classical), Arc::new(Clock), pem(LEAF)).unwrap()
}

const CONNECTION: u32 = 7;

fn endpoint(port: u16) -> Endpoint {
    Endpoint {
        address: [10, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        v6: false,
        port,
    }
}

/// What the stage sent, gathered.
#[derive(Default)]
struct Seen {
    controls: Vec<Message>,
    plaintext: Vec<u8>,
    application_ends: Vec<Kind>,
    network_ends: Vec<Kind>,
}

impl Seen {
    /// Take `out`: ciphertext to the client, the rest kept.
    fn take(&mut self, out: Out, client: &mut Client) {
        for (connection, kind, payload) in out.to_network {
            assert_eq!(connection, CONNECTION);
            match kind {
                Kind::Data => client.incoming.extend_from_slice(&payload),
                _ => self.network_ends.push(kind),
            }
        }
        for (connection, kind, payload) in out.to_application {
            assert_eq!(connection, CONNECTION);
            match kind {
                Kind::Data => self.plaintext.extend_from_slice(&payload),
                _ => self.application_ends.push(kind),
            }
        }
        self.controls.extend(out.control_to_application);
        self.controls.extend(out.control_to_network);
    }
}

/// Run the client and the stage until neither has more: the client's error,
/// if it failed.
fn run(
    stage: &mut TlsStage,
    client: &mut Client,
    seen: &mut Seen,
) -> Result<(), alloc::string::String> {
    for _ in 0..32 {
        client.step()?;
        let bytes = core::mem::take(&mut client.outgoing);
        if bytes.is_empty() && client.incoming.is_empty() {
            return Ok(());
        }
        if !bytes.is_empty() {
            let mut out = Out::default();
            stage.network_record(
                Record {
                    connection: CONNECTION,
                    kind: Kind::Data,
                    payload: &bytes,
                },
                &mut out,
            );
            seen.take(out, client);
        }
    }
    Ok(())
}

fn accept(stage: &mut TlsStage) {
    let mut out = Out::default();
    stage.accepted(
        &Message::Accepted {
            connection: CONNECTION,
            listener: 0,
            peer: endpoint(40_000),
            local: endpoint(443),
        },
        &mut out,
    );
    assert!(out.to_network.is_empty() && out.control_to_network.is_empty());
}

#[test]
fn a_hybrid_client_gets_its_answer_through_the_stage() {
    let mut stage = stage();
    let mut client = client(false);
    let mut seen = Seen::default();
    accept(&mut stage);
    run(&mut stage, &mut client, &mut seen).unwrap();
    assert!(client.established);
    assert_eq!(client.group().as_deref(), Some("X25519MLKEM768"));
    assert_eq!(
        seen.controls,
        vec![Message::Opened {
            connection: CONNECTION,
            listener: 0,
            peer: endpoint(40_000),
            tls: true,
            alpn: Alpn::Http11,
            sni: Name::new(b"ferrgate.test").unwrap(),
        }]
    );
    let handshake = stage.handshakes.pop().unwrap();
    assert_eq!(handshake.group, "X25519MLKEM768");
    assert_eq!(handshake.name, "ferrgate.test");
    assert_eq!(handshake.alpn, "http/1.1");

    // The request reaches the plaintext side.
    let request = b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n";
    client.send = request.to_vec();
    run(&mut stage, &mut client, &mut seen).unwrap();
    assert_eq!(seen.plaintext, request);

    // The answer reaches the client; the plaintext side's end closes TLS
    // and then the connection.
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
    let mut out = Out::default();
    stage.application_record(
        Record {
            connection: CONNECTION,
            kind: Kind::Data,
            payload: answer,
        },
        &mut out,
    );
    stage.application_record(
        Record {
            connection: CONNECTION,
            kind: Kind::End,
            payload: &[],
        },
        &mut out,
    );
    seen.take(out, &mut client);
    client.step().unwrap();
    assert_eq!(client.received, answer);
    assert!(client.closed, "close_notify before the end");
    assert_eq!(seen.network_ends, vec![Kind::End]);
    assert!(stage.refused.is_empty());
}

#[test]
fn a_client_offering_classical_x25519_alone_is_refused() {
    let mut stage = stage();
    let mut client = client(true);
    let mut seen = Seen::default();
    accept(&mut stage);
    let refused = run(&mut stage, &mut client, &mut seen);
    assert!(refused.is_err(), "{refused:?}");
    assert!(!client.established);
    assert!(seen.controls.is_empty(), "no Opened: {:?}", seen.controls);
    assert!(seen.plaintext.is_empty());
    assert_eq!(seen.network_ends, vec![Kind::End]);
    assert_eq!(stage.refused.len(), 1);
}

#[test]
fn a_client_gone_mid_handshake_ends_the_connection() {
    let mut stage = stage();
    accept(&mut stage);
    let mut out = Out::default();
    stage.network_record(
        Record {
            connection: CONNECTION,
            kind: Kind::End,
            payload: &[],
        },
        &mut out,
    );
    assert_eq!(out.to_network, vec![(CONNECTION, Kind::End, Vec::new())]);
    assert!(out.to_application.is_empty() && out.control_to_application.is_empty());
}

#[test]
fn many_refused_handshakes_each_end_and_a_hybrid_client_is_served_after() {
    let mut stage = stage();
    let mut seen = Seen::default();
    // More than an address's 16 connections, each refused: each is ended
    // towards fg-net (which then frees its place) and none is kept.
    for _ in 0..20 {
        let mut client = client(true);
        accept(&mut stage);
        assert!(run(&mut stage, &mut client, &mut seen).is_err());
        assert_eq!(stage.open(), 0);
    }
    assert_eq!(seen.network_ends, vec![Kind::End; 20]);
    assert_eq!(stage.refused.len(), 20);
    assert!(seen.controls.is_empty());
    let mut client = client(false);
    accept(&mut stage);
    run(&mut stage, &mut client, &mut seen).unwrap();
    assert!(client.established);
    assert_eq!(stage.open(), 1);
}

#[test]
fn an_open_connection_the_client_ends_is_ended_back_through_the_plaintext_side() {
    let mut stage = stage();
    let mut client = client(false);
    let mut seen = Seen::default();
    accept(&mut stage);
    run(&mut stage, &mut client, &mut seen).unwrap();
    assert!(client.established);
    // The client's stream ends: the plaintext side hears of it, and the
    // connection waits for that side's end.
    let mut out = Out::default();
    stage.network_record(
        Record {
            connection: CONNECTION,
            kind: Kind::End,
            payload: &[],
        },
        &mut out,
    );
    seen.take(out, &mut client);
    assert_eq!(seen.application_ends, vec![Kind::End]);
    assert!(seen.network_ends.is_empty());
    assert_eq!(stage.open(), 1);
    // fg-http ends its side (as it now does on a client's end): the
    // connection is ended towards fg-net and forgotten.
    let mut out = Out::default();
    stage.application_record(
        Record {
            connection: CONNECTION,
            kind: Kind::End,
            payload: &[],
        },
        &mut out,
    );
    seen.take(out, &mut client);
    assert_eq!(seen.network_ends, vec![Kind::End]);
    assert_eq!(stage.open(), 0);
}

#[test]
fn a_chain_file_reads_leaf_first() {
    let text = include_str!("../../../tests/test-chain.pem");
    let chain = super::certificates(text);
    assert_eq!(chain, vec![pem(LEAF), pem(CA)]);
    assert!(super::certificates("no certificate here").is_empty());
}

#[test]
fn a_handshake_not_finished_in_time_is_closed() {
    let mut stage = stage();
    let mut out = Out::default();
    stage.tick(1_000, &mut out);
    accept(&mut stage);
    let mut out = Out::default();
    stage.tick(1_000 + 9_999, &mut out);
    assert!(out.to_network.is_empty(), "not yet");
    stage.tick(1_000 + 10_000, &mut out);
    assert_eq!(out.to_network, vec![(CONNECTION, Kind::End, Vec::new())]);
    assert_eq!(stage.refused.len(), 1);
}

/// FG-F2: fg-net writes a connection's `Accepted` on the link, then its
/// ClientHello on the ring; a turn that reads the ring first finds the
/// ClientHello before the `Accepted`. It is kept, and the handshake goes on
/// when the `Accepted` comes: before, it was answered with a reset and the
/// handshake waited 10 s for a ClientHello that had come.
#[test]
fn a_client_hello_before_its_accepted_is_kept_until_it() {
    let mut stage = stage();
    let mut client = client(false);
    let mut seen = Seen::default();
    client.step().unwrap();
    let hello = core::mem::take(&mut client.outgoing);
    let mut out = Out::default();
    stage.network_record(
        Record {
            connection: CONNECTION,
            kind: Kind::Data,
            payload: &hello,
        },
        &mut out,
    );
    assert!(out.to_network.is_empty(), "no reset: {:?}", out.to_network);
    assert_eq!(stage.early(), 1);
    let mut out = Out::default();
    stage.accepted(
        &Message::Accepted {
            connection: CONNECTION,
            listener: 0,
            peer: endpoint(40_000),
            local: endpoint(443),
        },
        &mut out,
    );
    assert_eq!(stage.early(), 0);
    assert!(
        out.to_network
            .iter()
            .any(|(_, kind, payload)| *kind == Kind::Data && !payload.is_empty()),
        "the server's flight"
    );
    seen.take(out, &mut client);
    run(&mut stage, &mut client, &mut seen).unwrap();
    assert!(client.established);
}

/// A record whose `Accepted` never comes is reset once `EARLY_MS` passed,
/// and the records kept are bounded.
#[test]
fn a_record_whose_accepted_never_comes_is_reset() {
    let mut stage = stage();
    let mut out = Out::default();
    stage.tick(1_000, &mut out);
    stage.network_record(
        Record {
            connection: 9,
            kind: Kind::Data,
            payload: b"hello",
        },
        &mut out,
    );
    stage.tick(1_000 + EARLY_MS - 1, &mut out);
    assert!(out.to_network.is_empty());
    stage.tick(1_000 + EARLY_MS, &mut out);
    assert_eq!(out.to_network, vec![(9, Kind::Reset, Vec::new())]);
    assert_eq!(stage.early(), 0);
    let mut out = Out::default();
    for at in 0..MOST_EARLY + 1 {
        stage.network_record(
            Record {
                connection: 100 + u32::try_from(at).unwrap(),
                kind: Kind::Data,
                payload: b"x",
            },
            &mut out,
        );
    }
    assert_eq!(stage.early(), MOST_EARLY);
    assert_eq!(out.to_network.len(), 1, "past the bound, reset at once");
}
