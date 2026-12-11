//! Live signed site updates, tier T-A1 (ferrgate-live's design, ledger
//! 12100): a site bundle (ROUTING.md §3.6) arrives wrapped in an envelope
//! signed by a content key C, with the release key R's delegation to C.
//! `fg-files` checks both against R's public point, which the measured image
//! carries, and its stored highest values, before the bundle may serve.
//!
//! The formats, all integers little-endian, every length fixed or bounded:
//!
//! ```text
//! delegation record   107 bytes, signed by R (ECDSA P-256 over its SHA-256)
//!   0   "FGDELEG1"
//!   8   purpose, 16 bytes: "ferrgate-content"
//!   24  algorithm u8: 1, ECDSA P-256 with SHA-256 (a hybrid with ML-DSA-65
//!       later is another value, both signatures then required)
//!   25  reserved u8, 0
//!   26  C's public point, uncompressed, 65 bytes
//!   91  serial u64: a higher one revokes every lower one
//!   99  min_bundle_version u64
//! envelope record     112 bytes, signed by C
//!   0   "FGSITE01"
//!   8   purpose, 16 bytes: "ferrgate-content"
//!   24  the bundle's SHA-256
//!   56  version u64
//!   64  site id, 32 bytes, zero-padded
//!   96  created u64, seconds since 1970 (informational: no clock is trusted)
//!   104 the delegation's serial u64
//! a signed record     the record, the signature's length u8 (8..=72), the
//!                     signature, DER ECDSA-Sig-Value
//! an upload           "FGUPLD01", the signed delegation, the signed
//!                     envelope, then the bundle to the end
//! ```
//!
//! **Why a delegation can never be taken for an NS-14 approval, or the
//! other way round (12100 A2).** R signs exactly two kinds of thing. An NS-14
//! approval is R's ECDSA over the raw digest `H(A ‖ policyRef)`, whose
//! preimage is 50 bytes: a 32-byte policy digest and `ferrix ns14 slot <n>`
//! (18 bytes). A delegation is R's ECDSA over `H(record)`, whose preimage is
//! the 107-byte record above, beginning `FGDELEG1ferrgate-content`. Both
//! are ECDSA over one SHA-256 digest, so a signature of one kind verifies as
//! the other only if the two preimages hash alike: they differ in length
//! (50 against 107) and in their first bytes, so that needs a SHA-256
//! collision. And neither verifier takes the other's shape: this crate reads
//! only a 107-byte record with its magic and purpose, and the TPM checks an
//! approval against a digest it computes itself from a 50-byte preimage.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::vec::Vec;
use ferrgate_crypto::VerifyP256;

mod store;

pub use store::{Baked, MemoryStore, StateStore, floor};

/// The purpose both records carry: site content.
pub const PURPOSE: &[u8; 16] = b"ferrgate-content";
/// A delegation record's first bytes.
pub const DELEGATION_MAGIC: &[u8; 8] = b"FGDELEG1";
/// An envelope record's first bytes.
pub const ENVELOPE_MAGIC: &[u8; 8] = b"FGSITE01";
/// An upload's first bytes.
pub const UPLOAD_MAGIC: &[u8; 8] = b"FGUPLD01";
/// A delegation record's length.
pub const DELEGATION_BYTES: usize = 107;
/// An envelope record's length.
pub const ENVELOPE_BYTES: usize = 112;
/// The one algorithm: ECDSA P-256 with SHA-256.
pub const P256_SHA256: u8 = 1;
/// The longest DER ECDSA P-256 signature.
pub const MOST_SIGNATURE: usize = 72;
/// The longest bundle an upload carries.
pub const MOST_BUNDLE: usize = 4 * 1024 * 1024;
/// The longest upload.
pub const MOST_UPLOAD: usize = MOST_BUNDLE + 8 + 2 * (ENVELOPE_BYTES + 1 + MOST_SIGNATURE);

/// A delegation record, read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delegation {
    /// C's public point, uncompressed.
    pub content_key: [u8; 65],
    /// Its serial.
    pub serial: u64,
    /// The lowest bundle version it allows.
    pub min_bundle_version: u64,
}

