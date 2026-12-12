//! `fg-tls` (`docs/PROCESSES.md` §4.1, `docs/TLS.md`): a unit of the service
//! terminating TLS 1.3 between `fg-net` (its `cipher` link) and `fg-http`
//! (its `plain` link), by rustls on provider A with `X25519MLKEM768` alone,
//! its server key held by `fg-keys` (its `keys` link): only transcript hashes
//! cross to the key holder, and no private key is ever in this process. The
//! names are the plan's first certificate's hosts (the configuration
//! handed to it), and its chain is the public file handed after it.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_keyproto::{ChannelError, KeyChannel, MAX_RESPONSE};
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_stage::{Child, Out, Rings, Side};
use ferrgate_tls::{Site, Versions};
use ferrgate_tls_unit::{TlsStage, certificates};
use ferrgate_unit::{Bell, Unit, join, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};
use ferrix_rt::native::lift_calls;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The longest chain file read.
const MOST_CHAIN: usize = 65_536;
/// The leaf key's id at `fg-keys`.
const KEY: ferrgate_keyproto::KeyId = 1;
/// The rings' capacity.
const RING: usize = 65_536;
/// The longest sleep with nothing to do: the bell wakes it before.
const CEILING: u64 = 1_000_000_000;

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// No clock: TLS gets no time of day. Ferrix's wall clock (`CLOCK_READ` 1,
/// NATIVE-SERVICES.md §8, NS-11a) is untrusted and answers only the `Date`
/// header (ledger 12243 W8); before NS-11a this read was refused, so TLS has
/// always run without one. A trusted clock for TLS is ND-6's.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        None
    }
}

/// The key holder over the `keys` link: one request, one answer.
#[derive(Debug)]
struct Keys(Channel<Kernel>);

impl KeyChannel for Keys {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        self.0.write(request).map_err(|_| ChannelError)?;
        let deadline = now().saturating_add(10_000_000_000);
        let mut answer = vec![0_u8; MAX_RESPONSE];
        loop {
            match read(&self.0, &mut answer) {
                Ok(Some((length, _))) => {
                    answer.truncate(length);
                    return Ok(answer);
                }
                Ok(None) if now() < deadline => {
                    let _ = self.0.wait_one(
                        Signals::READABLE | Signals::PEER_CLOSED,
                        Deadline::At(deadline),
                    );
                }
                _ => return Err(ChannelError),
            }
        }
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-tls: {why}");
            return 1;
        }
    };
    let (Some(cipher), Some(plain), Some(keys)) =
        (unit.end("cipher"), unit.end("plain"), unit.end("keys"))
    else {
        ferrix_rt::notice!("fg-tls: no `cipher`, `plain` or `keys` link");
        return 2;
    };
    let Some(plan) = ferrgate_unit::plan(&unit, "fg-tls") else {
        return 7;
    };
    let Some(certificate) = plan.certificates.first() else {
        ferrix_rt::notice!("fg-tls: the plan has no certificate");
        return 7;
    };
    let Some(chain) = chain(&unit) else {
        return 7;
    };
    // One configuration serves every TLS listener, so they must offer the
    // same versions: a listener without h2 must not negotiate it.
    let mut offers = plan
        .listeners
        .iter()
        .filter(|listener| listener.tls)
        .map(|listener| Versions {
            http1: listener.protocols.http1,
            h2: listener.protocols.h2,
        });
    let versions = offers.next().unwrap_or(Versions::HTTP1);
    if offers.any(|other| other != versions) {
        ferrix_rt::notice!(
            "fg-tls: TLS listeners serving different protocols need a configuration each, which fg-tls does not have yet"
        );
        return 7;
    }
    let provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
    let site = Site {
        names: certificate.hosts.clone(),
        chain: chain.into_iter().map(CertificateDer::from).collect(),
        key: KEY,
        versions,
    };
    let config = match ferrgate_tls::server_config(
        provider,
        Arc::new(KernelClock),
        &site,
        Arc::new(Keys(keys)),
    ) {
        Ok(config) => config,
        Err(error) => {
            ferrix_rt::notice!("fg-tls: setup refused: {error:?}");
            return 3;
        }
    };
    let (network, application) = match (join(&cipher, RING), join(&plain, RING)) {
        (Ok(network), Ok(application)) => (network, application),
        _ => {
            ferrix_rt::notice!("fg-tls: rings not joined");
            return 4;
        }
    };
    let mut rings = Rings {
        network_in: network.incoming(),
        network_out: network.outgoing(),
        application_in: application.incoming(),
        application_out: application.outgoing(),
    };
    // The rings' reader and writer go to the child; their VMOs stay in
    // `network` and `application`, which live as long as the loop.
    let mut child = Child::new(
        TlsStage::new(config),
        Side::new(network.reader, network.writer),
        Side::new(application.reader, application.writer),
    );
    let _ = child.started();
    ferrix_rt::notice!(
        "fg-tls start {}: TLS 1.3 on provider A, X25519MLKEM768 only, its key at fg-keys; rings joined with fg-net and fg-http",
        unit.generation
    );
    let Ok(mut bell) = Bell::new(2) else {
        ferrix_rt::notice!("fg-tls: no bell");
        return 5;
    };
    let mut message = [0_u8; MOST];
    let mut said: u64 = 0;
    loop {
        let mut moved = false;
        // Control first: an Accepted before its records.
        while let Ok(Some((length, _))) = read(&cipher, &mut message) {
            moved = true;
            if let Ok(control) = decode(message.get(..length).unwrap_or(&[])) {
                let out = child.network_control(&control);
                tell(&cipher, &plain, &out);
            }
        }
        while let Ok(Some((length, _))) = read(&plain, &mut message) {
            moved = true;
            // fg-http's end of a connection comes as an end record, which
            // closes TLS first; only a reset is passed on at once.
            if let Ok(
                control @ Message::Close {
                    graceful: false, ..
                },
            ) = decode(message.get(..length).unwrap_or(&[]))
            {
                let out = child.application_control(&control);
                tell(&cipher, &plain, &out);
            }
        }
        // Handshakes past their deadline closed.
        let ticked = child.tick(now().checked_div(1_000_000).unwrap_or(0));
        tell(&cipher, &plain, &ticked);
        // A closed handshake's end record must reach fg-net now.
        moved |= !child.stage_mut().refused.is_empty();
        let out = child.read(&mut rings, 64);
        moved |= child.taken() > 0
            || !out.control_to_application.is_empty()
            || !out.control_to_network.is_empty();
        tell(&cipher, &plain, &out);
        child.flush(&mut rings);
        if moved || child.freed() {
            // Records may be in either ring, or room freed in one: ring both
            // peers' bells.
            ring(&cipher);
            ring(&plain);
        }
        log(&mut child, &mut said);
        if !moved {
            // A peer that frees room in a full ring rings this bell too.
            bell.wait(&[&cipher, &plain], now().saturating_add(CEILING));
        }
    }
}

