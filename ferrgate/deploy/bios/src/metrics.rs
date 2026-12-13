//! Public counters only. A fresh edge nonce authenticates a sample across HTTP.
use alloc::{format, string::String};
use core::fmt::Write;
use ferrgate_bundle::Bundle;
use ferrgate_files::{Fetch, Fetched, Files, quoted_etag};
use ferrix_sha256::{Sha256, digest};

pub use crate::counters::Counters;
pub struct Public<'a> {
    pub bundle: Bundle<'a>,
    pub counters: Counters,
    pub challenge: Challenge,
    pub activation: Activation,
}

// RFC 2104, fixed-size random 256-bit key. Only the edge verifies the tag.
fn tag(key: &[u8; 32], nonce: &str, body: &str) -> String {
    mac(key, b"ferrix-stats-v1\n", nonce, body)
}
fn mac(key: &[u8; 32], domain: &[u8], nonce: &str, body: &str) -> String {
    let mut inner = Sha256::new();
    let mut outer = Sha256::new();
    for (state, pad) in [(&mut inner, 0x36), (&mut outer, 0x5c)] {
        let mut block = [pad; 64];
        for (byte, k) in block.iter_mut().zip(key) {
            *byte ^= k;
        }
        state.update(&block);
    }
    inner.update(domain);
    inner.update(nonce.as_bytes());
    inner.update(b"\n");
    inner.update(body.as_bytes());
    outer.update(&inner.finish());
    let mut hex = String::with_capacity(64);
    for b in outer.finish() {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

impl Files for Public<'_> {
    fn fetch(&self, f: &Fetch<'_>) -> Fetched {
        if let Some(first) = f.segments.first() {
            if first == "acme-ticket" || first == ".well-known" {
                return self.challenge.answer(f).unwrap_or(Fetched::NotFound);
            }
        }
        if matches!(
            f.segments.first().map(|x| x.as_str()),
            Some("activate" | "boot")
        ) {
            return self.activation.fetch(f).unwrap_or(Fetched::NotFound);
        }
        let nonce = match f.segments {
            [one] if one == "metrics.json" && !f.directory => None,
            [one, n]
                if one == "sample"
                    && !f.directory
                    && n.len() == 32
                    && n.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                Some(n)
            }
            _ => return self.bundle.fetch(f),
        };
        let Some(body) = self.counters.render(super::now() / 1_000_000) else {
            return Fetched::Unavailable;
        };
        let (content_type, contents) = if let Some(n) = nonce {
            let key = include_bytes!(concat!(env!("OUT_DIR"), "/metrics.key"));
            let Ok(key) = <&[u8; 32]>::try_from(&key[..]) else {
                return Fetched::NotFound;
            };
            (
                "text/plain",
                format!("{}\n{body}", tag(key, n, &body)).into_bytes(),
            )
        } else {
            ("application/json", body.into_bytes())
        };
        let mut hash = [0; 16];
        hash.copy_from_slice(&digest(&contents)[..16]);
        Fetched::Found {
            content_type: content_type.into(),
            etag: quoted_etag(&hash),
            contents,
        }
    }
}

// Certbot prepares one short-lived, account-bound proof. No private TLS or
// ACME key crosses the wire. Repeating the same ticket cannot extend it.
#[derive(Default)]
pub struct Challenge(core::cell::Cell<Option<([u8; 43], u64)>>);
fn token_ok(s: &str) -> bool {
    s.len() == 43
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}
impl Challenge {
    fn answer(&self, f: &Fetch<'_>) -> Option<Fetched> {
        if f.directory {
            return None;
        }
        let account = include_str!(concat!(env!("OUT_DIR"), "/account.txt"));
        if !token_ok(account) {
            return None;
        }
        let time = ferrix_rt::native::lift_calls::clock_read(ferrix_rt::Kernel, 1).ok()?;
        let body = match f.segments {
            [start, token, until, proof]
                if start == "acme-ticket"
                    && token_ok(token)
                    && until.len() == 10
                    && proof.len() == 64 =>
            {
                let expiry = until.parse::<u64>().ok()?;
                if expiry <= time || expiry > time.saturating_add(900) {
                    return None;
                }
                let key = include_bytes!(concat!(env!("OUT_DIR"), "/metrics.key"));
                let expected = mac(
                    <&[u8; 32]>::try_from(&key[..]).ok()?,
                    b"ferrix-acme-v1\n",
                    token,
                    until,
                );
                let mut mismatch = 0u8;
                for (a, b) in expected.bytes().zip(proof.bytes()) {
                    mismatch |= a ^ b;
                }
                if core::hint::black_box(mismatch) != 0 {
                    return None;
                }
                self.0
                    .set(Some((token.as_bytes().try_into().ok()?, expiry)));
                String::from("ready")
            }
            [prefix, mode, token]
                if prefix == ".well-known" && mode == "acme-challenge" && token_ok(token) =>
            {
                let (allowed, expiry) = self.0.get()?;
                if time >= expiry || allowed != token.as_bytes() {
                    return None;
                }
                format!("{token}.{account}")
            }
            _ => return None,
        };
        let mut hash = [0; 16];
        hash.copy_from_slice(&digest(body.as_bytes())[..16]);
        Some(Fetched::Found {
            content_type: "application/octet-stream".into(),
            etag: quoted_etag(&hash),
            contents: body.into_bytes(),
        })
    }
}
pub struct Activation {
    pub keys: alloc::sync::Arc<dyn ferrgate_keyproto::KeyChannel>,
    pub ready: core::cell::Cell<bool>,
    pub public: String,
}
impl Activation {
    fn fetch(&self, f: &Fetch<'_>) -> Option<Fetched> {
        if self.ready.get() || f.directory {
            return None;
        }
        let key = include_bytes!(concat!(env!("OUT_DIR"), "/metrics.key"));
        let key = <&[u8; 32]>::try_from(&key[..]).ok()?;
        let body = match f.segments {
            [p, n] if p == "boot" && n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()) => {
                format!(
                    "{}\n{}",
                    mac(key, b"ferrix-boot-v1\n", n, &self.public),
                    self.public
                )
            }
            [p, ct, proof]
                if p == "activate"
                    && ct.len() == 192
                    && ct.bytes().all(|b| b.is_ascii_hexdigit())
                    && proof.len() == 64 =>
            {
                let expected = mac(key, b"ferrix-activate-v1\n", &self.public, ct);
                let mismatch = expected
                    .bytes()
                    .zip(proof.bytes())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b));
                if core::hint::black_box(mismatch) != 0 {
                    return None;
                }
                let mut packet = [0; 96];
                for (dst, s) in packet.iter_mut().zip(ct.as_bytes().chunks_exact(2)) {
                    *dst = u8::from_str_radix(core::str::from_utf8(s).ok()?, 16).ok()?;
                }
                if self.keys.call(&packet).ok()?.as_slice() != [1] {
                    return None;
                }
                self.ready.set(true);
                String::from("accepted")
            }
            _ => return None,
        };
        let mut hash = [0; 16];
        hash.copy_from_slice(&digest(body.as_bytes())[..16]);
        Some(Fetched::Found {
            content_type: "text/plain".into(),
            etag: quoted_etag(&hash),
            contents: body.into_bytes(),
        })
    }
}
