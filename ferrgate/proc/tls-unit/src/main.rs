//! `fg-tls` (`docs/PROCESSES.md` §4.1, `docs/TLS.md`): a unit of the service
//! terminating TLS 1.3 between `fg-net` (its `cipher` link) and `fg-http`
//! (its `plain` link), by rustls on provider A with `X25519MLKEM768` alone,
//! its server key held by `fg-keys` (its `keys` link): only transcript hashes
//! cross to the key holder, and no private key is ever in this process. The
//! chain is the test chain (`proc/tls/tests/data`) until a deployment's
//! comes in a handed data image (Ferrix's NS-5a).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_heap as _;
use ferrgate_keyproto::{ChannelError, KeyChannel, MAX_RESPONSE};
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_stage::{Child, Out, Rings, Side};
use ferrgate_tls::Site;
use ferrgate_tls_unit::{TlsStage, pem};
use ferrgate_unit::{Unit, join, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};
use ferrix_rt::native::lift_calls;
use rustls::pki_types::{CertificateDer, UnixTime};
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The test chain's leaf, for `ferrgate.test` and `*.sites.test`.
const LEAF: &str = include_str!("../../tls/tests/data/leaf.pem");
/// The test CA.
const CA: &str = include_str!("../../tls/tests/data/ca.pem");
/// The leaf key's id at `fg-keys`.
const KEY: ferrgate_keyproto::KeyId = 1;
/// The rings' capacity.
const RING: usize = 65_536;
/// The longest idle wait.
const IDLE: u64 = 10_000_000;

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

static RANDOM: KernelRandom = KernelRandom;

/// The realtime clock.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        let nanos = lift_calls::clock_read(Kernel, 1).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(nanos)))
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
    let provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
    let site = Site {
        names: vec!["ferrgate.test".into(), "*.sites.test".into()],
        chain: vec![
            CertificateDer::from(pem(LEAF)),
            CertificateDer::from(pem(CA)),
        ],
        key: KEY,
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
    let mut message = [0_u8; MOST];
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
        let out = child.read(&mut rings, 64);
        moved |= !out.control_to_application.is_empty() || !out.control_to_network.is_empty();
        tell(&cipher, &plain, &out);
        child.flush(&mut rings);
        log(&mut child);
        if !moved {
            let _ = cipher.wait_one(Signals::READABLE, Deadline::At(now().saturating_add(IDLE)));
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
fn log(child: &mut Child<TlsStage>) {
    let stage = child.stage_mut();
    for handshake in stage.handshakes.drain(..) {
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
        ferrix_rt::notice!("fg-tls: connection {connection} refused: {why}");
    }
}
