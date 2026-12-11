//! `fg-keys`'s start as a unit of the service: the key holder (`ferrgate-keys`,
//! `docs/TLS.md` §5) whose key is sealed in the platform's TPM (Ferrix's
//! `docs/microkernel/TPM-SEALED-KEYS.md`; the customer moved ND-10 to TPM
//! sealing, 2026-12-11).
//!
//! * [`LinkTpm`] is [`ferrgate_keys::provision::Tpm`] over the unit's `tpm`
//!   link to the platform's TPM service: one `ferrix-tpmlink` request, one
//!   answer, about the unit's own slot. Random bytes are asked in requests of
//!   at most [`RANDOM_MOST`], the link's bound. Every buffer that held a
//!   secret is zeroed when it goes.
//! * [`link_name`]: the unit's end of the link is named `tpm<slot>`, as the
//!   description's generator names it; a unit holds one.
//! * [`start`]: on the first start the slot is empty, so a key is generated,
//!   sealed, and its certificate request made; later starts unseal it. The
//!   holder serves `fg-tls` only once the handed chain's leaf carries the
//!   key; until then it answers every request `NotReady`, and the request is
//!   on the log for the operator to take to a CA.
//!
//! The private key never leaves this process: it crosses the `tpm` link only
//! to be sealed, and the `keys` link carries transcript hashes in and
//! signatures out.

#![no_std]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_crypto::Random;
use ferrgate_keyproto::KeyId;
use ferrgate_keys::backend::KeyBackend;
use ferrgate_keys::provision::{ProvisionError, SlotState, Tpm, TpmError, provision};
use ferrgate_keys::{ClientId, Grant, HeldKey, Holder, Purpose};
use ferrix_tpmlink::{
    ANSWER_MOST, APPROVAL_BYTES, Answer, DIGEST, KEY_BYTES, RANDOM_MOST, REQUEST_MOST, Request,
    SLOTS, STATE_PCRS, StateBody, Status,
};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

/// The key's id at the holder, which `fg-tls` names it by.
pub const KEY: KeyId = 1;

/// `fg-tls`'s grant: TLS 1.3 server signatures with [`KEY`], 100 a second.
#[must_use]
pub fn tls_grant() -> Grant {
    Grant {
        keys: vec![(KEY, Purpose::Tls13Server)],
        per_second: 100,
        burst: 100,
    }
}

/// The unit's `tpm` link as a transport: write one request, wait for and read
/// one answer.
pub trait Link {
    /// Send `request` and read the answer into `answer`: its length, or `None`
    /// when the service did not answer in time or the link failed.
    fn ask(&mut self, request: &[u8], answer: &mut [u8]) -> Option<usize>;
}

/// The platform's TPM service over a unit's `tpm` link.
#[derive(Debug)]
pub struct LinkTpm<L> {
    link: L,
    /// The last answer's status, for the log: why a request was not done
    /// ([`Status::NotReleased`] when this boot's PCRs are not the seal's).
    pub last: Option<Status>,
    /// This boot's PCR 4, 7 and 9, from the slot's state, for the log: an
    /// operator sees which changed when a seal is not released.
    pub pcrs: Option<[[u8; DIGEST]; STATE_PCRS]>,
    /// The slot's epoch counter, from its state: 0 when it is not defined.
    pub epoch: u64,
    /// The operator's update key (its public point): a new key is sealed under
    /// it, so that an image the operator approves unseals it (Ferrix's NS-14,
    /// `TPM-SEALED-KEYS.md` §14), instead of to this boot's PCR 9 alone.
    pub update_key: Option<[u8; KEY_BYTES]>,
    /// The operator's approval of this image, which an unseal under an update
    /// key needs.
    pub approval: Option<[u8; APPROVAL_BYTES]>,
}

