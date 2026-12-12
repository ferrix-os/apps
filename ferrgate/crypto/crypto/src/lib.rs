//! ferrgate's crypto interface (docs/TLS.md §3.1): the one small set of traits
//! every provider implements and through which rustls's provider
//! (`ferrgate-tlsglue`) reaches each primitive.
//!
//! A provider is a [`Provider`]: a table of the primitives the TLS profile of
//! TLS.md §2 needs, each behind a trait object. The MVP has one provider, A
//! (`ferrgate-provider-a`, libcrux with RustCrypto's AES-GCM); provider B and
//! the cross mode come with step A1 of PHASES.md §2.2.
//!
//! What is not here, on purpose:
//!
//! * **Signing.** Private keys live in the key holder alone (TLS.md §5), which
//!   signs with its own code; a provider only verifies.
//! * **Randomness.** The platform's generator, never a provider's: [`Random`]
//!   is passed beside the provider, the kernel's `RANDOM_FILL` on Ferrix.
//! * **Algorithm choice.** The profile is fixed (TLS.md §2); a provider is
//!   chosen to replace a broken implementation, not to negotiate.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::fmt;

/// The kernel's random numbers (or, in tests, a test generator).
pub trait Random: Send + Sync + fmt::Debug {
    /// Fill `out` wholly with random bytes, or fail; never a partial fill
    /// and never a fallback.
    ///
    /// # Errors
    ///
    /// [`RandomFailed`] when the generator cannot answer.
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed>;
}

/// The generator could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RandomFailed;

/// A hash function: SHA-256 or SHA-384.
pub trait Hash: Send + Sync + fmt::Debug {
    /// The digest's length in bytes.
    fn output_len(&self) -> usize;

    /// A hash of `data` into `out`, whose length is [`Hash::output_len`].
    fn hash(&self, data: &[u8], out: &mut [u8]);

    /// An incremental hash, empty.
    fn start(&self) -> Box<dyn HashState>;
}

/// A hash under way.
pub trait HashState: Send + Sync {
    /// Add `data`.
    fn update(&mut self, data: &[u8]);

    /// The digest so far into `out`, the state left as it was.
    fn finish(&self, out: &mut [u8]);

    /// A copy of the state, to go on from separately.
    fn fork(&self) -> Box<dyn HashState>;
}

/// HMAC over one hash function.
pub trait Hmac: Send + Sync + fmt::Debug {
    /// The tag's length in bytes.
    fn tag_len(&self) -> usize;

    /// The tag of the concatenation of `parts` under `key`, into `out`, whose
    /// length is [`Hmac::tag_len`].
    fn mac(&self, key: &[u8], parts: &[&[u8]], out: &mut [u8]);
}

/// An AEAD with a 96-bit nonce and a 128-bit tag (RFC 5116), as TLS 1.3 uses
/// them.
pub trait Aead: Send + Sync + fmt::Debug {
    /// The key's length in bytes.
    fn key_len(&self) -> usize;

    /// Encrypt `in_out` in place and append the tag.
    ///
    /// # Errors
    ///
    /// [`AeadError`] when the key is not [`Aead::key_len`] long or the input
    /// is too long for the algorithm.
    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut Vec<u8>,
    ) -> Result<(), AeadError>;

    /// Check the tag at the end of `in_out` and decrypt the rest in place;
    /// the plaintext's length is returned, and `in_out` beyond it is
    /// unspecified.
    ///
    /// # Errors
    ///
    /// [`AeadError`] when the tag does not verify, or the input is shorter
    /// than a tag.
    fn open(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut [u8],
    ) -> Result<usize, AeadError>;
}

/// An AEAD's nonce length.
pub const NONCE_LEN: usize = 12;

/// An AEAD's tag length.
pub const TAG_LEN: usize = 16;

/// An AEAD operation failed: a bad tag, a bad key length, or an input of a
/// length the algorithm cannot take. Which one is not said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AeadError;

/// QUIC header protection (RFC 9001 §5.4): the mask one sample of a
/// packet's ciphertext gives under a header protection key. What the mask
/// is applied to, and where the sample is taken, is the QUIC transport's.
pub trait HeaderProtect: Send + Sync + fmt::Debug {
    /// The key's length in bytes: the length of the packet protection key of
    /// the suite it belongs to.
    fn key_len(&self) -> usize;

    /// The mask of `sample` under `key`: AES's is the first five bytes of
    /// the sample encrypted as one block (§5.4.3), ChaCha20's the first
    /// five of the key stream whose counter is the sample's first four bytes
    /// (little-endian) and whose nonce is its other twelve (§5.4.4).
    ///
    /// # Errors
    ///
    /// [`HeaderProtectError`] when the key is not [`HeaderProtect::key_len`]
    /// long.
    fn mask(
        &self,
        key: &[u8],
        sample: &[u8; HP_SAMPLE_LEN],
    ) -> Result<[u8; HP_MASK_LEN], HeaderProtectError>;
}

