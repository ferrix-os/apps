//! `fg-tls`, ferrgate's TLS process (docs/TLS.md, PROCESSES.md §4): TLS 1.3
//! by rustls on provider A, terminating connections from `fg-net` and
//! handing their plaintext to `fg-http`. It holds traffic keys only: every
//! CertificateVerify is signed by `fg-keys` over a channel, and no private
//! key ever enters this process (THREAT-MODEL §6).
//!
//! This crate is the process's logic, `no_std` and host-tested:
//!
//! * [`server_config`]: the profile of TLS.md §2 as rustls's `ServerConfig`:
//!   TLS 1.3 only, `X25519MLKEM768` only (D-4), ECDSA P-256 only (D-5),
//!   strict SNI, `http/1.1` (the MVP has no HTTP/2), no tickets, no
//!   resumption, no 0-RTT, no certificate compression, no client
//!   authentication. The certificate chain is checked at setup: its leaf's
//!   key must be a P-256 key (an RSA leaf is refused by name) and must be the
//!   key holder's key for the configured id.
//! * [`signer`]: the key as rustls sees it, a [`signer::RemoteKey`] whose
//!   signatures come from `fg-keys`: only a transcript hash crosses.
//! * [`hello`]: the bounded look at a connection's first record.
//! * [`conn::TlsConnection`]: one connection, sans-IO over rustls's
//!   unbuffered API: ciphertext in from `fg-net` and out to it, plaintext in
//!   from `fg-http` and out to it.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_keyproto::{KeyChannel, KeyId, Refusal};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::CertificateDer;
use rustls::server::{ClientHello, NoServerSessionStorage, ParsedCertificate, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::time_provider::TimeProvider;
use rustls::{ServerConfig, version};

pub mod conn;
pub mod hello;
pub mod signer;

/// The application protocol the MVP speaks (no HTTP/2 yet, PHASES.md §2.1).
pub const ALPN_HTTP1: &[u8] = b"http/1.1";

/// What a TLS listener serves: its names, its chain, its key's id.
#[derive(Debug, Clone)]
pub struct Site {
    /// The host names it answers for (exact, or `*.` one label), lowercase.
    pub names: Vec<String>,
    /// The certificate chain, leaf first, DER.
    pub chain: Vec<CertificateDer<'static>>,
    /// The key holder's id of the leaf's key.
    pub key: KeyId,
}

/// Why a listener's TLS could not be set up.
#[derive(Debug, Clone, PartialEq)]
pub enum SetupError {
    /// No host name, or no certificate.
    Empty,
    /// The leaf certificate does not parse.
    BadCertificate,
    /// The leaf's key is RSA: ferrgate serves none (D-5).
    RsaCertificate,
    /// The leaf's key is not a P-256 key (D-5).
    NotP256Certificate,
    /// The leaf's key is not the key holder's key of that id.
    KeyMismatch,
    /// The key holder refused to name the key.
    Holder(Refusal),
    /// The key holder's channel failed, or answered something unreadable.
    Channel,
    /// rustls refused the configuration.
    Rustls(rustls::Error),
}

/// The DER of the `rsaEncryption` object identifier, to name an RSA leaf.
const RSA_OID: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01,
];

/// The DER of the `id-RSASSA-PSS` object identifier.
const RSA_PSS_OID: &[u8] = &[
    0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a,
];

/// rustls's server configuration for `site`, its key held by the holder at
/// the other end of `channel`.
///
/// # Errors
///
/// [`SetupError`]: the first check of the chain, the key or the profile that
/// failed.
pub fn server_config(
    provider: CryptoProvider,
    time: Arc<dyn TimeProvider>,
    site: &Site,
    channel: Arc<dyn KeyChannel>,
) -> Result<Arc<ServerConfig>, SetupError> {
    let leaf = site.chain.first().ok_or(SetupError::Empty)?;
    if site.names.is_empty() {
        return Err(SetupError::Empty);
    }
    let parsed = ParsedCertificate::try_from(leaf).map_err(|_| SetupError::BadCertificate)?;
    let spki = parsed.subject_public_key_info();
    if ferrgate_keyproto::p256_point_of_spki(spki.as_ref()).is_none() {
        let named_rsa = [RSA_OID, RSA_PSS_OID].iter().any(|oid| {
            spki.as_ref()
                .windows(oid.len())
                .any(|window| window == *oid)
        });
        return Err(if named_rsa {
            SetupError::RsaCertificate
        } else {
            SetupError::NotP256Certificate
        });
    }
    let key = signer::RemoteKey::connect(channel, site.key)?;
    let certified = CertifiedKey::new(site.chain.clone(), Arc::new(key));
    certified
        .keys_match()
        .map_err(|_| SetupError::KeyMismatch)?;
    let mut config = ServerConfig::builder_with_details(Arc::new(provider), time)
        .with_protocol_versions(&[&version::TLS13])
        .map_err(SetupError::Rustls)?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(StrictSni {
            names: site.names.clone(),
            key: Arc::new(certified),
        }));
    config.alpn_protocols = vec![ALPN_HTTP1.to_vec()];
    // No resumption of any kind (TLS.md §2.4): no tickets, no session cache.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_early_data_size = 0;
    config.send_half_rtt_data = false;
    // No certificate compression (RUSTSEC-2026-0348).
    config.cert_compressors = Vec::new();
    config.cert_decompressors = Vec::new();
    // The server's suite order: ChaCha20-Poly1305 first, the verified AEAD.
    config.ignore_client_order = true;
    config.enable_secret_extraction = false;
    Ok(Arc::new(config))
}

/// Strict SNI (TLS.md §2.4): a ClientHello with no server name, or a name
/// this listener does not serve, gets no certificate and the handshake ends
/// (rustls's alert for it is `access_denied`). No default certificate is
/// ever shown.
#[derive(Debug)]
struct StrictSni {
    /// The names served.
    names: Vec<String>,
    /// The chain and the remote key.
    key: Arc<CertifiedKey>,
}

impl ResolvesServerCert for StrictSni {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let name = client_hello.server_name()?;
        hello::matches(&self.names, name).then(|| Arc::clone(&self.key))
    }
}