/// An update key file's first bytes (Ferrix's `xtask tpm-approve`): x and y follow.
pub const KEY_MAGIC: &[u8; 8] = b"FXUPDKEY";
/// An approval's first bytes (Ferrix's `ferrix_tpm2::policy::APPROVAL_MAGIC`).
pub const APPROVAL_MAGIC: &[u8; 8] = b"FXAPPRV\x01";

/// The update key and the approval among a unit's handed files, told apart by
/// their first bytes: a file that is neither is not theirs.
#[must_use]
pub fn update_files<'a>(
    files: impl IntoIterator<Item = &'a [u8]>,
) -> (Option<[u8; KEY_BYTES]>, Option<[u8; APPROVAL_BYTES]>) {
    let (mut key, mut approval) = (None, None);
    for bytes in files {
        if let Some(rest) = bytes.strip_prefix(&KEY_MAGIC[..]) {
            key = rest
                .get(..KEY_BYTES)
                .and_then(|point| point.try_into().ok());
        } else if bytes.starts_with(APPROVAL_MAGIC) {
            approval = bytes
                .get(..APPROVAL_BYTES)
                .and_then(|whole| whole.try_into().ok());
        }
    }
    (key, approval)
}

impl<L: Link> LinkTpm<L> {
    /// The TPM behind `link`.
    pub const fn new(link: L) -> Self {
        Self {
            link,
            last: None,
            pcrs: None,
            epoch: 0,
            update_key: None,
            approval: None,
        }
    }

    /// Ask `request` and give a done answer's payload to `take`: anything
    /// else is [`TpmError`], its status kept in [`LinkTpm::last`].
    fn call<R>(
        &mut self,
        request: &Request<'_>,
        take: impl FnOnce(&[u8]) -> Result<R, TpmError>,
    ) -> Result<R, TpmError> {
        let mut bytes = Zeroizing::new([0_u8; REQUEST_MOST]);
        let length = request.encode(bytes.as_mut_slice()).map_err(|_| TpmError)?;
        let mut out = Zeroizing::new([0_u8; ANSWER_MOST]);
        self.last = None;
        let got = self
            .link
            .ask(bytes.get(..length).ok_or(TpmError)?, out.as_mut_slice())
            .ok_or(TpmError)?;
        let answer = Answer::decode(out.get(..got).ok_or(TpmError)?).map_err(|_| TpmError)?;
        self.last = Some(answer.status);
        if answer.status != Status::Done {
            return Err(TpmError);
        }
        take(answer.payload)
    }
}

/// The link's slot for `slot`: below [`SLOTS`].
fn link_slot(slot: u32) -> Result<u8, TpmError> {
    u8::try_from(slot)
        .ok()
        .filter(|slot| *slot < SLOTS)
        .ok_or(TpmError)
}

impl<L: Link> Tpm for LinkTpm<L> {
    fn state(&mut self, slot: u32) -> Result<SlotState, TpmError> {
        let slot = link_slot(slot)?;
        let body = self.call(&Request::State { slot }, |payload| {
            StateBody::decode(payload).map_err(|_| TpmError)
        })?;
        self.pcrs = Some(body.pcrs);
        self.epoch = body.epoch;
        // Whether a sealed slot is released is the unseal's answer
        // (`Status::NotReleased`), not the state's.
        Ok(if body.sealed {
            SlotState::Sealed
        } else {
            SlotState::Empty
        })
    }

    fn unseal(&mut self, slot: u32) -> Result<Zeroizing<Vec<u8>>, TpmError> {
        let slot = link_slot(slot)?;
        let approval = self.approval;
        let request = Request::Unseal {
            slot,
            approval: approval.as_ref().map(|whole| &whole[..]),
        };
        self.call(&request, |payload| Ok(Zeroizing::new(payload.to_vec())))
    }

