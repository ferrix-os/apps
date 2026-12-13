//! Automatic bootstrap over the same outbound TCP pipe. No log frames
//! are accepted or emitted until a separate mTLS handshake succeeds.
use crate::{
    Wire, clock, identity, random,
    session::{Session, send},
};
use alloc::{sync::Arc, vec::Vec};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use ferrix_native_abi::signals::Signals;
use ferrix_rt::native::handle::{Deadline, Object};
type Config = Arc<rustls::ClientConfig>;

#[cfg(lode_auto)]
const KEYS: &[u8; 64] = include_bytes!(concat!(env!("OUT_DIR"), "/authority"));
#[cfg(not(lode_auto))]
const KEYS: &[u8; 64] = &[0; 64];

pub struct Enrollment {
    pub id: u32,
    pub deadline: u64,
    msg: [u8; 144],
    stamp: Vec<u8>,
    key: SigningKey,
    anchor: Option<(u64, u64)>,
    pub tls: Option<Session>,
    pub pending: Option<Config>,
}
impl Enrollment {
    pub fn start(w: &Wire, id: u32, t: u64) -> Option<Self> {
        let mut msg = [0; 144];
        msg[..8].copy_from_slice(b"FX-TIME1");
        random::fill(&mut msg[8..40]).ok()?;
        let mut seed = zeroize::Zeroizing::new([0; 32]);
        random::fill(seed.as_mut()).ok()?;
        let key = SigningKey::from_bytes(&seed);
        msg[112..].copy_from_slice(key.verifying_key().as_bytes());
        send(w, id, 2, &msg[..40])?;
        Some(Self {
            id,
            deadline: t + 9000,
            msg,
            stamp: Vec::new(),
            key,
            anchor: None,
            tls: None,
            pending: None,
        })
    }
    pub fn input(&mut self, bytes: &[u8], t: u64) -> Option<()> {
        if let Some(s) = self.tls.as_mut() {
            return s.input(bytes);
        }
        self.stamp.extend_from_slice(bytes);
        if self.stamp.len() < 104 {
            return Some(());
        }
        if self.stamp.len() != 104 || t >= self.deadline {
            return None;
        }
        self.msg[40..80].copy_from_slice(&self.stamp[..40]);
        VerifyingKey::from_bytes(KEYS[..32].try_into().ok()?)
            .ok()?
            .verify_strict(
                &self.msg[..80],
                &Signature::from_slice(&self.stamp[40..]).ok()?,
            )
            .ok()?;
        let issued = u64::from_be_bytes(self.msg[40..48].try_into().ok()?);
        self.anchor = Some((issued, clock()));
        let mut session = Session::start(self.id, identity::config(None, self.anchor)?, t)?;
        session.enrolling = true;
        self.tls = Some(session);
        Some(())
    }
    pub fn drive(&mut self, w: &Wire, t: u64, device: &Wire) -> Option<Option<Config>> {
        if t >= self.deadline {
            return None;
        }
        let Some(s) = self.tls.as_mut() else {
            return Some(None);
        };
        s.drive(w, t, &Default::default())?;
        if !s.proved && s.request.len() == 32 {
            // Server challenge over authenticated TLS. Unbuffered
            // rustls doesn't expose a local exporter for comparison.
            self.msg[80..112].copy_from_slice(&s.request);
            device.write(&self.msg[8..]).ok()?;
            let mut proof = [0; 96];
            let until = clock().saturating_add(250_000_000);
            loop {
                device
                    .wait_one(
                        Signals::READABLE | Signals::PEER_CLOSED,
                        Deadline::At(until),
                    )
                    .ok()?;
                if clock() >= until || device.read(&mut proof, &mut []).ok()?.bytes != 96 {
                    return None;
                }
                if proof[..32] == self.msg[8..40] {
                    break;
                }
            }
            self.msg[..8].copy_from_slice(b"FX-LEAF1");
            s.plain.extend_from_slice(&self.msg[112..]);
            s.plain.extend_from_slice(&proof[32..]);
            s.plain
                .extend_from_slice(&self.key.sign(&self.msg).to_bytes());
            s.request.clear();
            s.proved = true;
            s.drive(w, t, &Default::default())?;
        }
        if self.pending.is_some() {
            if s.request.is_empty() {
                return Some(None);
            }
            if s.request != [1] {
                return None;
            }
            return Some(self.pending.take());
        }
        if s.proved && s.request.len() == 64 {
            let body = identity::tbs(self.key.verifying_key().as_bytes(), self.anchor?.0, true)?;
            let signature = Signature::from_slice(&s.request).ok()?;
            VerifyingKey::from_bytes(KEYS[32..].try_into().ok()?)
                .ok()?
                .verify_strict(&body, &signature)
                .ok()?;
            let cert = identity::certificate(&body, &signature.to_bytes());
            self.pending = Some(identity::config(
                Some((self.key.clone(), cert)),
                self.anchor,
            )?);
            let mut receipt = b"FX-RECV1".to_vec();
            receipt.extend(signature.to_bytes());
            s.request.clear();
            s.plain
                .extend_from_slice(&self.key.sign(&receipt).to_bytes());
            s.drive(w, t, &Default::default())?;
        }
        Some(None)
    }
}
