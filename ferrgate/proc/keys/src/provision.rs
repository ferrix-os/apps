//! The key's life with the platform's TPM (the customer moved ND-10 to TPM
//! sealing for the MVP, 2026-12-11; Ferrix's `TPM-SEALED-KEYS.md`, d11k's,
//! under review): the holder's start.
//!
//! 1. Ask the slot's state. **Empty**: generate the key, its scalar the
//!    SHA-384 of the TPM's random bytes and the kernel's (`RANDOM_FILL`),
//!    so neither source alone decides it, and seal the 48-byte scalar.
//!    **Sealed**: unseal it (a raw 48-byte scalar, or a PKCS#8 key without
//!    its optional public key). **Sealed, not released** (the measurements
//!    the seal names differ): refuse to start.
//! 2. Make a PKCS#10 request for the configured names, signed by the key
//!    ([`crate::csr`]), for the operator, who takes it to a CA: the start
//!    prints it on the debug log.
//! 3. Read the certificate chain from a public data file in the image. Its
//!    leaf's key must be the holder's: until it is, the holder serves nothing
//!    ([`Provisioned::ready`] is false and the process answers every request
//!    `NotReady`), and the request is printed again at each start.
//!
//! The TPM is used once per start. Signing stays in the holder, in software,
//! behind the transcript-hash request.

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use zeroize::Zeroizing;

use crate::backend::{KeyBackend, SoftwareP384};
use crate::csr::{self, CsrError};
use crate::pkcs8::KeyError;

/// A sealed slot's state, as the platform's client reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    /// Nothing sealed.
    Empty,
    /// Sealed, and the platform's measurements allow unsealing.
    Sealed,
    /// Sealed, and the measurements do not match the seal's policy.
    SealedNotReleased,
}

/// The TPM failed or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TpmError;

/// The holder's `tpm` link to the platform's TPM service: what it asks.
pub trait Tpm {
    /// The slot's state.
    ///
    /// # Errors
    ///
    /// [`TpmError`] when the service does not answer.
    fn state(&mut self, slot: u32) -> Result<SlotState, TpmError>;

    /// The sealed payload, at most [`MAX_SEALED`] bytes, zeroed when dropped.
    ///
    /// # Errors
    ///
    /// [`TpmError`] when the slot is not released or the service fails.
    fn unseal(&mut self, slot: u32) -> Result<Zeroizing<Vec<u8>>, TpmError>;

    /// Seal `payload`, at most [`MAX_SEALED`] bytes, in the empty `slot`.
    ///
    /// # Errors
    ///
    /// [`TpmError`] when the service refuses or fails.
    fn seal(&mut self, slot: u32, payload: &[u8]) -> Result<(), TpmError>;

    /// Fill `out` (at most 64 bytes) from the TPM's generator.
    ///
    /// # Errors
    ///
    /// [`TpmError`] when the service fails.
    fn random(&mut self, out: &mut [u8]) -> Result<(), TpmError>;
}

/// The most a sealed payload holds (the TPM's `MAX_SYM_DATA`).
pub const MAX_SEALED: usize = 128;

/// Why the holder could not start with a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionError {
    /// The TPM failed, or refused to seal or unseal.
    Tpm(TpmError),
    /// The slot is sealed but not released: the platform's measurements
    /// changed. The key is not replaced: the operator decides.
    NotReleased,
    /// The unsealed payload is not a P-384 key.
    Key(KeyError),
    /// The kernel's generator failed.
    Random,
    /// Ten generated scalars in a row were out of range (never, unless a
    /// generator is broken).
    NoScalar,
    /// The request could not be made.
    Csr(CsrError),
    /// The chain's leaf could not be read.
    Chain(KeyError),
}

/// The holder's key at start, and what it knows of its certificate.
pub struct Provisioned {
    /// The key, in software.
    pub backend: SoftwareP384,
    /// Whether it was generated (and sealed) at this start.
    pub generated: bool,
    /// The certificate request for the configured names, PEM.
    pub csr_pem: String,
    /// Whether the chain's leaf carries this key: until it does, the holder
    /// serves nothing.
    pub ready: bool,
}

impl core::fmt::Debug for Provisioned {
    /// Never the key.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Provisioned")
            .field("generated", &self.generated)
            .field("ready", &self.ready)
            .finish_non_exhaustive()
    }
}

/// Start with the key in `slot`: unseal it, or generate and seal it; make
/// the request for `names`; compare it with the leaf of `chain_pem` (the
/// public data file's text, or `None` when the image has none).
///
/// # Errors
///
/// [`ProvisionError`]: a refusal to start (the slot not released, the TPM
/// failing, a payload that is not a key); a missing or mismatched chain is
/// not an error but `ready: false`.
pub fn provision(
    tpm: &mut dyn Tpm,
    slot: u32,
    random: &dyn Random,
    names: &[&str],
    chain_pem: Option<&str>,
) -> Result<Provisioned, ProvisionError> {
    let (mut backend, generated) = match tpm.state(slot).map_err(ProvisionError::Tpm)? {
        SlotState::SealedNotReleased => return Err(ProvisionError::NotReleased),
        SlotState::Sealed => {
            let payload = tpm.unseal(slot).map_err(ProvisionError::Tpm)?;
            (from_payload(&payload)?, false)
        }
        SlotState::Empty => {
            let scalar = generate(tpm, random)?;
            let backend = SoftwareP384::from_scalar(&scalar).map_err(ProvisionError::Key)?;
            tpm.seal(slot, scalar.as_slice())
                .map_err(ProvisionError::Tpm)?;
            (backend, true)
        }
    };
    let request = csr::request(&mut backend, names, random).map_err(ProvisionError::Csr)?;
    let ready = match chain_pem {
        None => false,
        Some(text) => {
            let chain = csr::pem_blocks(text, "CERTIFICATE");
            match chain.first() {
                None => false,
                Some(leaf) => {
                    csr::certificate_spki(leaf).map_err(ProvisionError::Chain)? == backend.spki()
                }
            }
        }
    };
    Ok(Provisioned {
        backend,
        generated,
        csr_pem: csr::pem("CERTIFICATE REQUEST", &request),
        ready,
    })
}