/// A header protection sample's length: 16 bytes for every suite of TLS.md
/// §2 (RFC 9001 §5.4.2).
pub const HP_SAMPLE_LEN: usize = 16;

/// A header protection mask's length: the first byte's bits and at most
/// four packet number bytes (RFC 9001 §5.4.1).
pub const HP_MASK_LEN: usize = 5;

/// A header protection key of the wrong length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderProtectError;

/// X25519 (RFC 7748).
pub trait X25519: Send + Sync + fmt::Debug {
    /// The public key of `secret`.
    fn public(&self, secret: &[u8; 32]) -> [u8; 32];

    /// The shared secret of `secret` and `peer`.
    ///
    /// # Errors
    ///
    /// [`KeyExchangeError`] when the result is all zeros (a low-order peer
    /// point, RFC 7748 §6.1).
    fn agree(&self, secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], KeyExchangeError>;
}

/// ML-KEM-768 (FIPS 203).
pub trait MlKem768: Send + Sync + fmt::Debug {
    /// A key pair from 64 bytes of randomness (`d || z`, FIPS 203
    /// `ML-KEM.KeyGen_internal`): the decapsulation key and the encapsulation
    /// key ([`MLKEM768_DK_LEN`], [`MLKEM768_EK_LEN`]).
    fn generate(&self, seed: &[u8; 64]) -> (Box<[u8]>, Vec<u8>);

    /// Encapsulate to `ek` with 32 bytes of randomness: the ciphertext and
    /// the shared secret.
    ///
    /// # Errors
    ///
    /// [`KeyExchangeError`] when `ek` is not [`MLKEM768_EK_LEN`] long or
    /// fails FIPS 203's encapsulation key check (§7.2).
    fn encapsulate(
        &self,
        ek: &[u8],
        randomness: &[u8; 32],
    ) -> Result<(Vec<u8>, [u8; 32]), KeyExchangeError>;

    /// Decapsulate `ciphertext` with `dk`: the shared secret (an implicit
    /// rejection value for a bad ciphertext, as FIPS 203 says).
    ///
    /// # Errors
    ///
    /// [`KeyExchangeError`] when a length is wrong.
    fn decapsulate(&self, dk: &[u8], ciphertext: &[u8]) -> Result<[u8; 32], KeyExchangeError>;
}

/// ML-KEM-768's encapsulation key length.
pub const MLKEM768_EK_LEN: usize = 1184;

/// ML-KEM-768's decapsulation key length.
pub const MLKEM768_DK_LEN: usize = 2400;

/// ML-KEM-768's ciphertext length.
pub const MLKEM768_CT_LEN: usize = 1088;

/// A key exchange's input was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyExchangeError;

/// Verification of ECDSA P-256 with SHA-256 signatures.
pub trait VerifyP256: Send + Sync + fmt::Debug {
    /// Whether `signature`, a DER `ECDSA-Sig-Value`, is `public`'s on
    /// `message`. `public` is the uncompressed point (65 bytes, `0x04 || X ||
    /// Y`) as a certificate's `subjectPublicKey` holds it.
    ///
    /// # Errors
    ///
    /// [`BadSignature`] for any failure: a malformed key or signature or one
    /// that does not verify.
    fn verify(&self, public: &[u8], message: &[u8], signature: &[u8]) -> Result<(), BadSignature>;
}

/// A signature did not verify, or its key or encoding was malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadSignature;

/// A provider: every primitive the profile of TLS.md §2 uses.
#[derive(Debug, Clone, Copy)]
pub struct Provider {
    /// Its name, for the log: `"a"` or `"b"`.
    pub name: &'static str,
    /// SHA-256.
    pub sha256: &'static dyn Hash,
    /// SHA-384.
    pub sha384: &'static dyn Hash,
    /// HMAC-SHA-256.
    pub hmac_sha256: &'static dyn Hmac,
    /// HMAC-SHA-384.
    pub hmac_sha384: &'static dyn Hmac,
    /// ChaCha20-Poly1305 (RFC 8439).
    pub chacha20_poly1305: &'static dyn Aead,
    /// AES-128-GCM.
    pub aes128_gcm: &'static dyn Aead,
    /// AES-256-GCM.
    pub aes256_gcm: &'static dyn Aead,
    /// QUIC header protection with AES-128 (the AES-128-GCM suite's).
    /// AES-256's is not here: no suite ferrgate offers is AES-256-GCM
    /// (TLS.md §2.1 makes it a policy option, and `fg-quic` does not offer
    /// it until a policy names it).
    pub aes128_hp: &'static dyn HeaderProtect,
    /// QUIC header protection with ChaCha20 (the ChaCha20-Poly1305 suite's).
    pub chacha20_hp: &'static dyn HeaderProtect,
    /// X25519.
    pub x25519: &'static dyn X25519,
    /// ML-KEM-768.
    pub mlkem768: &'static dyn MlKem768,
    /// ECDSA P-256 with SHA-256, verification only.
    pub p256_sha256: &'static dyn VerifyP256,
}
