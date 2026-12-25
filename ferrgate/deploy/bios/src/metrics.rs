//! Public counters only. A fresh edge nonce authenticates a sample across HTTP.
use alloc::{format, string::String};
use ferrgate_bundle::Bundle;
use ferrgate_files::{Fetch, Fetched, Files, quoted_etag};
use ferrix_sha256::digest;

pub use crate::counters::Counters;
pub struct Public<'a> {
    pub bundle: Bundle<'a>,
    pub counters: Counters,
    pub challenge: Challenge,
    pub activation: Activation,
    /// Samples served, part of each sample's entity tag.
    pub samples: core::cell::Cell<u64>,
}

// IPC carries public inputs and proofs only. Never accept a short/error reply as a tag.
fn request(
    keys: &dyn ferrgate_keyproto::KeyChannel,
    op: u8,
    fields: &[&[u8]],
) -> Option<alloc::vec::Vec<u8>> {
    let mut frame = alloc::vec![op];
    for field in fields {
        frame.extend_from_slice(field);
    }
    keys.call(&frame).ok()
}

impl Files for Public<'_> {
    fn fetch(&self, f: &Fetch<'_>) -> Fetched {
        if let Some(first) = f.segments.first() {
            if first == "acme-ticket" || first == ".well-known" {
                return self
                    .challenge
                    .answer(f, self.activation.keys.as_ref())
                    .unwrap_or(Fetched::NotFound);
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
            let Some(tag) = request(
                self.activation.keys.as_ref(),
                b'M',
                &[n.as_bytes(), &digest(body.as_bytes())],
            )
            .filter(|t| t.len() == 32) else {
                return Fetched::Unavailable;
            };
            (
                "text/plain",
                format!("{}\n{body}", super::hex(&tag)).into_bytes(),
            )
        } else {
            ("application/json", body.into_bytes())
        };
        // Live numbers never repeat, so the tag only has to be new each time. Hashing the
        // page cost a slow processor an eighth of the request.
        let count = self.samples.get().wrapping_add(1);
        self.samples.set(count);
        let mut tag = [0; 16];
        let (time, serial) = tag.split_at_mut(8);
        time.copy_from_slice(&super::now().to_le_bytes());
        serial.copy_from_slice(&count.to_le_bytes());
        Fetched::Found {
            encoding: ferrgate_files::Encoding::Plain,
            content_type: content_type.into(),
            etag: quoted_etag(&tag),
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
    fn answer(&self, f: &Fetch<'_>, keys: &dyn ferrgate_keyproto::KeyChannel) -> Option<Fetched> {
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
                if request(
                    keys,
                    b'C',
                    &[token.as_bytes(), until.as_bytes(), proof.as_bytes()],
                )?
                .as_slice()
                    != [1]
                {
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
            encoding: ferrgate_files::Encoding::Plain,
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
        let body = match f.segments {
            [p, n] if p == "boot" && n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()) => {
                let tag = request(self.keys.as_ref(), b'B', &[n.as_bytes()])?;
                if tag.len() != 32 {
                    return None;
                }
                format!("{}\n{}", super::hex(&tag), self.public)
            }
            [p, ct, proof]
                if p == "activate"
                    && ct.len() == 192
                    && ct.bytes().all(|b| b.is_ascii_hexdigit())
                    && proof.len() == 64 =>
            {
                if request(self.keys.as_ref(), b'A', &[ct.as_bytes(), proof.as_bytes()])?.as_slice()
                    != [1]
                {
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
            encoding: ferrgate_files::Encoding::Plain,
            content_type: "text/plain".into(),
            etag: quoted_etag(&hash),
            contents: body.into_bytes(),
        })
    }
}
