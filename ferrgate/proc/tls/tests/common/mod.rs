//! What the TLS host tests share: the fixtures, a test generator, the key
//! holder on a thread of its own standing for the `fg-keys` process with a
//! tap on its channel, and a rustls client on provider A.

#![allow(dead_code, reason = "each test file uses part of it")]

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::source::MemorySource;
use ferrgate_keys::{Grant, Holder, KeySpec, Purpose};
use ferrgate_tls::conn::{Phase, TlsConnection};
use ferrgate_tls::{SetupError, Site, Versions};
use rustls::pki_types::CertificateDer;

pub const CA: &str = include_str!("../data/ca.pem");
pub const LEAF: &str = include_str!("../data/leaf.pem");
pub const LEAF_KEY: &str = include_str!("../data/leaf.key.pem");
pub const RSA: &str = include_str!("../data/rsa.pem");
pub const OTHER_KEY: &str = include_str!("../data/other.key.pem");

/// The key id the tests give the leaf's key.
pub const KEY: u16 = 1;

/// Base64 (RFC 4648), as PEM carries it.
pub fn base64(text: &str) -> Vec<u8> {
    let mut bits = 0_u32;
    let mut count = 0;
    let mut out = Vec::new();
    for byte in text.bytes() {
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
            out.push((bits >> count) as u8);
        }
    }
    out
}

/// Every PEM block's DER in `text`, in order.
pub fn pem(text: &str) -> Vec<Vec<u8>> {
    let mut blocks = Vec::new();
    let mut inside: Option<String> = None;
    for line in text.lines() {
        if line.starts_with("-----BEGIN ") {
            inside = Some(String::new());
        } else if line.starts_with("-----END ") {
            if let Some(body) = inside.take() {
                blocks.push(base64(&body));
            }
        } else if let Some(body) = inside.as_mut() {
            body.push_str(line);
        }
    }
    blocks
}

/// The first PEM block's DER.
pub fn der(text: &str) -> Vec<u8> {
    pem(text).remove(0)
}

/// A hex fixture's bytes, `#` lines skipped.
pub fn hex(text: &str) -> Vec<u8> {
    let digits: String = text.lines().filter(|line| !line.starts_with('#')).collect();
    (0..digits.len() / 2)
        .map(|index| u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16).unwrap())
        .collect()
}

/// A test generator: SHA-256 in counter mode over a seed from the host's
/// hasher keys and clock. For tests only; on Ferrix the kernel's.
#[derive(Debug)]
pub struct TestRandom {
    seed: [u8; 32],
    counter: Mutex<u64>,
}

impl TestRandom {
    pub fn leaked() -> &'static Self {
        use std::hash::{BuildHasher, Hasher};
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        );
        let mut seed = [0_u8; 32];
        ferrgate_provider_a::PROVIDER
            .sha256
            .hash(&hasher.finish().to_le_bytes(), &mut seed);
        Box::leak(Box::new(Self {
            seed,
            counter: Mutex::new(0),
        }))
    }
}

impl Random for TestRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        for chunk in out.chunks_mut(32) {
            let mut counter = self.counter.lock().map_err(|_| RandomFailed)?;
            *counter += 1;
            let mut input = self.seed.to_vec();
            input.extend_from_slice(&counter.to_le_bytes());
            let mut block = [0_u8; 32];
            ferrgate_provider_a::PROVIDER
                .sha256
                .hash(&input, &mut block);
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        Ok(())
    }
}

/// Everything that crossed the channel, both ways, in order.
pub type Tap = Arc<Mutex<Vec<Vec<u8>>>>;

/// The channel to a holder on a thread of its own: `fg-keys` as a process
/// would be, only bytes crossing.
#[derive(Debug)]
pub struct ThreadChannel {
    requests: Mutex<mpsc::Sender<Vec<u8>>>,
    responses: Mutex<mpsc::Receiver<Vec<u8>>>,
    pub tap: Tap,
}

impl KeyChannel for ThreadChannel {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        self.tap.lock().unwrap().push(request.to_vec());
        self.requests
            .lock()
            .map_err(|_| ChannelError)?
            .send(request.to_vec())
            .map_err(|_| ChannelError)?;
        let response = self
            .responses
            .lock()
            .map_err(|_| ChannelError)?
            .recv()
            .map_err(|_| ChannelError)?;
        self.tap.lock().unwrap().push(response.clone());
        Ok(response)
    }
}

/// A holder thread with `key_pem`'s key as id [`KEY`], purpose
/// `tls13-server`, granted to the one channel returned.
pub fn holder(key_pem: &str, grant: Grant) -> Arc<ThreadChannel> {
    let random = TestRandom::leaked();
    let key = der(key_pem);
    let mut source = MemorySource::new(&[("tls/server.p8", &key)]);
    let holder = Holder::load(
        &mut source,
        &[KeySpec {
            id: KEY,
            file: "tls/server.p8",
            purpose: Purpose::Tls13Server,
        }],
        random,
    )
    .unwrap();
    channel_for(holder, grant)
}