    fn seal(&mut self, slot: u32, payload: &[u8]) -> Result<(), TpmError> {
        let slot = link_slot(slot)?;
        // Never `replace`: a slot that holds a key keeps it; replacing is the
        // operator's, through the unit's public `replace-sealed-<slot>` file.
        let key = self.update_key;
        let request = Request::Seal {
            slot,
            replace: false,
            update_key: key.as_ref().map(|point| &point[..]),
            secret: payload,
        };
        self.call(&request, |_| Ok(()))
    }

    fn random(&mut self, out: &mut [u8]) -> Result<(), TpmError> {
        for chunk in out.chunks_mut(RANDOM_MOST) {
            let count = u16::try_from(chunk.len()).map_err(|_| TpmError)?;
            self.call(&Request::Random { count }, |payload| {
                if payload.len() != chunk.len() {
                    return Err(TpmError);
                }
                chunk.copy_from_slice(payload);
                Ok(())
            })?;
        }
        Ok(())
    }
}

/// The name of a unit's end of its `tpm` link to `slot`, as the description's
/// generator names it: `tpm0` to `tpm7`.
#[must_use]
pub fn link_name(slot: u8) -> String {
    alloc::format!("tpm{slot}")
}

/// How the key came to the holder at this start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The slot was empty: generated from the TPM's and the kernel's random
    /// bytes, and sealed.
    Generated,
    /// The slot held it: unsealed.
    Unsealed,
}

/// The holder, started.
pub struct Started<'r> {
    /// The holder: serving, or answering every request `NotReady`.
    pub holder: Holder<'r>,
    /// `fg-tls`'s client at the holder.
    pub client: ClientId,
    /// Whether the handed chain's leaf carries the key: the holder serves.
    pub ready: bool,
    /// How the key came.
    pub origin: Origin,
    /// The key's certificate request for the plan's names, PEM.
    pub csr_pem: String,
    /// SHA-256 of the key's SubjectPublicKeyInfo: the same on every start
    /// that has the same key.
    pub fingerprint: [u8; 32],
}

impl core::fmt::Debug for Started<'_> {
    /// Never the key.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Started")
            .field("ready", &self.ready)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// Start the holder with the key in `slot` of `tpm`: generated and sealed when
/// the slot is empty, unsealed otherwise (`ferrgate_keys::provision`), its
/// request made for `names`, and compared with the leaf of `chain_pem` (the
/// handed public file's text, `None` when none was handed).
///
/// # Errors
///
/// [`ProvisionError`]: the TPM failed or refused (a seal not released among
/// them: see [`LinkTpm::last`]), or the unsealed bytes are not a key. A
/// missing or other chain is not an error: the holder starts not ready.
pub fn start<'r>(
    tpm: &mut dyn Tpm,
    slot: u32,
    random: &'r dyn Random,
    names: &[&str],
    chain_pem: Option<&str>,
) -> Result<Started<'r>, ProvisionError> {
    let provisioned = provision(tpm, slot, random, names, chain_pem)?;
    let fingerprint = libcrux_sha2::sha256(provisioned.backend.spki());
    let origin = if provisioned.generated {
        Origin::Generated
    } else {
        Origin::Unsealed
    };
    let mut holder = if provisioned.ready {
        Holder::new(
            vec![HeldKey {
                id: KEY,
                purpose: Purpose::Tls13Server,
                backend: Box::new(provisioned.backend),
            }],
            random,
        )
        .map_err(|_| ProvisionError::Key(ferrgate_keys::pkcs8::KeyError::Malformed))?
    } else {
        Holder::not_ready(random)
    };
    let client = holder.open(tls_grant(), 0);
    Ok(Started {
        holder,
        client,
        ready: provisioned.ready,
        origin,
        csr_pem: provisioned.csr_pem,
        fingerprint,
    })
}

/// `bytes` as lowercase hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        for nibble in [byte.wrapping_shr(4), byte & 0x0f] {
            let digit = DIGITS.get(usize::from(nibble)).copied().unwrap_or(b'?');
            text.push(char::from(digit));
        }
    }
    text
}
