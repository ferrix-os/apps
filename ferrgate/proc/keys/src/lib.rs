//! `fg-keys`, ferrgate's key holder (docs/TLS.md §5): the one process that
//! holds private keys. It reads them from its key store, never hands them
//! to anyone, and signs for its clients one purpose per key.
//!
//! This crate is the holder's logic, `no_std` and host-tested; the native
//! process around it (its channel loop on Ferrix) comes with the process
//! skeleton. Its parts:
//!
//! * [`backend`]: what signs, the narrow [`backend::KeyBackend`]
//!   capability (sign a message, name the public key; never key bytes out):
//!   [`backend::SoftwareP256`] for a key in the holder's memory, and on
//!   Ferrix, once the platform's sealed-key design is settled (the customer
//!   moved ND-10 to TPM sealing, 2026-12-11), a TPM backend if the key stays
//!   in the TPM.
//! * [`source`]: where a software key's bytes come from, the narrow
//!   [`source::KeySource`] interface: on Ferrix, the TPM's unsealing at
//!   start (or a store, as the platform decides); in host tests,
//!   [`source::MemorySource`].
//! * [`pkcs8`]: the one key format the MVP takes, an ECDSA P-256 key in
//!   PKCS#8 DER, read by our own small parser. Anything else is refused at
//!   load, an RSA key by name (the customer's decision D-5).
//! * [`Holder`]: the keys, the clients' grants and rate limits, and
//!   [`Holder::serve`], which answers one request of
//!   [`ferrgate_keyproto`]'s protocol.
//!
//! The MVP's purposes are one: `tls13-server`, the TLS 1.3 server
//! CertificateVerify, whose content the holder builds itself from the
//! transcript hash. Key generation, imports, CSRs and the ACME purposes come
//! with step A5 (PHASES.md §2.2).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use ferrgate_keyproto::{KeyId, Refusal, Request};
use zeroize::Zeroizing;

pub mod backend;
pub mod csr;
pub mod pkcs8;
pub mod provision;
mod rng;
pub mod source;

use backend::{KeyBackend, SoftwareP256};
use source::KeySource;

/// What a key may be used for, fixed when it is loaded (TLS.md §5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The TLS 1.3 server CertificateVerify, nothing else.
    Tls13Server,
}

/// A key the holder is to load: its id, its file in the store, its purpose.
#[derive(Debug, Clone, Copy)]
pub struct KeySpec<'a> {
    /// The id clients name it by.
    pub id: KeyId,
    /// Its file in the key store.
    pub file: &'a str,
    /// Its one purpose.
    pub purpose: Purpose,
}

/// A key the holder is given: its id, its purpose, what signs with it.
pub struct HeldKey {
    /// The id clients name it by.
    pub id: KeyId,
    /// Its one purpose.
    pub purpose: Purpose,
    /// What signs.
    pub backend: Box<dyn KeyBackend>,
}

impl core::fmt::Debug for HeldKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("HeldKey")
            .field("id", &self.id)
            .field("purpose", &self.purpose)
            .finish_non_exhaustive()
    }
}

/// Why the holder would not load its keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// The store could not give the file.
    Source(source::SourceError),
    /// The file is not a key the holder takes.
    Key(pkcs8::KeyError),
    /// Two keys of one id.
    DuplicateId(KeyId),
}

/// A client's grant, as the supervisor opens its channel (TLS.md §5.3):
/// which keys it may use for which purpose, and how fast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The keys and the purpose each may be used for on this channel.
    pub keys: Vec<(KeyId, Purpose)>,
    /// Signatures a second, sustained.
    pub per_second: u32,
    /// Signatures allowed at once above the sustained rate.
    pub burst: u32,
}

/// A client channel's handle in the holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientId(usize);

/// What a client has asked, for the periodic count to the log (TLS.md
/// §5.3): signatures made and each refusal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Signatures made.
    pub signed: u64,
    /// Public keys answered.
    pub public: u64,
    /// Requests refused, by [`Refusal`] code (index = code).
    pub refused: [u64; 9],
}

