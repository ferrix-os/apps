//! Provider A (docs/TLS.md §3.2): libcrux's HACL*-derived X25519,
//! ChaCha20-Poly1305, SHA-2, HMAC and P-256 ECDSA and its hax/F*-verified
//! ML-KEM-768, with AES-GCM from RustCrypto, since libcrux's AES-GCM is not
//! verified. The customer's decision D-2 of 2026-12-11.
//!
//! QUIC header protection (RFC 9001 §5.4) comes from the same two: AES-128
//! as one block of RustCrypto's `aes` (the cipher under its AES-GCM, with the
//! same software backend on the native targets), and libcrux's HACL*
//! ChaCha20, which the published crate keeps private: ferrgate's local patch
//! (DEPENDENCIES.md §5.1) exposes one key stream block of it.
//!
//! ML-KEM runs libcrux's **portable** code on every architecture: the
//! workspace's `.cargo/config.toml` turns libcrux's SIMD build switches off,
//! so the unverified AArch64 Neon path is never built and nothing here needs
//! vector instructions a native target does not enable; and this crate calls
//! `mlkem768::portable` by name.
//!
//! [`self_test`] holds the provider to known answers from the standards; a
//! process that uses the provider runs it before it says READY (TLS.md §3.1).

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;

use aes_gcm::KeyInit as _;
use aes_gcm::aes::cipher::BlockCipherEncrypt as _;
use ferrgate_crypto::{
    Aead, AeadError, BadSignature, HP_MASK_LEN, HP_SAMPLE_LEN, Hash, HashState, HeaderProtect,
    HeaderProtectError, Hmac, KeyExchangeError, MLKEM768_CT_LEN, MLKEM768_DK_LEN, MLKEM768_EK_LEN,
    MlKem768, NONCE_LEN, Provider, TAG_LEN, VerifyP256, X25519,
};
use libcrux_ml_kem::mlkem768;
use libcrux_sha2::Digest as _;
use zeroize::Zeroize as _;

mod kat;

pub use kat::{SelfTestFailed, self_test};

/// Provider A.
pub static PROVIDER: Provider = Provider {
    name: "a",
    sha256: &Sha256,
    sha384: &Sha384,
    hmac_sha256: &HmacSha256,
    hmac_sha384: &HmacSha384,
    chacha20_poly1305: &ChaCha20Poly1305,
    aes128_gcm: &Aes128Gcm,
    aes256_gcm: &Aes256Gcm,
    aes128_hp: &Aes128HeaderProtect,
    chacha20_hp: &ChaCha20HeaderProtect,
    x25519: &LibcruxX25519,
    mlkem768: &LibcruxMlKem768,
    p256_sha256: &LibcruxP256,
};

/// SHA-256, libcrux's.
#[derive(Debug)]
struct Sha256;

/// SHA-384, libcrux's.
#[derive(Debug)]
struct Sha384;

/// Writes `digest` into the front of `out`, as much as fits.
fn put(out: &mut [u8], digest: &[u8]) {
    for (to, from) in out.iter_mut().zip(digest) {
        *to = *from;
    }
}

impl Hash for Sha256 {
    fn output_len(&self) -> usize {
        libcrux_sha2::SHA256_LENGTH
    }

    fn hash(&self, data: &[u8], out: &mut [u8]) {
        put(out, &libcrux_sha2::sha256(data));
    }

    fn start(&self) -> Box<dyn HashState> {
        Box::new(Sha256State(libcrux_sha2::Sha256::new()))
    }
}

impl Hash for Sha384 {
    fn output_len(&self) -> usize {
        libcrux_sha2::SHA384_LENGTH
    }

    fn hash(&self, data: &[u8], out: &mut [u8]) {
        put(out, &libcrux_sha2::sha384(data));
    }

    fn start(&self) -> Box<dyn HashState> {
        Box::new(Sha384State(libcrux_sha2::Sha384::new()))
    }
}

/// A SHA-256 under way.
struct Sha256State(libcrux_sha2::Sha256);

/// A SHA-384 under way.
struct Sha384State(libcrux_sha2::Sha384);

