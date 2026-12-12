//! rustls's `CryptoProvider` over ferrgate's crypto interface (docs/TLS.md
//! §3.1): our own glue, small and tested, as TLS.md §3.4 decided over the
//! outside `rustls-libcrux-provider`.
//!
//! What it gives rustls, and nothing more (TLS.md §2):
//!
//! * **Suites**: `TLS13_CHACHA20_POLY1305_SHA256` first (provider A's
//!   verified AEAD), then `TLS13_AES_128_GCM_SHA256`. TLS 1.3 only: rustls is
//!   built without `tls12`.
//! * **Key exchange**: `X25519MLKEM768` alone, the hybrid of
//!   draft-ietf-tls-ecdhe-mlkem built here from the provider's X25519 and
//!   ML-KEM-768 ([`kx`]). The customer's decision D-4 (2026-12-11): required,
//!   no classical fallback. A classical X25519 group exists
//!   ([`x25519_group`]) only so that tests and a future client can show a
//!   server refusing it; [`provider`] never lists it.
//! * **Signatures verified**: ECDSA P-256 with SHA-256 alone (D-5).
//! * **Randomness**: the [`Random`] passed in, the kernel's on Ferrix.
//! * **QUIC**: each suite carries its QUIC packet and header protection
//!   ([`quic`], RFC 9001 §5), so `Tls13CipherSuite::quic_suite` gives
//!   `fg-quic` its Initial keys and rustls's QUIC handshake its others; and
//!   [`quic::retry_integrity_tag`] signs a Retry.
//! * **Private keys**: none. [`provider`]'s key loader refuses every key:
//!   ferrgate's private keys stay in the key holder, which signs over a
//!   channel (TLS.md §5).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_crypto::{Provider, Random};
use rustls::crypto::cipher::{
    self, AeadKey, InboundOpaqueMessage, InboundPlainMessage, Iv, MessageDecrypter,
    MessageEncrypter, OutboundOpaqueMessage, OutboundPlainMessage, PrefixedPayload,
    Tls13AeadAlgorithm, UnsupportedOperationError,
};
use rustls::crypto::{
    self, CipherSuiteCommon, CryptoProvider, GetRandomFailed, KeyProvider, SecureRandom,
    SupportedKxGroup, WebPkiSupportedAlgorithms, hash, hmac,
};
use rustls::pki_types::{
    AlgorithmIdentifier, InvalidSignature, PrivateKeyDer, SignatureVerificationAlgorithm, alg_id,
};
use rustls::sign::SigningKey;
use rustls::{
    CipherSuite, ConnectionTrafficSecrets, ContentType, ProtocolVersion, SignatureScheme,
    SupportedCipherSuite, Tls13CipherSuite,
};
use zeroize::Zeroize as _;

pub mod kx;
pub mod quic;

/// The one signature scheme ferrgate's certificates sign handshakes with
/// (D-5): ECDSA P-256 with SHA-256.
pub const SIGNATURE_SCHEME: SignatureScheme = SignatureScheme::ECDSA_NISTP256_SHA256;

/// rustls's provider over `crypto`, with `random` for every random byte: the
/// profile of TLS.md §2.
///
/// Each call leaks the provider's small tables (rustls wants them
/// `'static`): a process makes its provider once.
#[must_use]
pub fn provider(crypto: &'static Provider, random: &'static dyn Random) -> CryptoProvider {
    let sha256: &'static HashGlue = Box::leak(Box::new(HashGlue {
        hash: crypto.sha256,
        algorithm: hash::HashAlgorithm::SHA256,
    }));
    let hmac_sha256: &'static HmacGlue = Box::leak(Box::new(HmacGlue(crypto.hmac_sha256)));
    let hkdf_sha256: &'static crypto::tls13::HkdfUsingHmac<'static> =
        Box::leak(Box::new(crypto::tls13::HkdfUsingHmac(hmac_sha256)));
    let chacha: &'static AeadGlue = Box::leak(Box::new(AeadGlue(crypto.chacha20_poly1305)));
    let aes128: &'static AeadGlue = Box::leak(Box::new(AeadGlue(crypto.aes128_gcm)));
    let quic_chacha: &'static quic::Algorithm =
        Box::leak(Box::new(quic::Algorithm::chacha20_poly1305(crypto)));
    let quic_aes128: &'static quic::Algorithm =
        Box::leak(Box::new(quic::Algorithm::aes128_gcm(crypto)));
    let suite = |suite, aead_alg: &'static AeadGlue, quic: &'static quic::Algorithm, limit| {
        let suite: &'static Tls13CipherSuite = Box::leak(Box::new(Tls13CipherSuite {
            common: CipherSuiteCommon {
                suite,
                hash_provider: sha256,
                confidentiality_limit: limit,
            },
            hkdf_provider: hkdf_sha256,
            aead_alg,
            quic: Some(quic),
        }));
        SupportedCipherSuite::Tls13(suite)
    };
    let verify: &'static P256Verify = Box::leak(Box::new(P256Verify(crypto)));
    let all: &'static [&'static dyn SignatureVerificationAlgorithm] = Box::leak(Box::new([
        verify as &'static dyn SignatureVerificationAlgorithm
    ]));
    let mapping: &'static [(
        SignatureScheme,
        &'static [&'static dyn SignatureVerificationAlgorithm],
    )] = Box::leak(Box::new([(SIGNATURE_SCHEME, all)]));
    let randomness: &'static RandomGlue = Box::leak(Box::new(RandomGlue(random)));
    CryptoProvider {
        cipher_suites: vec![
            // ChaCha20-Poly1305's limit is beyond any connection's life
            // (RFC 8446 §5.5 gives none); AES-GCM's is 2^24 full records
            // (rustls's own figure for it).
            suite(
                CipherSuite::TLS13_CHACHA20_POLY1305_SHA256,
                chacha,
                quic_chacha,
                u64::MAX,
            ),
            suite(
                CipherSuite::TLS13_AES_128_GCM_SHA256,
                aes128,
                quic_aes128,
                1 << 24,
            ),
        ],
        kx_groups: vec![kx::hybrid_group(crypto, random)],
        signature_verification_algorithms: WebPkiSupportedAlgorithms { all, mapping },
        secure_random: randomness,
        key_provider: randomness,
    }
}