/// A client channel.
#[derive(Debug)]
struct Client {
    /// What it may do.
    grant: Grant,
    /// Its token bucket, in thousandths of a signature.
    tokens: u64,
    /// When the bucket was last filled, in milliseconds.
    filled_at: u64,
    /// What it has asked.
    counts: Counts,
}

/// The key holder: its keys and its clients.
pub struct Holder<'r> {
    /// The keys, loaded once.
    keys: Vec<HeldKey>,
    /// The client channels.
    clients: Vec<Client>,
    /// The generator ECDSA's nonces come from.
    random: &'r dyn Random,
    /// Whether it serves: false while no certificate carries its key.
    ready: bool,
}

impl core::fmt::Debug for Holder<'_> {
    /// The key ids and purposes only: never a key's bytes (the lesson of
    /// rustls's RUSTSEC-2026-0346, TLS.md §5.4).
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Holder")
            .field(
                "keys",
                &self
                    .keys
                    .iter()
                    .map(|key| (key.id, key.purpose))
                    .collect::<Vec<_>>(),
            )
            .field("clients", &self.clients.len())
            .finish_non_exhaustive()
    }
}

impl<'r> Holder<'r> {
    /// A holder of `keys`, signing with nonces from `random`.
    ///
    /// # Errors
    ///
    /// [`LoadError::DuplicateId`] for two keys of one id, or
    /// [`LoadError::Key`] for a backend whose public key is not a P-256
    /// key's.
    pub fn new(keys: Vec<HeldKey>, random: &'r dyn Random) -> Result<Self, LoadError> {
        for (index, key) in keys.iter().enumerate() {
            if keys.iter().take(index).any(|earlier| earlier.id == key.id) {
                return Err(LoadError::DuplicateId(key.id));
            }
            if ferrgate_keyproto::p256_point_of_spki(key.backend.spki()).is_none() {
                return Err(LoadError::Key(pkcs8::KeyError::OtherAlgorithm));
            }
        }
        Ok(Self {
            keys,
            clients: Vec::new(),
            random,
            ready: true,
        })
    }

    /// A holder that serves nothing: every request is refused
    /// [`Refusal::NotReady`], until a start finds a certificate carrying its
    /// key ([`provision::Provisioned::ready`]).
    #[must_use]
    pub fn not_ready(random: &'r dyn Random) -> Self {
        Self {
            keys: Vec::new(),
            clients: Vec::new(),
            random,
            ready: false,
        }
    }

