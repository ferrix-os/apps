//! Signer-only protocol. All fields are fixed width. No generic MAC operation.
use alloc::{vec, vec::Vec};
use ferrgate_provider_a::PROVIDER;

use super::{ACME, ACTIVATE, BOOT, METRICS};

fn mac(key: &[u8], domain: &[u8], first: &[u8], second: &[u8]) -> Option<[u8; 32]> {
    if key.len() != 32 {
        return None;
    }
    let mut tag = [0; 32];
    PROVIDER
        .hmac_sha256
        .mac(key, &[domain, first, b"\n", second], &mut tag);
    Some(tag)
}

fn hex(public: &[u8; 32]) -> [u8; 64] {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut out = [0; 64];
    for (pair, b) in out.chunks_exact_mut(2).zip(public) {
        pair[0] = DIGITS[usize::from(b >> 4)];
        pair[1] = DIGITS[usize::from(b & 15)];
    }
    out
}

fn valid(tag: &[u8; 32], proof: &[u8]) -> bool {
    let mismatch = hex(tag)
        .iter()
        .zip(proof)
        .fold(0u8, |d, (a, b)| d | (a ^ b));
    proof.len() == 64 && core::hint::black_box(mismatch) == 0
}

// This is the only path into HPKE. Bind the proof to our own ephemeral recipient.
pub(super) fn authorized(frame: &[u8], public: &[u8; 32]) -> Option<[u8; 96]> {
    if frame.len() != 257 || frame[0] != b'A' {
        return None;
    }
    let (ct, proof) = frame[1..].split_at(192);
    let tag = mac(ACTIVATE, b"ferrix-activate-v1\n", &hex(public), ct)?;
    if !valid(&tag, proof) {
        return None;
    }
    let mut packet = [0; 96];
    for (dst, pair) in packet.iter_mut().zip(ct.chunks_exact(2)) {
        *dst = u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(packet)
}

pub(super) fn reply(frame: &[u8], public: Option<&[u8; 32]>) -> Option<Vec<u8>> {
    let (&op, data) = frame.split_first()?;
    match op {
        b'B' if data.len() == 32 && data.iter().all(u8::is_ascii_hexdigit) => {
            Some(mac(BOOT, b"ferrix-boot-v1\n", data, &hex(public?))?.to_vec())
        }
        // HMAC over the raw digest keeps IPC independent of sample size.
        b'M' if data.len() == 64 && data[..32].iter().all(u8::is_ascii_hexdigit) => {
            Some(mac(METRICS, b"ferrix-stats-v2\n", &data[..32], &data[32..])?.to_vec())
        }
        b'C' if data.len() == 117 => {
            let (token, rest) = data.split_at(43);
            let (until, proof) = rest.split_at(10);
            let tag = mac(ACME, b"ferrix-acme-v1\n", token, until)?;
            Some(vec![u8::from(valid(&tag, proof))])
        }
        _ => None,
    }
}
