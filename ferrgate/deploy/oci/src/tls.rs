//! TLS 1.3 to a service, over ferrgate's own provider and one pinned root.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::{vec, vec::Vec};
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use ferrgate_crypto::Random;
use rsa::pkcs1::DecodeRsaPublicKey as _;
use rsa::traits::PublicKeyParts as _;
use rsa::{Pkcs1v15Sign, Pss, RsaPublicKey};
use rustls::client::UnbufferedClientConnection;
use rustls::crypto::WebPkiSupportedAlgorithms;
use rustls::pki_types::{
    AlgorithmIdentifier, InvalidSignature, ServerName, SignatureVerificationAlgorithm, UnixTime,
    alg_id,
};
use rustls::unbuffered::ConnectionState;
use rustls::{ClientConfig, RootCertStore, SignatureScheme};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::kx::P384;
use crate::{Error, Result, Stream, http, what};

/// 2026-12-01: a clock before this was never set.
const EARLIEST: u64 = 1_796_083_200;
/// A TLS record's room, twice over.
const ROOM: usize = 32_768;
/// The most turns of the state machine for one request.
const TURNS: usize = 1024;
/// How much of a request goes into one record.
const PIECE: usize = 16_384;

/// The wall clock certificates are judged by, set before each use.
#[derive(Debug)]
struct Clock(AtomicU64);

impl rustls::time_provider::TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        let seconds = self.0.load(Ordering::Relaxed);
        Some(UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
    }
}

/// RSA with SHA-256 over a public key: what the services' certificates and
/// handshakes are signed with. Ferrgate's provider has none, serving P-384.
#[derive(Debug)]
struct Rsa {
    pss: bool,
}

impl SignatureVerificationAlgorithm for Rsa {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::RSA_ENCRYPTION
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        if self.pss {
            alg_id::RSA_PSS_SHA256
        } else {
            alg_id::RSA_PKCS1_SHA256
        }
    }

    fn verify_signature(
        &self,
        key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> core::result::Result<(), InvalidSignature> {
        let key = RsaPublicKey::from_pkcs1_der(key).map_err(|_| InvalidSignature)?;
        if !(2048..=4096).contains(&key.n().bits()) {
            return Err(InvalidSignature);
        }
        let hash = Sha256::digest(message);
        if self.pss {
            key.verify(Pss::new::<Sha256>(), &hash, signature)
        } else {
            key.verify(Pkcs1v15Sign::new::<Sha256>(), &hash, signature)
        }
        .map_err(|_| InvalidSignature)
    }
}

/// ECDSA P-384 with SHA-384, the certificate authority's.
#[derive(Debug)]
struct Ecdsa;

impl SignatureVerificationAlgorithm for Ecdsa {
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P384
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA384
    }

    fn verify_signature(
        &self,
        key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> core::result::Result<(), InvalidSignature> {
        ferrgate_provider_a::PROVIDER
            .p384_sha384
            .verify(key, message, signature)
            .map_err(|_| InvalidSignature)
    }
}

const ECDSA: &Ecdsa = &Ecdsa;
const PSS: &Rsa = &Rsa { pss: true };
const PKCS1: &Rsa = &Rsa { pss: false };

/// What every connection shares. Make one and keep it: the provider's tables
/// are leaked, once a call.
#[derive(Debug)]
pub struct Client {
    config: Arc<ClientConfig>,
    clock: Arc<Clock>,
}

impl Client {
    /// A client trusting `root` alone, at `now`. With `classical` it offers an
    /// exchange over P-384 after the hybrid one, for services that need it.
    ///
    /// # Errors
    ///
    /// The clock is not set, or the root is not a certificate.
    pub fn new(
        random: &'static dyn Random,
        root: &[u8],
        now: u64,
        classical: bool,
    ) -> Result<Self> {
        let clock = Arc::new(Clock(AtomicU64::new(0)));
        let mut provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, random);
        provider.signature_verification_algorithms = WebPkiSupportedAlgorithms {
            all: &[PKCS1, PSS, ECDSA],
            mapping: &[
                (SignatureScheme::RSA_PSS_SHA256, &[PSS]),
                (SignatureScheme::RSA_PKCS1_SHA256, &[PKCS1]),
                (SignatureScheme::ECDSA_NISTP384_SHA384, &[ECDSA]),
            ],
        };
        if classical {
            provider.kx_groups.push(Box::leak(Box::new(P384(random))));
        }
        let mut roots = RootCertStore::empty();
        roots
            .add(root.to_vec().into())
            .map_err(what("the root is not a certificate"))?;
        let time = Arc::<Clock>::clone(&clock);
        let mut config = ClientConfig::builder_with_details(Arc::new(provider), time)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(what("no TLS 1.3"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = rustls::client::Resumption::disabled();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let client = Self {
            config: Arc::new(config),
            clock,
        };
        client.set_time(now)?;
        Ok(client)
    }

    /// Judge certificates by `now` from here on.
    ///
    /// # Errors
    ///
    /// `now` is before this program was written.
    pub fn set_time(&self, now: u64) -> Result<()> {
        if now < EARLIEST {
            return Err(Error::What("the clock is not set"));
        }
        self.clock.0.store(now, Ordering::Relaxed);
        Ok(())
    }

    /// The TLS side of a connection to `host`, which its first request opens.
    ///
    /// # Errors
    ///
    /// `host` is not a name.
    pub fn link(&self, host: &str) -> Result<Link> {
        let name = ServerName::try_from(String::from(host)).map_err(what("not a server name"))?;
        let connection = UnbufferedClientConnection::new(Arc::clone(&self.config), name)
            .map_err(what("TLS did not start"))?;
        Ok(Link {
            connection,
            input: Zeroizing::new(vec![0; ROOM]),
            filled: 0,
            open: false,
        })
    }
}

/// One TLS connection, for one request at a time over the same stream.
pub struct Link {
    connection: UnbufferedClientConnection,
    input: Zeroizing<Vec<u8>>,
    filled: usize,
    open: bool,
}

impl core::fmt::Debug for Link {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Link")
            .field("open", &self.open)
            .finish_non_exhaustive()
    }
}