/// Send a turn's control messages, each to its side.
fn tell(cipher: &Channel<Kernel>, plain: &Channel<Kernel>, out: &Out) {
    let mut bytes = [0_u8; MOST];
    for (link, messages) in [
        (cipher, &out.control_to_network),
        (plain, &out.control_to_application),
    ] {
        for message in messages {
            if let Ok(length) = encode(message, &mut bytes) {
                let _ = link.write(bytes.get(..length).unwrap_or(&[]));
            }
        }
    }
}

/// Say what the stage's handshakes settled.
fn log(child: &mut Child<TlsStage>, said: &mut u64) {
    let stage = child.stage_mut();
    for handshake in stage.handshakes.drain(..) {
        // The first, then one in 64: the debug log refuses a process that
        // writes too fast.
        *said = said.wrapping_add(1);
        if !said.wrapping_sub(1).is_multiple_of(64) {
            continue;
        }
        ferrix_rt::notice!(
            "fg-tls: connection {} TLS 1.3 {} {} {} {}",
            handshake.connection,
            handshake.group,
            handshake.suite,
            handshake.name,
            handshake.alpn
        );
    }
    for (connection, why) in stage.refused.drain(..) {
        *said = said.wrapping_add(1);
        if !said.wrapping_sub(1).is_multiple_of(64) {
            continue;
        }
        ferrix_rt::notice!("fg-tls: connection {connection} refused: {why}");
    }
}

/// The certificate chain: the public file handed second (after the
/// configuration), leaf first. A public file has no digest in the row:
/// what it holds is checked against the key by the handshake's peer.
fn chain(unit: &Unit) -> Option<Vec<Vec<u8>>> {
    let Some(file) = unit.handed.get(1) else {
        ferrix_rt::notice!("fg-tls: no certificate chain was handed to it");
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
    let chain = certificates(text);
    if chain.is_empty() {
        ferrix_rt::notice!("fg-tls: the handed chain holds no certificate");
        return None;
    }
    Some(chain)
}