/// An envelope record, read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Envelope {
    /// The bundle's SHA-256.
    pub bundle_sha256: [u8; 32],
    /// The bundle's version.
    pub version: u64,
    /// The site it is for.
    pub site: [u8; 32],
    /// When it was made (informational).
    pub created: u64,
    /// The delegation it is signed under.
    pub serial: u64,
}

/// What a box holds against rollback: the highest values it has accepted,
/// or the image's baked-in minimums, whichever is higher (12100 A4, Q3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Highest {
    /// The highest bundle version accepted.
    pub version: u64,
    /// The highest delegation serial accepted.
    pub serial: u64,
}

/// An upload, verified: the bundle may serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accepted<'a> {
    /// Its version.
    pub version: u64,
    /// The delegation's serial.
    pub serial: u64,
    /// The bundle's SHA-256.
    pub digest: [u8; 32],
    /// The bundle's bytes, a part of the upload.
    pub bundle: &'a [u8],
}

/// Why an upload is refused, in the order the checks run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Not an upload: no magic, too long, or cut short.
    Malformed,
    /// The delegation record is not one: its magic, length or algorithm.
    Delegation,
    /// The delegation is for another purpose.
    Purpose,
    /// The delegation is not signed by the release key.
    DelegationSignature,
    /// Its serial is below the highest accepted: revoked.
    Revoked,
    /// The envelope record is not one.
    Envelope,
    /// The envelope is not signed by the delegated content key.
    EnvelopeSignature,
    /// The envelope names another delegation serial.
    SerialMismatch,
    /// The version is not above the highest accepted.
    OldVersion,
    /// The version is below the delegation's minimum.
    BelowMinimum,
    /// The site id is another site's.
    Site,
    /// The bundle's SHA-256 is not the envelope's.
    Digest,
    /// The bundle is not a well-formed bundle.
    Bundle,
}

impl Refusal {
    /// A short reason, for the log.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Refusal::Malformed => "not an upload",
            Refusal::Delegation => "the delegation is malformed",
            Refusal::Purpose => "the delegation is for another purpose",
            Refusal::DelegationSignature => "the delegation is not the release key's",
            Refusal::Revoked => "the delegation's serial is revoked",
            Refusal::Envelope => "the envelope is malformed",
            Refusal::EnvelopeSignature => "the envelope is not the content key's",
            Refusal::SerialMismatch => "the envelope names another delegation",
            Refusal::OldVersion => "the version is not above the one serving",
            Refusal::BelowMinimum => "the version is below the delegation's minimum",
            Refusal::Site => "the bundle is for another site",
            Refusal::Digest => "the bundle's digest is not the envelope's",
            Refusal::Bundle => "the bundle is malformed",
        }
    }
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// Read a delegation record: exactly [`DELEGATION_BYTES`], its magic, the
/// one algorithm, the reserved byte zero; the purpose is returned apart for
/// the caller to judge.
///
/// # Errors
///
/// [`Refusal::Delegation`] for anything else.
pub fn read_delegation(record: &[u8]) -> Result<(Delegation, [u8; 16]), Refusal> {
    if record.len() != DELEGATION_BYTES || record.get(..8) != Some(DELEGATION_MAGIC.as_slice()) {
        return Err(Refusal::Delegation);
    }
    if record.get(24) != Some(&P256_SHA256) || record.get(25) != Some(&0) {
        return Err(Refusal::Delegation);
    }
    let purpose: [u8; 16] = record
        .get(8..24)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Refusal::Delegation)?;
    let content_key: [u8; 65] = record
        .get(26..91)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(Refusal::Delegation)?;
    if content_key.first() != Some(&4) {
        return Err(Refusal::Delegation);
    }
    Ok((
        Delegation {
            content_key,
            serial: u64_at(record, 91).ok_or(Refusal::Delegation)?,
            min_bundle_version: u64_at(record, 99).ok_or(Refusal::Delegation)?,
        },
        purpose,
    ))
}