    /// A holder of `specs`' software keys, read from `source` (each file's
    /// bytes zeroed once parsed).
    ///
    /// # Errors
    ///
    /// [`LoadError`]: the first key that could not be read or was refused.
    pub fn load(
        source: &mut dyn KeySource,
        specs: &[KeySpec<'_>],
        random: &'r dyn Random,
    ) -> Result<Self, LoadError> {
        let mut keys = Vec::with_capacity(specs.len());
        for spec in specs {
            let bytes: Zeroizing<Vec<u8>> = source.read(spec.file).map_err(LoadError::Source)?;
            let backend = SoftwareP256::from_pkcs8(&bytes).map_err(LoadError::Key)?;
            keys.push(HeldKey {
                id: spec.id,
                purpose: spec.purpose,
                backend: Box::new(backend),
            });
        }
        Self::new(keys, random)
    }

    /// Open a client channel with `grant`, its bucket full.
    pub fn open(&mut self, grant: Grant, now_ms: u64) -> ClientId {
        let tokens = u64::from(grant.burst.max(1)) * 1000;
        self.clients.push(Client {
            grant,
            tokens,
            filled_at: now_ms,
            counts: Counts::default(),
        });
        ClientId(self.clients.len() - 1)
    }

    /// What `client` has asked so far.
    #[must_use]
    pub fn counts(&self, client: ClientId) -> Option<Counts> {
        self.clients.get(client.0).map(|found| found.counts)
    }

    /// Answer one request from `client`, at `now_ms` on the monotonic clock.
    /// The answer is always a response of the protocol; a refusal is counted.
    pub fn serve(&mut self, client: ClientId, now_ms: u64, request: &[u8]) -> Vec<u8> {
        let answer = self.answer(client, now_ms, request);
        if let Some(found) = self.clients.get_mut(client.0) {
            found.counts.record(&answer);
        }
        match &answer {
            Ok(Answer::Signed(body) | Answer::Public(body)) => {
                ferrgate_keyproto::encode_response(Ok(body.as_slice()))
            }
            Err(refusal) => ferrgate_keyproto::encode_response(Err(*refusal)),
        }
    }

    /// The request's answer, or why not.
    fn answer(&mut self, client: ClientId, now_ms: u64, bytes: &[u8]) -> Result<Answer, Refusal> {
        if !self.ready {
            return Err(Refusal::NotReady);
        }
        let request = ferrgate_keyproto::parse_request(bytes)?;
        let channel = self.clients.get_mut(client.0).ok_or(Refusal::NotGranted)?;
        match request {
            // The grant is checked first, so that a channel learns nothing of
            // keys it was not given.
            Request::Public { key } => {
                if !channel.grant.keys.iter().any(|(id, _)| *id == key) {
                    return Err(Refusal::NotGranted);
                }
                let found = self
                    .keys
                    .iter()
                    .find(|candidate| candidate.id == key)
                    .ok_or(Refusal::UnknownKey)?;
                Ok(Answer::Public(found.backend.spki().to_vec()))
            }
            Request::SignTls13Server {
                key,
                transcript_hash,
            } => {
                // This channel's grant of the key for this purpose, then the
                // key's own purpose, fixed when it was made.
                if !channel.grant.keys.contains(&(key, Purpose::Tls13Server)) {
                    return Err(Refusal::NotGranted);
                }
                let found = self
                    .keys
                    .iter_mut()
                    .find(|candidate| candidate.id == key)
                    .ok_or(Refusal::UnknownKey)?;
                if found.purpose != Purpose::Tls13Server {
                    return Err(Refusal::NotGranted);
                }
                take_token(channel, now_ms)?;
                let content = ferrgate_keyproto::server_verify_content(transcript_hash);
                let signature = found
                    .backend
                    .sign(&content, self.random)
                    .map_err(|_| Refusal::SigningFailed)?;
                Ok(Answer::Signed(signature))
            }
        }
    }
}

impl Counts {
    /// Count one answer.
    fn record(&mut self, answer: &Result<Answer, Refusal>) {
        match answer {
            Ok(Answer::Signed(_)) => self.signed += 1,
            Ok(Answer::Public(_)) => self.public += 1,
            Err(refusal) => {
                if let Some(count) = self.refused.get_mut(usize::from(*refusal as u8)) {
                    *count += 1;
                }
            }
        }
    }
}

/// A request's answer.
enum Answer {
    /// A DER signature.
    Signed(Vec<u8>),
    /// A `SubjectPublicKeyInfo`.
    Public(Vec<u8>),
}

/// Take one signature's token from `client`'s bucket, filling it first for
/// the time since it was last filled.
fn take_token(client: &mut Client, now_ms: u64) -> Result<(), Refusal> {
    let capacity = u64::from(client.grant.burst.max(1)) * 1000;
    let elapsed = now_ms.saturating_sub(client.filled_at);
    let earned = elapsed.saturating_mul(u64::from(client.grant.per_second));
    client.tokens = client.tokens.saturating_add(earned).min(capacity);
    client.filled_at = client.filled_at.max(now_ms);
    if client.tokens < 1000 {
        return Err(Refusal::RateLimited);
    }
    client.tokens -= 1000;
    Ok(())
}