/// Use the same byte channel for an imported key and a TPM-provisioned key.
pub fn channel_for(mut holder: Holder<'static>, grant: Grant) -> Arc<ThreadChannel> {
    let (request_tx, request_rx) = mpsc::channel::<Vec<u8>>();
    let (response_tx, response_rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        let client = holder.open(grant, 0);
        let start = std::time::Instant::now();
        while let Ok(request) = request_rx.recv() {
            let now = u64::try_from(start.elapsed().as_millis()).unwrap();
            if response_tx
                .send(holder.serve(client, now, &request))
                .is_err()
            {
                break;
            }
        }
    });
    Arc::new(ThreadChannel {
        requests: Mutex::new(request_tx),
        responses: Mutex::new(response_rx),
        tap: Arc::default(),
    })
}

/// The grant `fg-tls` gets: the server key for CertificateVerify, 100 a
/// second, a burst of 100.
pub fn tls_grant() -> Grant {
    Grant {
        keys: vec![(KEY, Purpose::Tls13Server)],
        per_second: 100,
        burst: 100,
    }
}

/// Provider A as rustls's provider, with the test generator.
pub fn provider() -> rustls::crypto::CryptoProvider {
    ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, TestRandom::leaked())
}

/// The test site: ferrgate.test and *.sites.test, the leaf and the CA,
/// HTTP/1.1 alone.
pub fn site(chain_pem: &str) -> Site {
    site_serving(chain_pem, Versions::HTTP1)
}

/// The test site, serving `versions`.
pub fn site_serving(chain_pem: &str, versions: Versions) -> Site {
    Site {
        names: vec!["ferrgate.test".into(), "*.sites.test".into()],
        chain: pem(chain_pem)
            .into_iter()
            .chain(pem(CA))
            .map(CertificateDer::from)
            .collect(),
        key: KEY,
        versions,
    }
}

/// A server configuration over the test site and a holder of `key_pem`.
pub fn server(
    chain_pem: &str,
    key_pem: &str,
) -> (
    Result<Arc<rustls::ServerConfig>, SetupError>,
    Arc<ThreadChannel>,
) {
    server_serving(chain_pem, key_pem, Versions::HTTP1)
}

/// The same, serving `versions`.
pub fn server_serving(
    chain_pem: &str,
    key_pem: &str,
    versions: Versions,
) -> (
    Result<Arc<rustls::ServerConfig>, SetupError>,
    Arc<ThreadChannel>,
) {
    let channel = holder(key_pem, tls_grant());
    let config = ferrgate_tls::server_config(
        provider(),
        Arc::new(rustls::time_provider::DefaultTimeProvider),
        &site_serving(chain_pem, versions),
        channel.clone(),
    );
    (config, channel)
}

/// A rustls client on provider A trusting the test CA, offering `http/1.1`.
pub fn client_config(provider: rustls::crypto::CryptoProvider) -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(der(CA))).unwrap();
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

/// What a handshake between a client and our server came to.
#[derive(Debug)]
pub struct Outcome {
    pub client: rustls::ClientConnection,
    pub server: TlsConnection,
    pub client_error: Option<rustls::Error>,
}

/// Run a client for `name` against `server` in memory until neither side
/// moves.
pub fn handshake(
    client_config: rustls::ClientConfig,
    name: &str,
    server_config: Arc<rustls::ServerConfig>,
) -> Outcome {
    let mut client = rustls::ClientConnection::new(
        Arc::new(client_config),
        rustls::pki_types::ServerName::try_from(name.to_owned()).unwrap(),
    )
    .unwrap();
    let mut server = TlsConnection::new(server_config).unwrap();
    let mut client_error = None;
    pump(&mut client, &mut server, &mut client_error);
    Outcome {
        client,
        server,
        client_error,
    }
}

/// Move bytes both ways until nothing moves.
pub fn pump(
    client: &mut rustls::ClientConnection,
    server: &mut TlsConnection,
    client_error: &mut Option<rustls::Error>,
) {
    for _ in 0..64 {
        let mut moved = false;
        let mut to_server = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut to_server).unwrap();
        }
        if !to_server.is_empty() {
            moved = true;
            server.receive(&to_server);
        }
        let to_client = server.take_outgoing();
        if !to_client.is_empty() && client_error.is_none() {
            moved = true;
            let mut reader: &[u8] = &to_client;
            while !reader.is_empty() {
                if client.read_tls(&mut reader).is_err() {
                    break;
                }
                if let Err(error) = client.process_new_packets() {
                    *client_error = Some(error);
                    break;
                }
            }
        }
        if !moved {
            return;
        }
    }
}

/// Whether the server failed.
pub fn failed(server: &TlsConnection) -> bool {
    matches!(server.phase(), Phase::Failed(_))
}
