//! What signs: the narrow capability the holder needs of a key, `sign this
//! message, ECDSA P-256 with SHA-256` and `your public key`, and nothing that
//! hands out key bytes.
//!
//! It fits both shapes the platform's sealed-key design may take (the
//! customer moved ND-10 to TPM sealing for the MVP, 2026-12-11; Ferrix's
//! `docs/microkernel/TPM-SEALED-KEYS.md`, being designed):
//!
//! * the key **unsealed** by the TPM at start into the holder's memory and
//!   signed in software: a [`crate::source::KeySource`] that unseals gives
//!   the PKCS#8 bytes, and [`SoftwareP256`] signs;
//! * the key **kept inside the TPM**, the TPM signing each handshake: a
//!   `KeyBackend` over the TPM's channel that hashes the message with
//!   SHA-256 and asks `TPM2_Sign` for the digest's signature, with no key
//!   bytes anywhere in ferrgate.
//!
//! Either way the holder builds the CertificateVerify content and asks the
//! backend to sign it; the TLS process sees only its transcript hash go out
//! and a signature come back. The message, not a digest, crosses this
//! interface so that the software backend signs through libcrux's verified
//! ECDSA entry point, which hashes for itself.

use alloc::vec::Vec;

use ferrgate_crypto::Random;

use crate::pkcs8::{self, KeyError};

/// A backend could not sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendError {
    /// The generator failed (a software backend's nonce).
    Random,
    /// The key's device refused or did not answer (a TPM backend).
    Device,
    /// The signature could not be made.
    Failed,
}

/// An ECDSA P-256 key the holder can use but need not hold.
pub trait KeyBackend: Send {
    /// The key's `SubjectPublicKeyInfo`, DER: a P-256 key's.
    fn spki(&self) -> &[u8];

    /// An ECDSA P-256 with SHA-256 signature over `message`, DER
    /// `ECDSA-Sig-Value`.
    ///
    /// # Errors
    ///
    /// [`BackendError`] when no signature is made.
    fn sign(&mut self, message: &[u8], random: &dyn Random) -> Result<Vec<u8>, BackendError>;
}

/// A P-256 key in the holder's memory, signing in software with libcrux.
pub struct SoftwareP256 {
    /// The scalar, validated. libcrux's key type does not zero itself when
    /// dropped; the holder keeps one copy for its life, the process's.
    private: libcrux_ecdsa::p256::PrivateKey,
    /// Its `SubjectPublicKeyInfo`.
    spki: Vec<u8>,
}

impl core::fmt::Debug for SoftwareP256 {
    /// The public key's length only: never the scalar.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SoftwareP256").finish_non_exhaustive()
    }
}

impl SoftwareP256 {
    /// The key in `der`, PKCS#8 (see [`pkcs8`]).
    ///
    /// # Errors
    ///
    /// [`KeyError`]: not a P-256 PKCS#8 key (an RSA key by name), a scalar
    /// out of range, or a stated public key that is not the scalar's.
    pub fn from_pkcs8(der: &[u8]) -> Result<Self, KeyError> {
        let parsed = pkcs8::parse_p256(der)?;
        let private = libcrux_ecdsa::p256::PrivateKey::try_from(&*parsed.scalar)
            .map_err(|_| KeyError::BadScalar)?;
        let public = private.public_key().map_err(|_| KeyError::BadScalar)?;
        if let Some(stated) = parsed.public
            && stated.get(1..) != Some(public.0.as_slice())
        {
            return Err(KeyError::PublicKeyMismatch);
        }
        Ok(Self {
            private,
            spki: ferrgate_keyproto::p256_spki(&public.0),
        })
    }
}

impl SoftwareP256 {
    /// The key whose scalar is `scalar` (32 bytes, big-endian): what the
    /// platform's TPM seals and unseals (Ferrix's TPM-sealed keys: a sealed
    /// payload holds at most 128 bytes).
    ///
    /// # Errors
    ///
    /// [`KeyError::BadScalar`] for zero or a value not below the group order.
    pub fn from_scalar(scalar: &[u8; 32]) -> Result<Self, KeyError> {
        let private =
            libcrux_ecdsa::p256::PrivateKey::try_from(scalar).map_err(|_| KeyError::BadScalar)?;
        let public = private.public_key().map_err(|_| KeyError::BadScalar)?;
        Ok(Self {
            private,
            spki: ferrgate_keyproto::p256_spki(&public.0),
        })
    }
}

impl KeyBackend for SoftwareP256 {
    fn spki(&self) -> &[u8] {
        &self.spki
    }

    fn sign(&mut self, message: &[u8], random: &dyn Random) -> Result<Vec<u8>, BackendError> {
        let mut rng = crate::rng::Adapter(random);
        let signature = libcrux_ecdsa::p256::rand::sign(
            libcrux_sha2::Algorithm::Sha256,
            message,
            &self.private,
            &mut rng,
        )
        .map_err(|error| match error {
            libcrux_ecdsa::Error::RandError => BackendError::Random,
            _ => BackendError::Failed,
        })?;
        Ok(signature.to_der().as_bytes().to_vec())
    }
}
