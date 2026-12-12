//! What signs: the narrow capability the holder needs of a key, `sign this
//! message, ECDSA P-384 with SHA-384` and `your public key`, and nothing that
//! hands out key bytes.
//!
//! It fits both shapes the platform's sealed-key design may take (the
//! customer moved ND-10 to TPM sealing for the MVP, 2026-12-11; Ferrix's
//! `docs/microkernel/TPM-SEALED-KEYS.md`, being designed):
//!
//! * the key **unsealed** by the TPM at start into the holder's memory and
//!   signed in software: a [`crate::source::KeySource`] that unseals gives
//!   the PKCS#8 bytes, and [`SoftwareP384`] signs;
//! * the key **kept inside the TPM**, the TPM signing each handshake: a
//!   `KeyBackend` over the TPM's channel that hashes the message with
//!   SHA-384 and asks `TPM2_Sign` for the digest's signature, with no key
//!   bytes anywhere in ferrgate.
//!
//! Either way the holder builds the CertificateVerify content and asks the
//! backend to sign it; the TLS process sees only its transcript hash go out
//! and a signature come back. The message, not a digest, crosses this
//! interface so that the software backend signs through RustCrypto's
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

/// An ECDSA P-384 key the holder can use but need not hold.
pub trait KeyBackend: Send {
    /// The key's `SubjectPublicKeyInfo`, DER: a P-384 key's.
    fn spki(&self) -> &[u8];

    /// An ECDSA P-384 with SHA-384 signature over `message`, DER
    /// `ECDSA-Sig-Value`.
    ///
    /// # Errors
    ///
    /// [`BackendError`] when no signature is made.
    fn sign(&mut self, message: &[u8], random: &dyn Random) -> Result<Vec<u8>, BackendError>;
}

/// A P-384 signing key held only by fg-keys.
pub struct SoftwareP384 {
    private: p384::ecdsa::SigningKey,
    spki: Vec<u8>,
}

impl core::fmt::Debug for SoftwareP384 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SoftwareP384").finish_non_exhaustive()
    }
}

impl SoftwareP384 {
    /// Load PKCS#8 and check any embedded public point against the scalar.
    ///
    /// # Errors
    /// Returns a key error for any other algorithm, curve or inconsistent key.
    pub fn from_pkcs8(der: &[u8]) -> Result<Self, KeyError> {
        let parsed = pkcs8::parse_p384(der)?;
        let key = Self::from_scalar(&parsed.scalar)?;
        if let Some(point) = parsed.public
            && ferrgate_keyproto::p384_point_of_spki(&key.spki) != Some(point.as_slice())
        {
            return Err(KeyError::PublicKeyMismatch);
        }
        Ok(key)
    }

    /// Build from a raw TPM payload.
    ///
    /// # Errors
    /// Refuses zero or a scalar outside the group order.
    pub fn from_scalar(scalar: &[u8; 48]) -> Result<Self, KeyError> {
        let private =
            p384::ecdsa::SigningKey::from_slice(scalar).map_err(|_| KeyError::BadScalar)?;
        let public = private.verifying_key().to_sec1_point(false);
        let point = public
            .as_bytes()
            .try_into()
            .map_err(|_| KeyError::BadScalar)?;
        Ok(Self {
            private,
            spki: ferrgate_keyproto::p384_spki(point),
        })
    }
}

impl KeyBackend for SoftwareP384 {
    fn spki(&self) -> &[u8] {
        &self.spki
    }

    fn sign(&mut self, message: &[u8], random: &dyn Random) -> Result<Vec<u8>, BackendError> {
        use p384::ecdsa::signature::RandomizedSigner as _;
        // RustCrypto combines fresh entropy with RFC 6979. Fail closed if
        // the platform cannot supply the entropy.
        let mut rng = crate::rng::Adapter {
            source: random,
            failed: false,
        };
        let result = self.private.try_sign_with_rng(&mut rng, message);
        let signature: p384::ecdsa::Signature = result.map_err(|_| {
            if rng.failed {
                BackendError::Random
            } else {
                BackendError::Failed
            }
        })?;
        Ok(signature.to_der().as_bytes().to_vec())
    }
}