/// The classical X25519 group, **never in a server's provider** (D-4): for
/// tests that show the server refusing a client offering only it.
#[must_use]
pub fn x25519_group(
    crypto: &'static Provider,
    random: &'static dyn Random,
) -> &'static dyn SupportedKxGroup {
    kx::x25519_group(crypto, random)
}

/// A hash.
#[derive(Debug)]
struct HashGlue {
    /// The provider's.
    hash: &'static dyn ferrgate_crypto::Hash,
    /// Its name to rustls.
    algorithm: hash::HashAlgorithm,
}

impl hash::Hash for HashGlue {
    fn start(&self) -> Box<dyn hash::Context> {
        Box::new(HashContext {
            state: self.hash.start(),
            length: self.hash.output_len(),
        })
    }

    fn hash(&self, data: &[u8]) -> hash::Output {
        let mut out = [0_u8; 64];
        let length = self.hash.output_len().min(out.len());
        let digest = out.get_mut(..length).unwrap_or_default();
        self.hash.hash(data, digest);
        hash::Output::new(digest)
    }

    fn output_len(&self) -> usize {
        self.hash.output_len()
    }

    fn algorithm(&self) -> hash::HashAlgorithm {
        self.algorithm
    }
}

/// A hash under way.
struct HashContext {
    /// The provider's state.
    state: Box<dyn ferrgate_crypto::HashState>,
    /// The digest's length.
    length: usize,
}

impl HashContext {
    /// The digest so far.
    fn output(&self) -> hash::Output {
        let mut out = [0_u8; 64];
        let digest = out.get_mut(..self.length.min(64)).unwrap_or_default();
        self.state.finish(digest);
        hash::Output::new(digest)
    }
}

impl hash::Context for HashContext {
    fn fork_finish(&self) -> hash::Output {
        self.output()
    }

    fn fork(&self) -> Box<dyn hash::Context> {
        Box::new(Self {
            state: self.state.fork(),
            length: self.length,
        })
    }

    fn finish(self: Box<Self>) -> hash::Output {
        self.output()
    }

    fn update(&mut self, data: &[u8]) {
        self.state.update(data);
    }
}

