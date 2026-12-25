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
use alloc::vec::Vec;

use ferrgate_fgconf::plan::{Certificate, Plan};
use ferrgate_heap as _;
use ferrgate_keyproto::KeyChannel;
use ferrgate_latest::What;
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_stage::{Child, Out, Rings, Side};
use ferrgate_tls::{SetupError, Site, Versions, sessions::resuming};
use ferrgate_tls_unit::{
    TlsStage,
    identity::{KernelClock, Keys, RANDOM, Uptime, chain, parsed},
};
use ferrgate_unit::{ASK_EVERY, ASK_MUTE, Bell, Unit, join, newer, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;
use rustls::ServerConfig;
use rustls::pki_types::CertificateDer;

ferrix_rt::entry!(main);

/// The leaf key's id at `fg-keys`.
const KEY: ferrgate_keyproto::KeyId = 1;
/// The rings' capacity.
const RING: usize = 65_536;
/// The longest sleep with nothing to do: the bell wakes it before.
const CEILING: u64 = 1_000_000_000;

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
    let keys = Arc::new(Keys(keys));
    let configs = match configure(&plan, certificate, chain, &keys) {
        Ok(configs) => configs,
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
        TlsStage::new(configs, plan.timeouts.handshake_ms).paced(plan.limits.handshakes),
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
    let mut facts = unit.facts();
    let mut settled = [0_u64; 6];
    // The chain in use, by its version, and when to ask for a newer one.
    let (mut chained, mut ask_at) = (0_u64, 0_u64);
    loop {
        if now() >= ask_at {
            ask_at = now().saturating_add(ASK_EVERY);
            let asked = newer(&keys.0, What::Chain, chained);
            if asked.is_err() {
                ask_at = now().saturating_add(ASK_MUTE);
            }
            if let Ok(Some((version, text))) = asked {
                chained = version;
                let configs = parsed(&text)
                    .ok_or(SetupError::Empty)
                    .and_then(|chain| configure(&plan, certificate, chain, &keys));
                match configs {
                    Ok(configs) => {
                        child.stage_mut().renew(configs);
                        ferrix_rt::notice!("fg-tls: serves the chain of {version}");
                    }
                    Err(error) => {
                        ferrix_rt::notice!("fg-tls: the chain of {version} refused: {error:?}");
                    }
                }
            }
        }
        let mut moved = false;
        // Control first: an Accepted before its records, so the rings are looked
        // at before it.
        child.look(&rings);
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
        log(&mut child, &mut said, &mut settled);
        facts.tell(&settled);
        if !moved {
            // A peer that frees room in a full ring rings this bell too.
            bell.wait(&[&cipher, &plain], now().saturating_add(CEILING));
        }
    }
}

/// Each listener's TLS with `chain`. Every index in fg-net's plan is kept:
/// cleartext and QUIC entries have no TCP TLS configuration and cannot accept a
/// TLS handoff.
fn configure(
    plan: &Plan,
    certificate: &Certificate,
    chain: Vec<Vec<u8>>,
    keys: &Arc<Keys>,
) -> Result<Vec<Option<Arc<ServerConfig>>>, SetupError> {
    let mut site = Site {
        names: certificate.hosts.clone(),
        chain: chain.into_iter().map(CertificateDer::from).collect(),
        key: KEY,
        versions: Versions::HTTP1,
    };
    let provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
    let sessions = usize::try_from(plan.limits.tls_sessions).unwrap_or(0);
    let mut configs = Vec::with_capacity(plan.listeners.len());
    for listener in &plan.listeners {
        if !listener.tls {
            configs.push(None);
            continue;
        }
        site.versions = Versions {
            http1: listener.protocols.http1,
            h2: listener.protocols.h2,
        };
        let keys: Arc<dyn KeyChannel> = Arc::<Keys>::clone(keys);
        let config =
            ferrgate_tls::server_config(provider.clone(), Arc::new(KernelClock), &site, keys)?;
        configs.push(Some(resuming(config, Arc::new(Uptime), sessions)));
    }
    Ok(configs)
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
fn log(child: &mut Child<TlsStage>, said: &mut u64, settled: &mut [u64; 6]) {
    let stage = child.stage_mut();
    // Handshakes done and failed; of those that failed, the ones whose client
    // knows no hybrid key exchange, and the ones the key holder gave no
    // signature for; the clients that came back to a session, and the
    // connections that came too often.
    let [done, refused, classical, unsigned, resumed, limited] = settled;
    *limited = stage.limited();
    let count = |some: usize| u64::try_from(some).unwrap_or(0);
    *done = done.saturating_add(count(stage.handshakes.len()));
    let back = stage.handshakes.iter().filter(|one| one.resumed).count();
    *resumed = resumed.saturating_add(count(back));
    *refused = refused.saturating_add(count(stage.refused.len()));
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
        if why.contains("NoKxGroupsInCommon") {
            *classical = classical.saturating_add(1);
        } else if why.contains("key holder") {
            *unsigned = unsigned.saturating_add(1);
        }
        *said = said.wrapping_add(1);
        if !said.wrapping_sub(1).is_multiple_of(64) {
            continue;
        }
        ferrix_rt::notice!("fg-tls: connection {connection} refused: {why}");
    }
}