impl Link {
    /// Whether the last reply left it usable for another request.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Send `request` and read its reply's body.
    ///
    /// # Errors
    ///
    /// The stream's, TLS's, or [`http::body`]'s.
    pub fn request(
        &mut self,
        stream: &mut impl Stream,
        request: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let reply = self.exchange(stream, request, http::LONGEST)?;
        if reply.status != 200 {
            self.open = false;
            return Err(Error::Status(reply.status));
        }
        Ok(reply.body)
    }

    /// Send `request` and read its reply, whatever its status, with a body of
    /// at most `most`.
    ///
    /// # Errors
    ///
    /// The stream's, TLS's, or a reply that does not parse or is longer.
    pub fn exchange(
        &mut self,
        stream: &mut impl Stream,
        mut request: &[u8],
        most: usize,
    ) -> Result<http::Reply> {
        self.open = false;
        let mut output = Zeroizing::new(vec![0_u8; ROOM]);
        let mut reply = Zeroizing::new(Vec::new());
        for _ in 0..TURNS + most / 1024 + request.len() / PIECE {
            let filled = self.input.get_mut(..self.filled).unwrap_or(&mut []);
            let status = self.connection.process_tls_records(filled);
            let mut discard = status.discard;
            let mut more = false;
            let mut answer = None;
            match status.state.map_err(what("TLS was refused"))? {
                ConnectionState::EncodeTlsData(mut data) => {
                    let count = data
                        .encode(&mut output)
                        .map_err(what("a TLS record's room"))?;
                    stream.send(output.get(..count).unwrap_or(&[]))?;
                }
                ConnectionState::TransmitTlsData(data) => data.done(),
                ConnectionState::WriteTraffic(mut traffic) if !request.is_empty() => {
                    let (piece, rest) = request.split_at(request.len().min(PIECE));
                    let count = traffic
                        .encrypt(piece, &mut output)
                        .map_err(what("a request too long"))?;
                    stream.send(output.get(..count).unwrap_or(&[]))?;
                    request = rest;
                }
                ConnectionState::BlockedHandshake | ConnectionState::WriteTraffic(_) => more = true,
                ConnectionState::ReadTraffic(mut traffic) => {
                    // Bytes nobody asked for are not this request's reply.
                    if !request.is_empty() {
                        return Err(Error::What("a reply before the request"));
                    }
                    while let Some(record) = traffic.next_record() {
                        let record = record.map_err(what("a TLS record"))?;
                        discard += record.discard;
                        if reply.len() + record.payload.len() > most + http::LONGEST {
                            return Err(Error::What("a reply too long"));
                        }
                        reply.extend_from_slice(record.payload);
                    }
                    answer = http::reply(&reply, most)?;
                }
                _ => return Err(Error::What("the service closed TLS")),
            }
            if discard > self.filled {
                return Err(Error::What("TLS took more than it was given"));
            }
            self.input.copy_within(discard..self.filled, 0);
            self.filled -= discard;
            if let Some(reply) = answer {
                self.open = reply.persists;
                return Ok(reply);
            }
            if more {
                let room = self.input.get_mut(self.filled..).unwrap_or(&mut []);
                if room.is_empty() {
                    return Err(Error::What("a TLS record too long"));
                }
                let count = stream.receive(room)?;
                if count == 0 {
                    return Err(Error::What("the service ended the connection"));
                }
                self.filled += count;
            }
        }
        Err(Error::What("TLS did not settle"))
    }
}