impl HashState for Sha256State {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finish(&self, out: &mut [u8]) {
        let mut digest = [0_u8; libcrux_sha2::SHA256_LENGTH];
        self.0.finish(&mut digest);
        put(out, &digest);
    }

    fn fork(&self) -> Box<dyn HashState> {
        Box::new(Sha256State(self.0.clone()))
    }
}

impl HashState for Sha384State {
    fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    fn finish(&self, out: &mut [u8]) {
        let mut digest = [0_u8; libcrux_sha2::SHA384_LENGTH];
        self.0.finish(&mut digest);
        put(out, &digest);
    }

    fn fork(&self) -> Box<dyn HashState> {
        Box::new(Sha384State(self.0.clone()))
    }
}

/// HMAC-SHA-256, libcrux's.
#[derive(Debug)]
struct HmacSha256;

/// HMAC-SHA-384, libcrux's.
#[derive(Debug)]
struct HmacSha384;

/// libcrux's HMAC takes its input whole: `parts` joined, then zeroed, since
/// TLS 1.3's key schedule passes secrets through it.
fn hmac(algorithm: libcrux_hmac::Algorithm, key: &[u8], parts: &[&[u8]], out: &mut [u8]) {
    let mut joined = Vec::with_capacity(parts.iter().map(|part| part.len()).sum());
    for part in parts {
        joined.extend_from_slice(part);
    }
    libcrux_hmac::hmac(algorithm, key, &joined, out);
    joined.zeroize();
}

impl Hmac for HmacSha256 {
    fn tag_len(&self) -> usize {
        32
    }

    fn mac(&self, key: &[u8], parts: &[&[u8]], out: &mut [u8]) {
        hmac(libcrux_hmac::Algorithm::Sha256, key, parts, out);
    }
}

impl Hmac for HmacSha384 {
    fn tag_len(&self) -> usize {
        48
    }

    fn mac(&self, key: &[u8], parts: &[&[u8]], out: &mut [u8]) {
        hmac(libcrux_hmac::Algorithm::Sha384, key, parts, out);
    }
}

/// ChaCha20-Poly1305, libcrux's.
#[derive(Debug)]
struct ChaCha20Poly1305;

impl Aead for ChaCha20Poly1305 {
    fn key_len(&self) -> usize {
        libcrux_chacha20poly1305::KEY_LEN
    }

    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut Vec<u8>,
    ) -> Result<(), AeadError> {
        let key: &[u8; 32] = key.try_into().map_err(|_| AeadError)?;
        // libcrux encrypts from one buffer into another: the plaintext is
        // copied out, then zeroed.
        let mut plaintext = in_out.clone();
        in_out.resize(plaintext.len() + TAG_LEN, 0);
        let mut tag = [0_u8; TAG_LEN];
        let sealed = libcrux_chacha20poly1305::encrypt_detached(
            key,
            &plaintext,
            in_out.get_mut(..plaintext.len()).ok_or(AeadError)?,
            &mut tag,
            aad,
            nonce,
        )
        .map(|_| ())
        .map_err(|_| AeadError);
        plaintext.zeroize();
        sealed?;
        let end = in_out.len();
        in_out
            .get_mut(end - TAG_LEN..)
            .ok_or(AeadError)?
            .copy_from_slice(&tag);
        Ok(())
    }

    fn open(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut [u8],
    ) -> Result<usize, AeadError> {
        let key: &[u8; 32] = key.try_into().map_err(|_| AeadError)?;
        let length = in_out.len().checked_sub(TAG_LEN).ok_or(AeadError)?;
        let (ciphertext, tag) = in_out.split_at(length);
        let tag: [u8; TAG_LEN] = tag.try_into().map_err(|_| AeadError)?;
        let ciphertext = ciphertext.to_vec();
        libcrux_chacha20poly1305::decrypt_detached(
            key,
            in_out.get_mut(..length).ok_or(AeadError)?,
            &ciphertext,
            &tag,
            aad,
            nonce,
        )
        .map_err(|_| AeadError)?;
        Ok(length)
    }
}

/// AES-128-GCM, RustCrypto's (libcrux's is not verified, TLS.md §3.2).
#[derive(Debug)]
struct Aes128Gcm;

