//! `fg-tls-selftest`'s logic: the key holder's start with a test TPM, then
//! a TLS 1.3 handshake between `fg-tls`'s connection and a rustls client,
//! both on provider A, the server's CertificateVerify signed by the key
//! holder over its protocol with the host tests' test key (sealed in the test
//! TPM: no deployment key, and no platform TPM service yet).
//!
//! The same function runs on the host (its test below) and in a guest under
//! `max` (`main.rs`, the app test `tls`), where the generator is the
//! kernel's and the clock the kernel's realtime clock. One process holds
//! both ends and the holder: it shows the code works on Ferrix's native
//! targets, not the process isolation, which waits for the processes.
//!
//! What it says, one line each, all starting `fg-tls-selftest: `:
//! the provider's known answers, the handshake with its group, suite, name
//! and protocol, the data both ways, the refusal of a classical-only client,
//! and `passed` last; or `FAILED: <why>`.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use ferrgate_keyproto::{KeyChannel, KeyId};
use ferrgate_keys::provision::{TestTpm, provision};
use ferrgate_keys::{ClientId, Grant, HeldKey, Holder, Purpose};
use ferrgate_tls::Site;
use ferrgate_tls::conn::{Phase, TlsConnection};
use rustls::client::UnbufferedClientConnection;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::time_provider::TimeProvider;
use rustls::unbuffered::{ConnectionState, EncodeError, InsufficientSizeError, UnbufferedStatus};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};

/// The test CA, the test leaf and its key: the host tests' fixtures.
const CA: &str = include_str!("../../../proc/tls/tests/data/ca.pem");
/// The leaf, for `ferrgate.test` and `*.sites.test`.
const LEAF: &str = include_str!("../../../proc/tls/tests/data/leaf.pem");
/// The leaf's key, PKCS#8: a public test key.
const LEAF_KEY: &str = include_str!("../../../proc/tls/tests/data/leaf.key.pem");

/// The key's id at the holder.
pub const KEY: KeyId = 1;

#[cfg(test)]
mod tests;

/// The line prefix.
const PREFIX: &str = "fg-tls-selftest: ";

/// Base64 (RFC 4648) of a PEM block's body, the first block in `text`.
#[must_use]
pub fn pem(text: &str) -> Vec<u8> {
    let mut bits = 0_u32;
    let mut count = 0_u32;
    let mut out = Vec::new();
    let body = text
        .lines()
        .skip_while(|line| !line.starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|line| !line.starts_with("-----END"));
    for byte in body.flat_map(str::bytes) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(((bits >> count) & 0xff) as u8);
        }
    }
    out
}

/// The names the test key's certificate carries.
const NAMES: [&str; 2] = ["ferrgate.test", "*.sites.test"];

/// The holder as it starts with the platform's TPM, here a test TPM whose
/// slot holds the test key's scalar, and the image's chain: unsealed, the
/// chain's leaf compared with it, then serving; and the one channel it
/// grants. Before that, a first start on an empty test TPM: a key generated
/// and sealed, and a request for the names made. `say` gets a line for each.
///
/// # Errors
///
/// The step that failed, as text.
pub fn holder(
    random: &'static dyn Random,
    say: &mut dyn FnMut(&str),
) -> Result<(Holder<'static>, ClientId), String> {
    let mut empty = TestTpm::default();
    let first = provision(&mut empty, SLOT, random, &NAMES, Some(LEAF))
        .map_err(|error| format!("first start: {error:?}"))?;
    if !first.generated || first.ready || empty.calls.seal != 1 {
        return Err(format!("first start: {first:?}"));
    }
    if !first
        .csr_pem
        .starts_with("-----BEGIN CERTIFICATE REQUEST-----")
    {
        return Err("first start: no certificate request".into());
    }
    say(&format!(
        "{PREFIX}first start generated and sealed a key, printed a request, serves nothing yet"
    ));

    let key = pem(LEAF_KEY);
    let scalar = ferrgate_keys::pkcs8::parse_p256(&key)
        .map_err(|error| format!("test key: {error:?}"))?
        .scalar;
    let mut tpm = TestTpm::sealed(SLOT, scalar.as_slice());
    let started = provision(&mut tpm, SLOT, random, &NAMES, Some(LEAF))
        .map_err(|error| format!("start: {error:?}"))?;
    if !started.ready || started.generated {
        return Err(format!("start: {started:?}"));
    }
    say(&format!(
        "{PREFIX}key unsealed from the test TPM, the chain's leaf carries it"
    ));
    let mut holder = Holder::new(
        vec![HeldKey {
            id: KEY,
            purpose: Purpose::Tls13Server,
            backend: alloc::boxed::Box::new(started.backend),
        }],
        random,
    )
    .map_err(|error| format!("holder: {error:?}"))?;
    let client = holder.open(
        Grant {
            keys: vec![(KEY, Purpose::Tls13Server)],
            per_second: 100,
            burst: 100,
        },
        0,
    );
    Ok((holder, client))
}

