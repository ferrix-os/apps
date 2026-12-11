//! The holder's start over a `tpm` link, against a TPM service in memory that
//! reads and answers `ferrix-tpmlink`'s records as the platform's does: a key
//! generated and sealed on the first start, the same key unsealed on the
//! next, the chain's leaf compared, a seal not released refused with its
//! status kept, random bytes asked within the link's bound, and an answer
//! that is not one refused.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    reason = "test fixtures"
)]

extern crate std;

use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{Refusal, Request as KeyRequest};
use ferrgate_keys::provision::{ProvisionError, SlotState, Tpm, TpmError};
use ferrix_tpmlink::{
    ANSWER_MOST, Answer, DIGEST, RANDOM_MOST, Request, SECRET_MOST, STATE_PCRS, StateBody, Status,
};

use super::*;

const LEAF: &str = include_str!("../../tls/tests/data/leaf.pem");
const LEAF_KEY: &str = include_str!("../../tls/tests/data/leaf.key.pem");
const NAMES: [&str; 2] = ["ferrgate.test", "*.sites.test"];

/// A counter's SHA-256 blocks: enough for a test's keys and nonces.
#[derive(Debug, Default)]
struct Counter(AtomicU64);

impl Random for Counter {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        for chunk in out.chunks_mut(32) {
            let count = self.0.fetch_add(1, Ordering::Relaxed) + 1;
            let block = libcrux_sha2::sha256(&(count + 1000).to_le_bytes());
            chunk.copy_from_slice(&block[..chunk.len()]);
        }
        Ok(())
    }
}

// The holder borrows its generator for its life; a test's is leaked.
fn random() -> &'static Counter {
    alloc::boxed::Box::leak(alloc::boxed::Box::default())
}

/// A TPM service in memory, answering one unit's link as `tpmd` does: its
/// slots, whether this boot's PCRs are the seals', and every request it was
/// asked.
#[derive(Debug, Default)]
struct Service {
    slots: [Option<Vec<u8>>; 8],
    withheld: bool,
    asked: Vec<Vec<u8>>,
    counter: u8,
    /// Answer with these bytes instead, once.
    garbage: Option<Vec<u8>>,
}

impl Service {
    fn answer(&mut self, request: &Request<'_>, out: &mut [u8]) -> usize {
        let pcrs = [[0x44; DIGEST], [0x77; DIGEST], [0x99; DIGEST]];
        let mut body = [0_u8; ANSWER_MOST];
        let answer = match *request {
            Request::State { slot } => {
                let state = StateBody {
                    sealed: self.slots[usize::from(slot)].is_some(),
                    pcrs,
                    epoch: 0,
                };
                let bytes = state.encode();
                body[..bytes.len()].copy_from_slice(&bytes);
                Answer {
                    status: Status::Done,
                    payload: &body[..bytes.len()],
                }
            }
            Request::Unseal { slot, .. } => match &self.slots[usize::from(slot)] {
                None => Answer::bare(Status::Empty),
                Some(_) if self.withheld => Answer::bare(Status::NotReleased),
                Some(secret) => {
                    body[..secret.len()].copy_from_slice(secret);
                    Answer {
                        status: Status::Done,
                        payload: &body[..secret.len()],
                    }
                }
            },
            Request::Seal {
                slot,
                replace,
                secret,
                ..
            } => {
                let place = &mut self.slots[usize::from(slot)];
                if place.is_some() && !replace {
                    Answer::bare(Status::Occupied)
                } else {
                    *place = Some(secret.to_vec());
                    Answer::bare(Status::Done)
                }
            }
            Request::RaiseEpoch { .. } => Answer::bare(Status::Refused),
            Request::Random { count } => {
                for byte in &mut body[..usize::from(count)] {
                    self.counter = self.counter.wrapping_add(1);
                    *byte = self.counter;
                }
                Answer {
                    status: Status::Done,
                    payload: &body[..usize::from(count)],
                }
            }
        };
        answer.encode(out).unwrap()
    }
}

/// The unit's end of the link to a [`Service`].
#[derive(Debug)]
struct Wire<'a>(&'a mut Service);

impl Link for Wire<'_> {
    fn ask(&mut self, request: &[u8], answer: &mut [u8]) -> Option<usize> {
        self.0.asked.push(request.to_vec());
        if let Some(garbage) = self.0.garbage.take() {
            answer[..garbage.len()].copy_from_slice(&garbage);
            return Some(garbage.len());
        }
        // The service refuses what does not decode, as tpmd does.
        let Ok(decoded) = Request::decode(request) else {
            return Some(Answer::bare(Status::Refused).encode(answer).unwrap());
        };
        Some(self.0.answer(&decoded, answer))
    }
}