/// AES-256-GCM, RustCrypto's.
#[derive(Debug)]
struct Aes256Gcm;

/// Seal with a RustCrypto AEAD, the tag appended.
fn seal_with<A: aes_gcm::AeadInOut>(
    cipher: &A,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    in_out: &mut Vec<u8>,
) -> Result<(), AeadError>
where
    aes_gcm::aead::Nonce<A>: From<[u8; NONCE_LEN]>,
{
    let tag = cipher
        .encrypt_inout_detached(&(*nonce).into(), aad, in_out.as_mut_slice().into())
        .map_err(|_| AeadError)?;
    in_out.extend_from_slice(tag.as_slice());
    Ok(())
}

/// Open with a RustCrypto AEAD.
fn open_with<A: aes_gcm::AeadInOut>(
    cipher: &A,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    in_out: &mut [u8],
) -> Result<usize, AeadError>
where
    aes_gcm::aead::Nonce<A>: From<[u8; NONCE_LEN]>,
    aes_gcm::aead::Tag<A>: From<[u8; TAG_LEN]>,
{
    let length = in_out.len().checked_sub(TAG_LEN).ok_or(AeadError)?;
    let (body, tag) = in_out.split_at_mut(length);
    let tag: [u8; TAG_LEN] = (&*tag).try_into().map_err(|_| AeadError)?;
    cipher
        .decrypt_inout_detached(&(*nonce).into(), aad, body.into(), &tag.into())
        .map_err(|_| AeadError)?;
    Ok(length)
}

impl Aead for Aes128Gcm {
    fn key_len(&self) -> usize {
        16
    }

    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut Vec<u8>,
    ) -> Result<(), AeadError> {
        let cipher = aes_gcm::Aes128Gcm::new_from_slice(key).map_err(|_| AeadError)?;
        seal_with(&cipher, nonce, aad, in_out)
    }

    fn open(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut [u8],
    ) -> Result<usize, AeadError> {
        let cipher = aes_gcm::Aes128Gcm::new_from_slice(key).map_err(|_| AeadError)?;
        open_with(&cipher, nonce, aad, in_out)
    }
}

impl Aead for Aes256Gcm {
    fn key_len(&self) -> usize {
        32
    }

    fn seal(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut Vec<u8>,
    ) -> Result<(), AeadError> {
        let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).map_err(|_| AeadError)?;
        seal_with(&cipher, nonce, aad, in_out)
    }

    fn open(
        &self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        aad: &[u8],
        in_out: &mut [u8],
    ) -> Result<usize, AeadError> {
        let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).map_err(|_| AeadError)?;
        open_with(&cipher, nonce, aad, in_out)
    }
}

/// QUIC header protection with AES-128 (RFC 9001 §5.4.3): one block of
/// RustCrypto's AES, whose backend is chosen as for AES-GCM.
#[derive(Debug)]
struct Aes128HeaderProtect;

impl HeaderProtect for Aes128HeaderProtect {
    fn key_len(&self) -> usize {
        16
    }

    fn mask(
        &self,
        key: &[u8],
        sample: &[u8; HP_SAMPLE_LEN],
    ) -> Result<[u8; HP_MASK_LEN], HeaderProtectError> {
        let cipher = aes_gcm::aes::Aes128::new_from_slice(key).map_err(|_| HeaderProtectError)?;
        let mut block = aes_gcm::aes::Block::from(*sample);
        cipher.encrypt_block(&mut block);
        let mut mask = [0_u8; HP_MASK_LEN];
        put(&mut mask, &block);
        Ok(mask)
    }
}

/// QUIC header protection with ChaCha20 (RFC 9001 §5.4.4): libcrux's HACL*
/// ChaCha20, through ferrgate's local patch.
#[derive(Debug)]
struct ChaCha20HeaderProtect;

impl HeaderProtect for ChaCha20HeaderProtect {
    fn key_len(&self) -> usize {
        libcrux_chacha20poly1305::KEY_LEN
    }

