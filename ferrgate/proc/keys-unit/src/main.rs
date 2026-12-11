//! `fg-keys` (`docs/PROCESSES.md` §4.1, `docs/TLS.md` §5): ferrgate's key
//! holder, a unit of the service. Its key is sealed in the platform's TPM
//! through its `tpm<slot>` link (Ferrix's `TPM-SEALED-KEYS.md`): generated
//! and sealed on the first start, when the slot is empty, and unsealed on
//! every start after. It holds the `to` end of `fg-tls`'s `keys` link and
//! answers each request on it, one at a time, with `ferrgate-keys`'s
//! protocol: transcript hashes in, signatures out, never a key.
//!
//! The names its certificate request carries are the plan's first
//! certificate's hosts (the configuration handed first, as `fg-tls` reads
//! it), and its chain is the public file handed after it. Until that chain's
//! leaf carries the key it serves nothing: every request is answered
//! `NotReady`, the request is on the debug log for the operator to take to
//! a CA, and a line says every few seconds what it waits for. It never ends
//! by itself: a unit's end ends the whole service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_keys_unit::{Link, LinkTpm, Origin, hex, link_name, start, update_files};
use ferrgate_unit::{Unit, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};
use ferrix_rt::native::lift_calls;
use ferrix_tpmlink::{SLOTS, Status};

ferrix_rt::entry!(main);

/// The longest chain file read.
const MOST_CHAIN: usize = 65_536;
/// How long the TPM service has for one answer: a seal or an unseal loads
/// the TPM's primary key, which takes a real TPM a second or more.
const TPM_WAIT: u64 = 10_000_000_000;
/// How often the holder says what it waits for while it serves nothing.
const WAITING_SAID: u64 = 5_000_000_000;

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The `tpm` link's end: one request written, its answer waited for and
/// read.
#[derive(Debug)]
struct TpmEnd(Channel<Kernel>);