/// A delegation record's bytes, for R to sign.
#[must_use]
pub fn delegation_record(delegation: &Delegation, purpose: &[u8; 16]) -> [u8; DELEGATION_BYTES] {
    let mut out = [0_u8; DELEGATION_BYTES];
    let fields: [&[u8]; 7] = [
        DELEGATION_MAGIC,
        purpose,
        &[P256_SHA256, 0],
        &delegation.content_key,
        &delegation.serial.to_le_bytes(),
        &delegation.min_bundle_version.to_le_bytes(),
        &[],
    ];
    let mut at = 0_usize;
    for field in fields {
        for &byte in field {
            if let Some(slot) = out.get_mut(at) {
                *slot = byte;
            }
            at = at.saturating_add(1);
        }
    }
    out
}

/// Read an envelope record.
///
/// # Errors
///
/// [`Refusal::Envelope`] for anything not one; [`Refusal::Purpose`] for
/// another purpose.
pub fn read_envelope(record: &[u8]) -> Result<Envelope, Refusal> {
    if record.len() != ENVELOPE_BYTES || record.get(..8) != Some(ENVELOPE_MAGIC.as_slice()) {
        return Err(Refusal::Envelope);
    }
    if record.get(8..24) != Some(PURPOSE.as_slice()) {
        return Err(Refusal::Purpose);
    }
    let field = |from: usize, to: usize| record.get(from..to).ok_or(Refusal::Envelope);
    Ok(Envelope {
        bundle_sha256: field(24, 56)?.try_into().map_err(|_| Refusal::Envelope)?,
        version: u64_at(record, 56).ok_or(Refusal::Envelope)?,
        site: field(64, 96)?.try_into().map_err(|_| Refusal::Envelope)?,
        created: u64_at(record, 96).ok_or(Refusal::Envelope)?,
        serial: u64_at(record, 104).ok_or(Refusal::Envelope)?,
    })
}

/// An envelope record's bytes, for C to sign.
#[must_use]
pub fn envelope_record(envelope: &Envelope) -> [u8; ENVELOPE_BYTES] {
    let mut out = [0_u8; ENVELOPE_BYTES];
    let fields: [&[u8]; 7] = [
        ENVELOPE_MAGIC,
        PURPOSE,
        &envelope.bundle_sha256,
        &envelope.version.to_le_bytes(),
        &envelope.site,
        &envelope.created.to_le_bytes(),
        &envelope.serial.to_le_bytes(),
    ];
    let mut at = 0_usize;
    for field in fields {
        for &byte in field {
            if let Some(slot) = out.get_mut(at) {
                *slot = byte;
            }
            at = at.saturating_add(1);
        }
    }
    out
}

/// A site id from its name: its bytes, zero-padded to 32.
#[must_use]
pub fn site_id(name: &str) -> [u8; 32] {
    let mut out = [0_u8; 32];
    for (slot, byte) in out.iter_mut().zip(name.bytes()) {
        *slot = byte;
    }
    out
}

/// Bytes read in order, each length checked.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(head)
    }

    /// A signed record of `length`: the record and its signature.
    fn signed(&mut self, length: usize) -> Option<(&'a [u8], &'a [u8])> {
        let record = self.take(length)?;
        let size = usize::from(*self.take(1)?.first()?);
        if !(8..=MOST_SIGNATURE).contains(&size) {
            return None;
        }
        Some((record, self.take(size)?))
    }
}

/// The parts of an upload: the signed delegation, the signed envelope, the
/// bundle.
pub type Parts<'a> = ((&'a [u8], &'a [u8]), (&'a [u8], &'a [u8]), &'a [u8]);

/// Split an upload into its parts, every length checked.
///
/// # Errors
///
/// [`Refusal::Malformed`].
pub fn split(upload: &[u8]) -> Result<Parts<'_>, Refusal> {
    if upload.len() > MOST_UPLOAD {
        return Err(Refusal::Malformed);
    }
    let mut input = In(upload);
    if input.take(8) != Some(UPLOAD_MAGIC.as_slice()) {
        return Err(Refusal::Malformed);
    }
    let delegation = input.signed(DELEGATION_BYTES).ok_or(Refusal::Malformed)?;
    let envelope = input.signed(ENVELOPE_BYTES).ok_or(Refusal::Malformed)?;
    Ok((delegation, envelope, input.0))
}