/// A key from a sealed payload: a raw scalar, or PKCS#8.
fn from_payload(payload: &[u8]) -> Result<SoftwareP384, ProvisionError> {
    if let Ok(scalar) = <&[u8; 48]>::try_from(payload) {
        return SoftwareP384::from_scalar(scalar).map_err(ProvisionError::Key);
    }
    if payload.len() > MAX_SEALED {
        return Err(ProvisionError::Key(KeyError::Malformed));
    }
    // A legacy slot must remain intact for rollback. Never pad or reseal it.
    if payload.len() == 32 {
        return Err(ProvisionError::Key(KeyError::OtherCurve));
    }
    SoftwareP384::from_pkcs8(payload).map_err(ProvisionError::Key)
}

/// A scalar from both generators, hashed: SHA-384 of 48 bytes of the TPM's
/// and 48 of the kernel's, again while out of the group's range.
fn generate(tpm: &mut dyn Tpm, random: &dyn Random) -> Result<Zeroizing<[u8; 48]>, ProvisionError> {
    for _ in 0..10 {
        let mut input = Zeroizing::new([0_u8; 96]);
        let (from_tpm, from_kernel) = input.split_at_mut(48);
        tpm.random(from_tpm).map_err(ProvisionError::Tpm)?;
        random
            .fill(from_kernel)
            .map_err(|_| ProvisionError::Random)?;
        let scalar = Zeroizing::new(libcrux_sha2::sha384(input.as_slice()));
        if SoftwareP384::from_scalar(&scalar).is_ok() {
            return Ok(scalar);
        }
    }
    Err(ProvisionError::NoScalar)
}

/// A TPM in memory, for host tests and QEMU rows until the platform's TPM
/// service exists: slots, a release switch, and a counter generator.
#[cfg(feature = "test-source")]
#[derive(Debug, Default)]
pub struct TestTpm {
    /// The sealed slots.
    slots: Vec<(u32, Zeroizing<Vec<u8>>)>,
    /// Whether unsealing is refused (measurements changed).
    pub withheld: bool,
    /// How often each was asked, for tests.
    pub calls: TpmCalls,
    /// The generator's counter.
    counter: u64,
}

/// How often a [`TestTpm`] was asked each thing.
#[cfg(feature = "test-source")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TpmCalls {
    /// `state`.
    pub state: u32,
    /// `unseal`.
    pub unseal: u32,
    /// `seal`.
    pub seal: u32,
    /// `random`.
    pub random: u32,
}

#[cfg(feature = "test-source")]
impl Tpm for TestTpm {
    fn state(&mut self, slot: u32) -> Result<SlotState, TpmError> {
        self.calls.state += 1;
        Ok(match self.slots.iter().any(|(at, _)| *at == slot) {
            false => SlotState::Empty,
            true if self.withheld => SlotState::SealedNotReleased,
            true => SlotState::Sealed,
        })
    }

    fn unseal(&mut self, slot: u32) -> Result<Zeroizing<Vec<u8>>, TpmError> {
        self.calls.unseal += 1;
        if self.withheld {
            return Err(TpmError);
        }
        self.slots
            .iter()
            .find(|(at, _)| *at == slot)
            .map(|(_, payload)| Zeroizing::new(payload.to_vec()))
            .ok_or(TpmError)
    }

    fn seal(&mut self, slot: u32, payload: &[u8]) -> Result<(), TpmError> {
        self.calls.seal += 1;
        if payload.len() > MAX_SEALED || self.slots.iter().any(|(at, _)| *at == slot) {
            return Err(TpmError);
        }
        self.slots.push((slot, Zeroizing::new(payload.to_vec())));
        Ok(())
    }

    fn random(&mut self, out: &mut [u8]) -> Result<(), TpmError> {
        self.calls.random += 1;
        if out.len() > 64 {
            return Err(TpmError);
        }
        for chunk in out.chunks_mut(32) {
            self.counter += 1;
            let block = libcrux_sha2::sha256(&self.counter.to_le_bytes());
            for (to, from) in chunk.iter_mut().zip(block) {
                *to = from;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "test-source")]
impl TestTpm {
    /// A TPM whose `slot` already holds `payload`.
    #[must_use]
    pub fn sealed(slot: u32, payload: &[u8]) -> Self {
        Self {
            slots: alloc::vec![(slot, Zeroizing::new(payload.to_vec()))],
            ..Self::default()
        }
    }
}