/// The test leaf's key's scalar.
fn leaf_scalar() -> [u8; 32] {
    let der = ferrgate_keys::csr::pem_blocks(LEAF_KEY, "PRIVATE KEY").remove(0);
    *ferrgate_keys::pkcs8::parse_p256(&der).unwrap().scalar
}

/// A request for `fg-tls`'s public key, which a serving holder answers.
fn public() -> Vec<u8> {
    ferrgate_keyproto::encode_request(&KeyRequest::Public { key: KEY }).unwrap()
}

#[test]
fn the_first_start_generates_and_seals_and_the_next_unseals_the_same_key() {
    let mut service = Service::default();
    let random = random();
    let first = {
        let mut tpm = LinkTpm::new(Wire(&mut service));
        let started = start(&mut tpm, 0, random, &NAMES, None).unwrap();
        assert_eq!(
            tpm.pcrs,
            Some([[0x44; DIGEST], [0x77; DIGEST], [0x99; DIGEST]])
        );
        started
    };
    assert_eq!(first.origin, Origin::Generated);
    assert!(!first.ready, "no chain: nothing served");
    assert!(
        first
            .csr_pem
            .starts_with("-----BEGIN CERTIFICATE REQUEST-----\n")
    );
    let sealed = service.slots[0].clone().unwrap();
    assert_eq!(sealed.len(), 32, "the scalar alone is sealed");
    assert!(service.slots[1..].iter().all(Option::is_none));
    // State, random, seal: in that order, and the seal never replaces.
    let ops: Vec<u8> = service.asked.iter().map(|request| request[0]).collect();
    assert_eq!(ops, [1, 4, 3]);
    assert_eq!(service.asked[2][4], 0, "the seal does not ask to replace");

    let mut holder = first.holder;
    let refused = holder.serve(first.client, 0, &public());
    assert_eq!(
        ferrgate_keyproto::parse_response(&refused).unwrap(),
        Err(Refusal::NotReady)
    );

    service.asked.clear();
    let mut tpm = LinkTpm::new(Wire(&mut service));
    let second = start(&mut tpm, 0, random, &NAMES, None).unwrap();
    assert_eq!(second.origin, Origin::Unsealed);
    assert_eq!(second.fingerprint, first.fingerprint, "the same key");
    assert!(!second.ready);
    let ops: Vec<u8> = service.asked.iter().map(|request| request[0]).collect();
    assert_eq!(ops, [1, 2], "state, unseal: nothing sealed again");
    assert_eq!(service.slots[0].as_deref(), Some(sealed.as_slice()));
}

#[test]
fn a_chain_whose_leaf_carries_the_key_makes_the_holder_serve() {
    let mut service = Service::default();
    service.slots[0] = Some(leaf_scalar().to_vec());
    let mut tpm = LinkTpm::new(Wire(&mut service));
    let started = start(&mut tpm, 0, random(), &NAMES, Some(LEAF)).unwrap();
    assert!(started.ready);
    assert_eq!(started.origin, Origin::Unsealed);
    let leaf = ferrgate_keys::csr::pem_blocks(LEAF, "CERTIFICATE").remove(0);
    let spki = ferrgate_keys::csr::certificate_spki(&leaf).unwrap();
    assert_eq!(started.fingerprint, libcrux_sha2::sha256(spki));
    let mut holder = started.holder;
    let answer = holder.serve(started.client, 0, &public());
    assert_eq!(
        ferrgate_keyproto::parse_response(&answer).unwrap(),
        Ok(spki)
    );
}

#[test]
fn a_generated_key_is_not_the_handed_leafs() {
    let mut service = Service::default();
    let mut tpm = LinkTpm::new(Wire(&mut service));
    let started = start(&mut tpm, 0, random(), &NAMES, Some(LEAF)).unwrap();
    assert_eq!(started.origin, Origin::Generated);
    assert!(!started.ready, "the leaf carries another key");
}

#[test]
fn a_seal_not_released_is_refused_and_says_so() {
    let mut service = Service::default();
    service.slots[3] = Some(leaf_scalar().to_vec());
    service.withheld = true;
    let mut tpm = LinkTpm::new(Wire(&mut service));
    assert_eq!(
        start(&mut tpm, 3, random(), &NAMES, Some(LEAF)).err(),
        Some(ProvisionError::Tpm(TpmError))
    );
    assert_eq!(tpm.last, Some(Status::NotReleased));
    assert!(tpm.pcrs.is_some(), "the PCRs to say on the log");
}