    fn mask(
        &self,
        key: &[u8],
        sample: &[u8; HP_SAMPLE_LEN],
    ) -> Result<[u8; HP_MASK_LEN], HeaderProtectError> {
        let key: &[u8; 32] = key.try_into().map_err(|_| HeaderProtectError)?;
        let (counter, nonce) = sample.split_first_chunk::<4>().ok_or(HeaderProtectError)?;
        let nonce: &[u8; NONCE_LEN] = nonce.try_into().map_err(|_| HeaderProtectError)?;
        let mut block =
            libcrux_chacha20poly1305::chacha20_block(key, nonce, u32::from_le_bytes(*counter));
        let mut mask = [0_u8; HP_MASK_LEN];
        put(&mut mask, &block);
        block.zeroize();
        Ok(mask)
    }
}

/// X25519, libcrux's.
#[derive(Debug)]
struct LibcruxX25519;

impl X25519 for LibcruxX25519 {
    fn public(&self, secret: &[u8; 32]) -> [u8; 32] {
        let mut public = [0_u8; 32];
        libcrux_curve25519::secret_to_public(&mut public, secret);
        public
    }

    fn agree(&self, secret: &[u8; 32], peer: &[u8; 32]) -> Result<[u8; 32], KeyExchangeError> {
        let mut shared = [0_u8; 32];
        // HACL*'s ECDH refuses an all-zero result (RFC 7748 §6.1).
        libcrux_curve25519::ecdh(&mut shared, peer, secret).map_err(|_| KeyExchangeError)?;
        Ok(shared)
    }
}

/// ML-KEM-768, libcrux's portable code.
#[derive(Debug)]
struct LibcruxMlKem768;

impl MlKem768 for LibcruxMlKem768 {
    fn generate(&self, seed: &[u8; 64]) -> (Box<[u8]>, Vec<u8>) {
        let pair = mlkem768::portable::generate_key_pair(*seed);
        let dk: Box<[u8]> = pair.private_key().as_slice().to_vec().into_boxed_slice();
        let ek = pair.public_key().as_slice().to_vec();
        (dk, ek)
    }

    fn encapsulate(
        &self,
        ek: &[u8],
        randomness: &[u8; 32],
    ) -> Result<(Vec<u8>, [u8; 32]), KeyExchangeError> {
        let ek: [u8; MLKEM768_EK_LEN] = ek.try_into().map_err(|_| KeyExchangeError)?;
        let ek = mlkem768::MlKem768PublicKey::from(ek);
        // FIPS 203 §7.2's encapsulation key check: the modulus check.
        if !mlkem768::portable::validate_public_key(&ek) {
            return Err(KeyExchangeError);
        }
        let (ciphertext, shared) = mlkem768::portable::encapsulate(&ek, *randomness);
        Ok((ciphertext.as_slice().to_vec(), shared))
    }

    fn decapsulate(&self, dk: &[u8], ciphertext: &[u8]) -> Result<[u8; 32], KeyExchangeError> {
        let dk: [u8; MLKEM768_DK_LEN] = dk.try_into().map_err(|_| KeyExchangeError)?;
        // libcrux zeroes its private key type when it is dropped.
        let dk = mlkem768::MlKem768PrivateKey::from(dk);
        let ciphertext: [u8; MLKEM768_CT_LEN] =
            ciphertext.try_into().map_err(|_| KeyExchangeError)?;
        let ciphertext = mlkem768::MlKem768Ciphertext::from(ciphertext);
        Ok(mlkem768::portable::decapsulate(&dk, &ciphertext))
    }
}

/// ECDSA P-256 verification, libcrux's.
#[derive(Debug)]
struct LibcruxP256;

impl VerifyP256 for LibcruxP256 {
    fn verify(&self, public: &[u8], message: &[u8], signature: &[u8]) -> Result<(), BadSignature> {
        // Only the uncompressed form a certificate carries.
        if public.len() != 65 {
            return Err(BadSignature);
        }
        let public = libcrux_ecdsa::p256::PublicKey::try_from(public).map_err(|_| BadSignature)?;
        let signature =
            libcrux_ecdsa::p256::Signature::from_der(signature).map_err(|_| BadSignature)?;
        libcrux_ecdsa::p256::verify(
            libcrux_sha2::Algorithm::Sha256,
            message,
            &signature,
            &public,
        )
        .map_err(|_| BadSignature)
    }
}