/// The test TPM's slot.
const SLOT: u32 = 1;

/// Run the self-test; `say` gets each line. Whether it passed.
pub fn run(
    random: &'static dyn Random,
    time: Arc<dyn TimeProvider>,
    channel: Arc<dyn KeyChannel>,
    say: &mut dyn FnMut(&str),
) -> bool {
    match steps(random, time, channel, say) {
        Ok(()) => {
            say(&format!("{PREFIX}passed"));
            true
        }
        Err(why) => {
            say(&format!("{PREFIX}FAILED: {why}"));
            false
        }
    }
}

/// The steps, the first failure's reason.
fn steps(
    random: &'static dyn Random,
    time: Arc<dyn TimeProvider>,
    channel: Arc<dyn KeyChannel>,
    say: &mut dyn FnMut(&str),
) -> Result<(), String> {
    ferrgate_provider_a::self_test(&ferrgate_provider_a::PROVIDER)
        .map_err(|failed| format!("provider A known answer: {}", failed.0))?;
    say(&format!("{PREFIX}provider A known answers ok"));

    let provider = || ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, random);
    let site = Site {
        names: vec!["ferrgate.test".into(), "*.sites.test".into()],
        chain: vec![
            CertificateDer::from(pem(LEAF)),
            CertificateDer::from(pem(CA)),
        ],
        key: KEY,
        versions: ferrgate_tls::Versions::HTTP1,
    };
    let config = ferrgate_tls::server_config(provider(), time.clone(), &site, channel)
        .map_err(|error| format!("server setup: {error:?}"))?;

    // The handshake, then a request and an answer.
    let mut server =
        TlsConnection::new(config.clone()).map_err(|error| format!("server: {error:?}"))?;
    let mut client = Client::new(provider(), time.clone())?;
    client
        .send
        .extend_from_slice(b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n");
    pump(&mut client, &mut server)?;
    if server.phase() != &Phase::Open {
        return Err(format!("handshake: the server is {:?}", server.phase()));
    }
    say(&format!(
        "{PREFIX}handshake ok {:?} {:?} {} {}",
        server
            .key_exchange_group()
            .ok_or_else(|| String::from("no group"))?,
        server
            .cipher_suite()
            .ok_or_else(|| String::from("no suite"))?,
        server.server_name().unwrap_or("-"),
        String::from_utf8_lossy(server.alpn().unwrap_or(b"-")),
    ));
    if server.take_plaintext() != b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n" {
        return Err("data: the server read something else".into());
    }
    server
        .send(b"HTTP/1.1 204 No Content\r\n\r\n")
        .map_err(|_| String::from("data: the server could not send"))?;
    server.close();
    pump(&mut client, &mut server)?;
    if client.received != b"HTTP/1.1 204 No Content\r\n\r\n" {
        return Err("data: the client read something else".into());
    }
    say(&format!("{PREFIX}data ok both ways"));

    // A client offering only classical X25519: refused (D-4).
    let mut classical = provider();
    classical.kx_groups = vec![ferrgate_tlsglue::x25519_group(
        &ferrgate_provider_a::PROVIDER,
        random,
    )];
    let mut server = TlsConnection::new(config).map_err(|error| format!("server: {error:?}"))?;
    let mut client = Client::new(classical, time)?;
    let refused = pump(&mut client, &mut server).is_err();
    if !(refused && matches!(server.phase(), Phase::Failed(_))) {
        return Err(format!(
            "a classical-only client was not refused: {:?}",
            server.phase()
        ));
    }
    say(&format!("{PREFIX}classical X25519 refused"));
    Ok(())
}

/// A rustls client over the unbuffered API, pinned to the test leaf.
struct Client {
    /// rustls's state.
    conn: UnbufferedClientConnection,
    /// Ciphertext from the server, not yet read.
    incoming: Vec<u8>,
    /// Ciphertext to the server.
    outgoing: Vec<u8>,
    /// Plaintext to send once it may be.
    send: Vec<u8>,
    /// Plaintext read.
    received: Vec<u8>,
}