#[test]
fn random_bytes_are_asked_within_the_links_bound() {
    let mut service = Service::default();
    let mut out = [0_u8; 2 * RANDOM_MOST + 5];
    LinkTpm::new(Wire(&mut service)).random(&mut out).unwrap();
    let counts: Vec<u16> = service
        .asked
        .iter()
        .map(|request| u16::from_le_bytes([request[2], request[3]]))
        .collect();
    assert_eq!(counts, [64, 64, 5]);
    assert!(out.iter().all(|byte| *byte != 0), "every byte the TPM's");
    assert_eq!(out[0], 1);
    assert_eq!(out[2 * RANDOM_MOST + 4], 133);
}

#[test]
fn an_answer_that_is_not_one_or_not_done_is_an_error() {
    let mut service = Service {
        garbage: Some(vec![0, 1, 0, 0, 0, 0, 0, 0]),
        ..Service::default()
    };
    let mut tpm = LinkTpm::new(Wire(&mut service));
    assert_eq!(tpm.state(0), Err(TpmError), "a reserved byte set");
    assert_eq!(tpm.last, None);
    // Random bytes fewer than asked.
    let mut short = vec![0_u8; 8 + 3];
    Answer {
        status: Status::Done,
        payload: &[1, 2, 3],
    }
    .encode(&mut short)
    .unwrap();
    service.garbage = Some(short);
    let mut tpm = LinkTpm::new(Wire(&mut service));
    assert_eq!(tpm.random(&mut [0; 4]), Err(TpmError));
    // A slot past the link's.
    assert_eq!(tpm.state(8), Err(TpmError));
    assert_eq!(tpm.unseal(u32::MAX), Err(TpmError));
    // A secret past the TPM's bound is never sent.
    let asked = service.asked.len();
    let mut tpm = LinkTpm::new(Wire(&mut service));
    assert_eq!(tpm.seal(0, &[7; SECRET_MOST + 1]), Err(TpmError));
    assert_eq!(service.asked.len(), asked);
    // An empty slot's unseal.
    let mut tpm = LinkTpm::new(Wire(&mut service));
    assert_eq!(tpm.state(0), Ok(SlotState::Empty));
    assert_eq!(tpm.unseal(0), Err(TpmError));
    assert_eq!(tpm.last, Some(Status::Empty));
}

#[test]
fn an_update_key_and_an_approval_go_with_the_seal_and_the_unseal() {
    let key = [0x5a_u8; ferrix_tpmlink::KEY_BYTES];
    let mut approval = [0x11_u8; ferrix_tpmlink::APPROVAL_BYTES];
    approval[..8].copy_from_slice(APPROVAL_MAGIC);
    let mut key_file = KEY_MAGIC.to_vec();
    key_file.extend_from_slice(&key);
    let config: &[u8] = b"[ferrgate]";
    let (found_key, found_approval) =
        update_files([config, key_file.as_slice(), approval.as_slice()]);
    assert_eq!(found_key, Some(key));
    assert_eq!(found_approval, Some(approval));
    assert_eq!(update_files([config]), (None, None));

    let mut service = Service::default();
    let mut tpm = LinkTpm::new(Wire(&mut service));
    tpm.update_key = found_key;
    tpm.approval = found_approval;
    tpm.seal(0, &[9; 32]).unwrap();
    let _ = tpm.unseal(0);
    let seal = &service.asked[0];
    assert_eq!(seal[0], 3);
    assert_eq!(
        seal[4] & ferrix_tpmlink::FLAG_UPDATE_KEY,
        ferrix_tpmlink::FLAG_UPDATE_KEY
    );
    assert_eq!(&seal[8..8 + ferrix_tpmlink::KEY_BYTES], &key[..]);
    let unseal = &service.asked[1];
    assert_eq!(unseal[0], 2);
    assert_eq!(&unseal[8..], &approval[..]);
}

#[test]
fn the_tpm_end_is_named_for_its_slot() {
    assert_eq!(link_name(0), "tpm0");
    assert_eq!(link_name(7), "tpm7");
    assert_eq!(STATE_PCRS, 3);
}

#[test]
fn hex_is_lowercase_pairs() {
    assert_eq!(hex(&[0x00, 0xab, 0x7f]), "00ab7f");
}