/// HMAC, under rustls's HKDF.
#[derive(Debug)]
struct HmacGlue(&'static dyn ferrgate_crypto::Hmac);

impl hmac::Hmac for HmacGlue {
    fn with_key(&self, key: &[u8]) -> Box<dyn hmac::Key> {
        Box::new(HmacKey {
            hmac: self.0,
            key: key.to_vec(),
        })
    }

    fn hash_output_len(&self) -> usize {
        self.0.tag_len()
    }
}

/// An HMAC key: a secret of the key schedule, zeroed when dropped.
struct HmacKey {
    /// The provider's HMAC.
    hmac: &'static dyn ferrgate_crypto::Hmac,
    /// The key.
    key: Vec<u8>,
}

impl Drop for HmacKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl hmac::Key for HmacKey {
    fn sign_concat(&self, first: &[u8], middle: &[&[u8]], last: &[u8]) -> hmac::Tag {
        let mut parts: Vec<&[u8]> = Vec::with_capacity(middle.len() + 2);
        parts.push(first);
        parts.extend_from_slice(middle);
        parts.push(last);
        let mut out = [0_u8; 64];
        let tag = out
            .get_mut(..self.hmac.tag_len().min(64))
            .unwrap_or_default();
        self.hmac.mac(&self.key, &parts, tag);
        let result = hmac::Tag::new(tag);
        out.zeroize();
        result
    }

    fn tag_len(&self) -> usize {
        self.hmac.tag_len()
    }
}

/// An AEAD for TLS 1.3's records.
#[derive(Debug)]
struct AeadGlue(&'static dyn ferrgate_crypto::Aead);

impl AeadGlue {
    /// One direction's record protection.
    fn cipher(&self, key: &AeadKey, iv: Iv) -> Box<RecordCipher> {
        Box::new(RecordCipher {
            aead: self.0,
            key: key.as_ref().to_vec(),
            iv,
        })
    }
}

impl Tls13AeadAlgorithm for AeadGlue {
    fn encrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageEncrypter> {
        self.cipher(&key, iv)
    }

    fn decrypter(&self, key: AeadKey, iv: Iv) -> Box<dyn MessageDecrypter> {
        self.cipher(&key, iv)
    }

    fn key_len(&self) -> usize {
        self.0.key_len()
    }

    fn extract_keys(
        &self,
        _key: AeadKey,
        _iv: Iv,
    ) -> Result<ConnectionTrafficSecrets, UnsupportedOperationError> {
        // Traffic secrets never leave the TLS process (no kTLS, no export).
        Err(UnsupportedOperationError)
    }
}

/// One direction's record protection: key and IV, zeroed when dropped.
struct RecordCipher {
    /// The provider's AEAD.
    aead: &'static dyn ferrgate_crypto::Aead,
    /// The traffic key.
    key: Vec<u8>,
    /// The IV.
    iv: Iv,
}

impl Drop for RecordCipher {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl MessageEncrypter for RecordCipher {
    fn encrypt(
        &mut self,
        message: OutboundPlainMessage<'_>,
        seq: u64,
    ) -> Result<OutboundOpaqueMessage, rustls::Error> {
        let total = self.encrypted_payload_len(message.payload.len());
        let mut buffer = Vec::with_capacity(total);
        message.payload.copy_to_vec(&mut buffer);
        buffer.extend_from_slice(&message.typ.to_array());
        let nonce = cipher::Nonce::new(&self.iv, seq).0;
        let aad = cipher::make_tls13_aad(total);
        let sealed = self.aead.seal(&self.key, &nonce, &aad, &mut buffer);
        if sealed.is_err() {
            buffer.zeroize();
            return Err(rustls::Error::EncryptError);
        }
        let mut payload = PrefixedPayload::with_capacity(total);
        payload.extend_from_slice(&buffer);
        Ok(OutboundOpaqueMessage::new(
            ContentType::ApplicationData,
            // TLS 1.3's records say 1.2 (RFC 8446 §5.1).
            ProtocolVersion::TLSv1_2,
            payload,
        ))
    }

    fn encrypted_payload_len(&self, payload_len: usize) -> usize {
        payload_len + 1 + ferrgate_crypto::TAG_LEN
    }
}

impl MessageDecrypter for RecordCipher {
    fn decrypt<'a>(
        &mut self,
        mut message: InboundOpaqueMessage<'a>,
        seq: u64,
    ) -> Result<InboundPlainMessage<'a>, rustls::Error> {
        let payload = &mut message.payload;
        let nonce = cipher::Nonce::new(&self.iv, seq).0;
        let aad = cipher::make_tls13_aad(payload.len());
        let length = self
            .aead
            .open(&self.key, &nonce, &aad, payload)
            .map_err(|_| rustls::Error::DecryptError)?;
        payload.truncate(length);
        message.into_tls13_unpadded_message()
    }
}

/// ECDSA P-256 with SHA-256, for certificates and CertificateVerify.
#[derive(Debug)]
struct P256Verify(&'static Provider);

impl SignatureVerificationAlgorithm for P256Verify {
    fn verify_signature(
        &self,
        public_key: &[u8],
        message: &[u8],
        signature: &[u8],
    ) -> Result<(), InvalidSignature> {
        self.0
            .p256_sha256
            .verify(public_key, message, signature)
            .map_err(|_| InvalidSignature)
    }

    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_P256
    }

    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        alg_id::ECDSA_SHA256
    }
}

/// The platform's random numbers, and a key loader that loads nothing.
#[derive(Debug)]
struct RandomGlue(&'static dyn Random);

impl SecureRandom for RandomGlue {
    fn fill(&self, buf: &mut [u8]) -> Result<(), GetRandomFailed> {
        self.0.fill(buf).map_err(|_| GetRandomFailed)
    }
}

impl KeyProvider for RandomGlue {
    fn load_private_key(
        &self,
        _key_der: PrivateKeyDer<'static>,
    ) -> Result<Arc<dyn SigningKey>, rustls::Error> {
        Err(rustls::Error::General(
            "ferrgate's private keys stay in its key holder".into(),
        ))
    }
}