impl Link for TpmEnd {
    fn ask(&mut self, request: &[u8], answer: &mut [u8]) -> Option<usize> {
        self.0.write(request).ok()?;
        let deadline = now().saturating_add(TPM_WAIT);
        loop {
            match read(&self.0, answer) {
                Ok(Some((length, _))) => return Some(length),
                Ok(None) if now() < deadline => {
                    let _ = self.0.wait_one(
                        Signals::READABLE | Signals::PEER_CLOSED,
                        Deadline::At(deadline),
                    );
                }
                _ => return None,
            }
        }
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-keys: {why}");
            return 1;
        }
    };
    let generation = unit.generation;
    let Some(keys) = unit.end("keys") else {
        ferrix_rt::notice!("fg-keys: no `keys` link");
        return 2;
    };
    let mut links: Vec<(u8, Channel<Kernel>)> = (0..SLOTS)
        .filter_map(|slot| unit.end(&link_name(slot)).map(|end| (slot, end)))
        .collect();
    let (Some((slot, link)), true) = (links.pop(), links.is_empty()) else {
        ferrix_rt::notice!("fg-keys: not one `tpm` link: its key has no slot of its own");
        return 2;
    };
    let Some(plan) = ferrgate_unit::plan(&unit, "fg-keys") else {
        return 7;
    };
    let Some(certificate) = plan.certificates.first() else {
        ferrix_rt::notice!("fg-keys: the plan has no certificate to request");
        return 7;
    };
    let names: Vec<&str> = certificate.hosts.iter().map(String::as_str).collect();
    let chain = chain(&unit);
    // The operator's update key and this image's approval (Ferrix's NS-14), handed after the
    // configuration and the chain: told apart by their first bytes.
    let files: Vec<Vec<u8>> = unit
        .handed
        .iter()
        .skip(2)
        .filter_map(handed_bytes)
        .collect();
    let (update_key, approval) = update_files(files.iter().map(Vec::as_slice));
    let mut tpm = LinkTpm::new(TpmEnd(link));
    tpm.update_key = update_key;
    tpm.approval = approval;
    let started = start(&mut tpm, u32::from(slot), &RANDOM, &names, chain.as_deref());
    if let Some([pcr4, pcr7, pcr9]) = tpm.pcrs {
        ferrix_rt::notice!(
            "fg-keys start {generation}: TPM slot {slot}, this boot's PCR 4 {}, PCR 7 {}, PCR 9 {}",
            hex(&pcr4),
            hex(&pcr7),
            hex(&pcr9)
        );
    }
    ferrix_rt::notice!(
        "fg-keys start {generation}: slot {slot}'s epoch {}; an update key {}, an approval {}",
        tpm.epoch,
        if tpm.update_key.is_some() {
            "handed"
        } else {
            "not handed"
        },
        if tpm.approval.is_some() {
            "handed"
        } else {
            "not handed"
        }
    );
    let started = match started {
        Ok(started) => started,
        Err(error) => {
            if tpm.last == Some(Status::NotReleased) {
                ferrix_rt::notice!(
                    "fg-keys start {generation}: slot {slot} holds a key this boot's PCRs do not release: the measured boot changed; it is not replaced, the operator decides"
                );
            } else {
                ferrix_rt::notice!(
                    "fg-keys start {generation}: no key from slot {slot}: {error:?}, the TPM service's last answer {:?}",
                    tpm.last
                );
            }
            return 3;
        }
    };
    let fingerprint = hex(&started.fingerprint);
    let how = match started.origin {
        Origin::Generated => {
            ferrix_rt::notice!(
                "fg-keys start {generation}: slot {slot} was empty: a P-256 key generated from the TPM's and the kernel's random bytes and sealed in it, key sha256:{fingerprint}"
            );
            "generated and sealed at this start"
        }
        Origin::Unsealed => {
            ferrix_rt::notice!(
                "fg-keys start {generation}: slot {slot} held a sealed key: unsealed, key sha256:{fingerprint}"
            );
            "unsealed at this start"
        }
    };
    ferrix_rt::notice!(
        "fg-keys start {generation}: the key's certificate request for {}, for a CA:",
        names.join(", ")
    );
    for line in started.csr_pem.lines() {
        ferrix_rt::notice!("{line}");
    }
    if started.ready {
        ferrix_rt::notice!(
            "fg-keys start {generation}: the handed chain's leaf carries the key; serving fg-tls"
        );
    } else {
        ferrix_rt::notice!(
            "fg-keys start {generation}: no handed chain's leaf carries the key: fg-tls is answered NotReady until a chain for the request is handed"
        );
    }
    let (mut holder, client) = (started.holder, started.client);
    let mut request = vec![0_u8; 4096];
    let mut served: u64 = 0;
    let mut say_at = now();
    loop {
        if !started.ready && now() >= say_at {
            ferrix_rt::notice!(
                "fg-keys start {generation}: waiting for a chain whose leaf carries slot {slot}'s key, {how}, key sha256:{fingerprint}"
            );
            say_at = now().saturating_add(WAITING_SAID);
        }
        match read(&keys, &mut request) {
            Ok(Some((length, _))) => {
                let millis = now().checked_div(1_000_000).unwrap_or(0);
                let answer = holder.serve(client, millis, request.get(..length).unwrap_or(&[]));
                let _ = keys.write(&answer);
                served = served.saturating_add(1);
                if served == 1 {
                    ferrix_rt::notice!("fg-keys: first request from fg-tls answered");
                }
            }
            Ok(None) => {
                let until = if started.ready {
                    now().saturating_add(1_000_000_000)
                } else {
                    say_at
                };
                let _ = keys.wait_one(
                    Signals::READABLE | Signals::PEER_CLOSED,
                    Deadline::At(until),
                );
            }
            Err(why) => {
                ferrix_rt::notice!("fg-keys: {why}");
                return 4;
            }
        }
    }
}

/// A handed file's bytes, at most [`MOST_CHAIN`].
fn handed_bytes(file: &ferrix_rt::native::vmo::Vmo<Kernel>) -> Option<Vec<u8>> {
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(0)
        .min(MOST_CHAIN);
    let mut bytes = vec![0_u8; size];
    file.read(&mut bytes, 0).ok()?;
    Some(bytes)
}

/// The certificate chain's text: the public file handed second (after the
/// configuration), read as `fg-tls` reads it. `None` when none was handed or
/// it is not text: the holder then serves nothing.
fn chain(unit: &Unit) -> Option<String> {
    let Some(file) = unit.handed.get(1) else {
        ferrix_rt::notice!("fg-keys: no certificate chain was handed to it");
        return None;
    };
    let size = file
        .size()
        .ok()
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or(0)
        .min(MOST_CHAIN);
    let mut bytes = vec![0_u8; size];
    file.read(&mut bytes, 0).ok()?;
    let end = bytes
        .iter()
        .rposition(|&byte| byte != 0)
        .map_or(0, |last| last.saturating_add(1));
    let text = core::str::from_utf8(bytes.get(..end).unwrap_or(&[])).ok()?;
    Some(String::from(text))
}