/// An upload's bytes from its parts: what `deploy-site` sends. `None` for
/// a signature longer than [`MOST_SIGNATURE`] or an upload over
/// [`MOST_UPLOAD`].
#[must_use]
pub fn join(delegation: (&[u8], &[u8]), envelope: (&[u8], &[u8]), bundle: &[u8]) -> Option<Vec<u8>> {
    let size = |signature: &[u8]| {
        u8::try_from(signature.len())
            .ok()
            .filter(|size| (8..=MOST_SIGNATURE).contains(&usize::from(*size)))
    };
    let parts: [&[u8]; 8] = [
        UPLOAD_MAGIC,
        delegation.0,
        &[size(delegation.1)?],
        delegation.1,
        envelope.0,
        &[size(envelope.1)?],
        envelope.1,
        bundle,
    ];
    let length = parts.iter().try_fold(0_usize, |sum, part| sum.checked_add(part.len()))?;
    if length > MOST_UPLOAD {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(length).ok()?;
    for part in parts {
        out.extend_from_slice(part);
    }
    Some(out)
}

/// Verify `upload` for `site` against the release key's public point and
/// the box's highest values: the bundle, if it may serve. The checks, in
/// order: the delegation's form and purpose, R's signature on it, its serial
/// not revoked; the envelope's form, C's signature on it, its serial the
/// delegation's; the version above the highest and at least the
/// delegation's minimum; the site; the bundle's digest; the bundle's form.
///
/// # Errors
///
/// The first [`Refusal`].
pub fn verify<'a>(
    upload: &'a [u8],
    release_key: &[u8; 65],
    site: &[u8; 32],
    highest: Highest,
    verifier: &dyn VerifyP256,
) -> Result<Accepted<'a>, Refusal> {
    let ((delegation_record, delegation_signature), (envelope_record, envelope_signature), bundle) =
        split(upload)?;
    let (delegation, purpose) = read_delegation(delegation_record)?;
    if purpose != *PURPOSE {
        return Err(Refusal::Purpose);
    }
    verifier
        .verify(release_key, delegation_record, delegation_signature)
        .map_err(|_| Refusal::DelegationSignature)?;
    if delegation.serial < highest.serial {
        return Err(Refusal::Revoked);
    }
    let envelope = read_envelope(envelope_record)?;
    verifier
        .verify(&delegation.content_key, envelope_record, envelope_signature)
        .map_err(|_| Refusal::EnvelopeSignature)?;
    if envelope.serial != delegation.serial {
        return Err(Refusal::SerialMismatch);
    }
    if envelope.version <= highest.version {
        return Err(Refusal::OldVersion);
    }
    if envelope.version < delegation.min_bundle_version {
        return Err(Refusal::BelowMinimum);
    }
    if envelope.site != *site {
        return Err(Refusal::Site);
    }
    let digest = ferrix_sha256::digest(bundle);
    if digest != envelope.bundle_sha256 {
        return Err(Refusal::Digest);
    }
    ferrgate_bundle::Bundle::open(bundle, &digest).map_err(|_| Refusal::Bundle)?;
    Ok(Accepted {
        version: envelope.version,
        serial: delegation.serial,
        digest,
        bundle,
    })
}

/// Verify `upload` against the floor of `store` and `baked`, and record it
/// in `store` when it passes: what fg-files calls on a staged upload.
///
/// # Errors
///
/// The first [`Refusal`]; `store` is then unchanged.
pub fn admit<'a>(
    upload: &'a [u8],
    release_key: &[u8; 65],
    site: &[u8; 32],
    store: &mut dyn StateStore,
    baked: Baked,
    verifier: &dyn VerifyP256,
) -> Result<Accepted<'a>, Refusal> {
    let accepted = verify(upload, release_key, site, floor(store, baked), verifier)?;
    store.record(Highest {
        version: accepted.version,
        serial: accepted.serial,
    });
    Ok(accepted)
}

#[cfg(test)]
mod tests;