impl Client {
    /// A client for `ferrgate.test` offering `http/1.1`.
    fn new(provider: CryptoProvider, time: Arc<dyn TimeProvider>) -> Result<Self, String> {
        let algorithms = provider.signature_verification_algorithms;
        let mut config = ClientConfig::builder_with_details(Arc::new(provider), time)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|error| format!("client: {error:?}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(Pinned {
                leaf: pem(LEAF),
                algorithms,
            }))
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let name =
            ServerName::try_from("ferrgate.test").map_err(|_| String::from("client: the name"))?;
        let conn = UnbufferedClientConnection::new(Arc::new(config), name)
            .map_err(|error| format!("client: {error:?}"))?;
        Ok(Self {
            conn,
            incoming: Vec::new(),
            outgoing: Vec::new(),
            send: Vec::new(),
            received: Vec::new(),
        })
    }

    /// Run rustls until it waits.
    ///
    /// # Errors
    ///
    /// rustls's error, as text.
    fn step(&mut self) -> Result<(), String> {
        loop {
            let UnbufferedStatus { mut discard, state } =
                self.conn.process_tls_records(&mut self.incoming);
            let mut again = true;
            match state.map_err(|error| format!("client: {error:?}"))? {
                ConnectionState::EncodeTlsData(mut encode) => {
                    encode_into(&mut self.outgoing, |buffer| encode.encode(buffer));
                }
                ConnectionState::TransmitTlsData(transmit) => transmit.done(),
                ConnectionState::ReadTraffic(mut read) => {
                    while let Some(record) = read.next_record() {
                        let record = record.map_err(|error| format!("client: {error:?}"))?;
                        discard += record.discard;
                        self.received.extend_from_slice(record.payload);
                    }
                }
                ConnectionState::WriteTraffic(mut write) => {
                    let data = core::mem::take(&mut self.send);
                    encrypt_into(&mut write, &data, &mut self.outgoing);
                    again = false;
                }
                ConnectionState::PeerClosed => {}
                _ => again = false,
            }
            let discard = discard.min(self.incoming.len());
            let _ = self.incoming.drain(..discard);
            if !again {
                return Ok(());
            }
        }
    }
}

/// Encrypt `data`, if any, into `outgoing`.
fn encrypt_into(
    write: &mut rustls::unbuffered::WriteTraffic<'_, rustls::client::ClientConnectionData>,
    data: &[u8],
    outgoing: &mut Vec<u8>,
) {
    if data.is_empty() {
        return;
    }
    encode_into(outgoing, |buffer| {
        write
            .encrypt(data, buffer)
            .map_err(|_| EncodeError::AlreadyEncoded)
    });
}

/// Move bytes both ways until neither side has any to move.
///
/// # Errors
///
/// The client's error.
fn pump(client: &mut Client, server: &mut TlsConnection) -> Result<(), String> {
    for _ in 0..64 {
        client.step()?;
        let to_server = core::mem::take(&mut client.outgoing);
        if !to_server.is_empty() {
            server.receive(&to_server);
        }
        let to_client = server.take_outgoing();
        if to_server.is_empty() && to_client.is_empty() {
            return Ok(());
        }
        client.incoming.extend_from_slice(&to_client);
    }
    Err("the exchange did not settle".into())
}

/// Append what `write` writes to `outgoing`, growing the space it gets.
fn encode_into(
    outgoing: &mut Vec<u8>,
    mut write: impl FnMut(&mut [u8]) -> Result<usize, EncodeError>,
) {
    let mut space = 4096;
    loop {
        let start = outgoing.len();
        outgoing.resize(start + space, 0);
        let result = write(outgoing.get_mut(start..).unwrap_or_default());
        match result {
            Ok(written) => {
                outgoing.truncate(start + written);
                return;
            }
            Err(EncodeError::InsufficientSize(InsufficientSizeError { required_size }))
                if required_size > space =>
            {
                outgoing.truncate(start);
                space = required_size;
            }
            Err(_) => {
                outgoing.truncate(start);
                return;
            }
        }
    }
}

/// The client's verifier: the test leaf, pinned, and the CertificateVerify
/// checked with provider A's ECDSA P-256.
#[derive(Debug)]
struct Pinned {
    /// The leaf's DER.
    leaf: Vec<u8>,
    /// Provider A's verification algorithms.
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.leaf.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
