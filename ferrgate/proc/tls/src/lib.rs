//! `fg-tls`, ferrgate's TLS process (docs/TLS.md, PROCESSES.md §4): TLS 1.3
//! by rustls on provider A, terminating connections from `fg-net` and
//! handing their plaintext to `fg-http`. It holds traffic keys only: every
//! CertificateVerify is signed by `fg-keys` over a channel, and no private
//! key ever enters this process (THREAT-MODEL §6).
//!
//! This crate is the process's logic, `no_std` and host-tested:
//!
//! * [`server_config`]: the profile of TLS.md §2 as rustls's `ServerConfig`:
//!   TLS 1.3 only, `X25519MLKEM768` only (D-4), ECDSA P-384 only (D-5),
//!   strict SNI, ALPN from the listener's protocols ([`alpn_offer`]: `h2`
//!   first, then `http/1.1`; one the client offers none of is
//!   `no_application_protocol`), no
//!   resumption unless [`sessions::resuming`] adds it, no 0-RTT, no certificate compression, no client
//!   authentication. The certificate chain is checked at setup: its leaf's
//!   key must be a P-384 key (an RSA leaf is refused by name) and must be the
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
pub mod sessions;
pub mod signer;

/// HTTP/1.1's ALPN name.
pub const ALPN_HTTP1: &[u8] = b"http/1.1";
/// HTTP/2's ALPN name (RFC 9113 §3.2). HTTP/3's, `h3`, is QUIC's and never
/// offered here.
pub const ALPN_H2: &[u8] = b"h2";

/// The HTTP versions a TLS listener serves, from the plan's `protocols`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Versions {
    /// `http/1.1`.
    pub http1: bool,
    /// `h2`.
    pub h2: bool,
}

impl Versions {
    /// HTTP/1.1 alone.
    pub const HTTP1: Versions = Versions {
        http1: true,
        h2: false,
    };
}

/// The ALPN names offered for `versions`, in the server's order of
/// preference (TLS.md §2.4): `h2` first, then `http/1.1`. rustls picks the
/// first of these the client offered; a client offering none gets no ALPN
/// and is HTTP/1.1 where enabled. Offering only others is refused with
/// `no_application_protocol`.
#[must_use]
pub fn alpn_offer(versions: Versions) -> Vec<Vec<u8>> {
    let mut offer = Vec::new();
    if versions.h2 {
        offer.push(ALPN_H2.to_vec());
    }
    if versions.http1 {
        offer.push(ALPN_HTTP1.to_vec());
    }
    offer
}

/// What a TLS listener serves: its names, its chain, its key's id.
#[derive(Debug, Clone)]
pub struct Site {
    /// The host names it answers for (exact, or `*.` one label), lowercase.
    pub names: Vec<String>,
    /// The certificate chain, leaf first, DER.
    pub chain: Vec<CertificateDer<'static>>,
    /// The key holder's id of the leaf's key.
    pub key: KeyId,
    /// The HTTP versions offered by ALPN.
    pub versions: Versions,
}

/// Why a listener's TLS could not be set up.
#[derive(Debug, Clone, PartialEq)]
pub enum SetupError {
    /// No host name, or no certificate.
    Empty,
    /// No HTTP version to offer: rustls would then negotiate no ALPN with
    /// anyone instead of refusing what it does not serve.
    NoVersion,
    /// The leaf certificate does not parse.
    BadCertificate,
    /// The leaf's key is RSA: ferrgate serves none (D-5).
    RsaCertificate,
    /// The leaf's key is not a P-384 key (D-5).
    NotP384Certificate,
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
    let alpn = alpn_offer(site.versions);
    if alpn.is_empty() {
        return Err(SetupError::NoVersion);
    }
    let parsed = ParsedCertificate::try_from(leaf).map_err(|_| SetupError::BadCertificate)?;
    let spki = parsed.subject_public_key_info();
    if ferrgate_keyproto::p384_point_of_spki(spki.as_ref()).is_none() {
        let named_rsa = [RSA_OID, RSA_PSS_OID].iter().any(|oid| {
            spki.as_ref()
                .windows(oid.len())
                .any(|window| window == *oid)
        });
        return Err(if named_rsa {
            SetupError::RsaCertificate
        } else {
            SetupError::NotP384Certificate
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
            require_alpn: !site.versions.http1,
            key: Arc::new(certified),
        }));
    config.alpn_protocols = alpn;
    // No resumption (TLS.md §2.4) until sessions::resuming adds a store.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    config.max_tls13_tickets = 0;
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
    /// A TLS client omitting ALPN can only speak HTTP/1.1.
    require_alpn: bool,
    /// The names served.
    names: Vec<String>,
    /// The chain and the remote key.
    key: Arc<CertifiedKey>,
}

impl ResolvesServerCert for StrictSni {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        if self.require_alpn && client_hello.alpn().is_none() {
            return None;
        }
        let name = client_hello.server_name()?;
        hello::matches(&self.names, name).then(|| Arc::clone(&self.key))
    }
}
