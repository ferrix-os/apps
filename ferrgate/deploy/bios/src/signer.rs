//! Single-boot TLS key holder. The TLS scalar is RAM-only. Protect this image as secret.
//! No NIC, clock setting, filesystem, console or other process handles.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]
extern crate alloc;
mod auth;
use alloc::{boxed::Box, vec};
use ferrgate_crypto::Random;
use ferrgate_heap as _;
use ferrgate_keys::{
    Grant, HeldKey, Holder, Purpose,
    backend::{KeyBackend, SoftwareP384},
};
use ferrgate_provider_a::{PROVIDER as P, self_test};
use ferrgate_tls_unit::identity::RANDOM;
use ferrix_native_abi::handle::Handle;
use ferrix_rt::{
    Kernel,
    native::{
        Signals,
        channel::{Channel, ReadError},
        error::Error,
        handle::{Deadline, Object, OwnedHandle},
        lift_calls,
    },
};
use zeroize::Zeroizing as Z;

ferrix_rt::entry!(main);

const METRICS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/metrics.key"));
const BOOT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/boot.key"));
const ACTIVATE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/activate.key"));
const ACME: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/acme.key"));

const KEM: &[u8] = b"KEM\x00\x20";
const HPKE: &[u8] = b"HPKE\x00\x20\x00\x01\x00\x03";
const INFO: &[u8] = b"live.ferrix-os.org/tls/v1";

// RFC 9180 Base mode, X25519/HKDF-SHA256/ChaCha20Poly1305. One message,
// sequence zero. These expansions never need more than one SHA-256 block.
fn extract(suite: &[u8], salt: &[u8], label: &[u8], ikm: &[u8]) -> Z<[u8; 32]> {
    let mut out = Z::new([0; 32]);
    P.hmac_sha256
        .mac(salt, &[b"HPKE-v1", suite, label, ikm], &mut *out);
    out
}
fn expand(suite: &[u8], prk: &[u8], label: &[u8], context: &[u8], len: u8) -> Z<[u8; 32]> {
    let mut out = Z::new([0; 32]);
    P.hmac_sha256.mac(
        prk,
        &[&[0, len], b"HPKE-v1", suite, label, context, &[1]],
        &mut *out,
    );
    out
}
fn unwrap_key(secret: &[u8; 32], public: &[u8; 32], packet: &[u8; 96]) -> Option<SoftwareP384> {
    let enc = <&[u8; 32]>::try_from(&packet[..32]).ok()?;
    let dh = Z::new(P.x25519.agree(secret, enc).ok()?);
    let prk = extract(KEM, &[], b"eae_prk", &*dh);
    let mut ctx = [0; 64];
    ctx[..32].copy_from_slice(enc);
    ctx[32..].copy_from_slice(public);
    let shared = expand(KEM, &*prk, b"shared_secret", &ctx, 32);
    let mut context = [0; 65];
    context[1..33].copy_from_slice(&*extract(HPKE, &[], b"psk_id_hash", &[]));
    context[33..].copy_from_slice(&*extract(HPKE, &[], b"info_hash", INFO));
    let sec = extract(HPKE, &*shared, b"secret", &[]);
    let key = expand(HPKE, &*sec, b"key", &context, 32);
    let iv = expand(HPKE, &*sec, b"base_nonce", &context, 12);
    let mut data = Z::new(packet[32..].to_vec());
    let len = P
        .chacha20_poly1305
        .open(&*key, iv[..12].try_into().ok()?, &[], &mut data)
        .ok()?;
    let signing = SoftwareP384::from_scalar(data.get(..len)?.try_into().ok()?).ok()?;
    (signing.spki() == include_bytes!(concat!(env!("OUT_DIR"), "/spki.der"))).then_some(signing)
}
// A detached web process must never carry an outstanding reply into
// its successor. The grant, rate budget and key live across detachments.
fn attach(control: &Channel<Kernel>) -> Option<Channel<Kernel>> {
    let mut tag = [0; 8];
    let mut h = [Handle::INVALID];
    loop {
        match control.read(&mut tag, &mut h) {
            Ok(msg) if msg.bytes == 8 && msg.handles == 1 && &tag == b"FX-PEER1" => {
                return Some(Channel::from_owned(OwnedHandle::from_raw(Kernel, h[0])));
            }
            Err(ReadError::Failed(Error::ShouldWait)) => {
                control
                    .wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::Never)
                    .ok()?;
            }
            _ => return None,
        }
    }
}
fn read(link: &Channel<Kernel>, buf: &mut [u8]) -> Option<usize> {
    loop {
        match link.read(buf, &mut []) {
            Ok(m) => return Some(m.bytes),
            Err(ReadError::Failed(Error::ShouldWait)) => {
                link.wait_one(Signals::READABLE | Signals::PEER_CLOSED, Deadline::Never)
                    .ok()?;
            }
            _ => return None,
        }
    }
}
fn now() -> u64 {
    lift_calls::clock_read(Kernel, 0).unwrap_or_default() / 1_000_000
}
fn main(boot: ferrix_rt::Bootstrap) -> i32 {
    let Some(control) = boot else { return 1 };
    if self_test(&P).is_err() {
        return 2;
    }
    let mut secret = Z::new([0; 32]);
    if RANDOM.fill(&mut *secret).is_err() {
        return 3;
    }
    let public = P.x25519.public(&secret);
    let mut packet = [0; 257];
    let Some(mut link) = attach(&control) else {
        return 4;
    };
    let key = loop {
        let Some(n) = read(&link, &mut packet) else {
            let Some(next) = attach(&control) else {
                return 4;
            };
            link = next;
            continue;
        };
        if n == 1 && packet[0] == 0 {
            let _ = link.write(&public);
            continue;
        }
        if let Some(reply) = auth::reply(&packet[..n], Some(&public)) {
            let _ = link.write(&reply);
            continue;
        }
        if let Some(ciphertext) = auth::authorized(&packet[..n], &public)
            && let Some(key) = unwrap_key(&secret, &public, &ciphertext)
        {
            break key;
        }
        let _ = link.write(&[0]);
    };
    drop(secret);
    let purpose = Purpose::Tls13Server;
    let Ok(mut holder) = Holder::new(
        vec![HeldKey {
            id: 1,
            purpose,
            backend: Box::new(key),
        }],
        &RANDOM,
    ) else {
        return 7;
    };
    let client = holder.open(
        Grant {
            keys: vec![(1, purpose)],
            per_second: 16,
            burst: 12,
        },
        now(),
    );
    let _ = link.write(&[1]);
    loop {
        while let Some(n) = read(&link, &mut packet) {
            let result = if n == 1 && packet[0] == 0 {
                // A fresh worker learns only whether the signer is active.
                link.write(&[1])
            } else if let Some(reply) = auth::reply(&packet[..n], None) {
                link.write(&reply)
            } else {
                link.write(&holder.serve(client, now(), &packet[..n]))
            };
            if result.is_err() {
                break;
            }
        }
        let Some(next) = attach(&control) else {
            return 10;
        };
        link = next;
    }
}
