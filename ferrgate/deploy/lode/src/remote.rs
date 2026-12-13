//! Live forwarding is independent of the serial queue and its backpressure.
use crate::{
    Error, ReadError, Wire, clock, identity,
    session::{Session, send},
};
use alloc::{collections::VecDeque, sync::Arc};
use ferrix_lode_core::live::Frame;
pub struct Remote {
    config: Option<Arc<rustls::ClientConfig>>,
    pub device: Option<Wire>,
    enroll: Option<crate::enroll::Enrollment>,
    renew: u64,
    expires: u64,
    backoff: u64,
    pipe: Option<Wire>,
    session: Option<Session>,
    recent: VecDeque<(u64, Frame)>,
    lost: u16,
    public: alloc::vec::Vec<u8>,
    retry: u64,
    port: Option<ferrix_rt::native::port::Port<ferrix_rt::Kernel>>,
    armed: [bool; 2],
}
impl Remote {
    pub fn open() -> Option<Self> {
        let (config, public) = if cfg!(lode_auto) {
            (None, b"FX-LIVE1".to_vec())
        } else {
            let (c, p) = identity::make()?;
            (Some(c), p)
        };

        Some(Self {
            config,
            device: None,
            enroll: None,
            renew: if cfg!(lode_auto) { 0 } else { u64::MAX },
            expires: u64::MAX,
            backoff: 0,
            pipe: None,
            session: None,
            recent: VecDeque::new(),
            lost: 0,
            public,
            retry: 0,
            port: ferrix_rt::native::port::create(ferrix_rt::Kernel).ok(),
            armed: [false; 2],
        })
    }
    pub fn attach(&mut self, w: Wire) {
        self.session = None;
        self.pipe = Some(w);
    }
    pub fn observe(&mut self, frame: Frame) {
        let t = clock() / 1000000;
        if self.recent.len() == 32 {
            self.recent.pop_front();
        }
        self.recent.push_back((t, frame));
        if let Some(s) = self.session.as_mut() {
            let mut f = frame;
            f[6..8].copy_from_slice(&self.lost.to_be_bytes());
            if !s.record(&f, t) {
                self.lost = self.lost.saturating_add(1);
            } else {
                self.lost = 0;
            }
        }
    }
    // One-shot waits on the original logging and ciphertext channels.
    // The fallback used under quota pressure never waits indefinitely.
    pub fn wait(&mut self, input: &Wire) -> bool {
        use ferrix_rt::native::{
            Signals,
            handle::{Deadline, Object},
        };
        if cfg!(lode_auto) && self.device.is_none() {
            return false;
        }
        let Some(port) = self.port.as_ref() else {
            return false;
        };
        let Some(pipe) = self.pipe.as_ref() else {
            return false;
        };
        for (i, w) in [input, pipe].iter().enumerate() {
            if !self.armed[i] {
                if w.wait_async(port, Signals::READABLE | Signals::PEER_CLOSED, i as u64)
                    .is_err()
                {
                    return false;
                }
                self.armed[i] = true;
            }
        }
        let deadline = if let Some(e) = &self.enroll {
            Deadline::At(e.deadline * 1000000)
        } else {
            self.session.as_ref().map_or(Deadline::Never, |s| {
                Deadline::At(
                    s.deadline()
                        .min(self.renew)
                        .min(self.expires)
                        .saturating_mul(1000000),
                )
            })
        };
        match port.wait(deadline) {
            Ok(m) if m.key < 2 => {
                self.armed[m.key as usize] = false;
                true
            }
            Err(Error::TimedOut) => true,
            _ => {
                self.port = None;
                false
            }
        }
    }
    pub fn pump(&mut self, control: &Wire) {
        if cfg!(lode_auto) && self.device.is_none() {
            return;
        }
        let Some(w) = &self.pipe else {
            let now = clock();
            if now >= self.retry {
                self.retry = now.saturating_add(5_000_000_000);
                let _ = control.write(&self.public);
            }
            return;
        };
        let t = clock() / 1000000;
        let mut buf = [0; 1024];
        for _ in 0..8 {
            let n = match w.read(&mut buf, &mut []) {
                Ok(m) if m.bytes >= 5 => m.bytes,
                Err(ReadError::Failed(Error::ShouldWait)) => break,
                _ => {
                    self.session = None;
                    self.pipe = None;
                    return;
                }
            };
            let id = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            match (buf[4], n) {
                (1, 5) => {
                    self.session = None;
                    self.enroll = None;
                    if t >= self.expires {
                        self.config = None;
                    }
                    if t >= self.renew {
                        self.backoff = (self.backoff * 2).clamp(5000, 900000);
                        let mut jitter = [0; 4];
                        let _ = crate::random::fill(&mut jitter);
                        self.renew =
                            t + self.backoff + u64::from(u32::from_be_bytes(jitter)) % 5000;
                        self.enroll = crate::enroll::Enrollment::start(w, id, t);
                    } else if let Some(c) = self.config.clone() {
                        self.session = Session::start(id, c, t);
                    } else {
                        // The fixed TCP pump owns reconnect scheduling.
                        let delay = self.renew.saturating_sub(t).min(900000) as u32;
                        let _ = send(w, id, 5, &delay.to_le_bytes());
                    }
                    self.lost = 0;
                }
                (0, 5) => {
                    self.session = None;
                    self.enroll = None;
                }
                (2, 6..) if self.enroll.is_some() => {
                    if self
                        .enroll
                        .as_mut()
                        .is_some_and(|e| e.id != id || e.input(&buf[5..n], t).is_none())
                    {
                        self.enroll = None;
                        let _ = send(w, id, 0, &[]);
                    }
                    // Process a final confirmation before a queued TCP close.
                    break;
                }
                (2, 6..) => {
                    if let Some(s) = self.session.as_mut()
                        && (s.id != id || s.input(&buf[5..n]).is_none())
                    {
                        self.session = None;
                        let _ = send(w, id, 0, &[]);
                    }
                }
                _ => {
                    self.session = None;
                    self.pipe = None;
                    return;
                }
            }
        }
        if let (Some(e), Some(device)) = (&mut self.enroll, &self.device) {
            let id = e.id;
            let result = e.drive(w, t, device);
            // After a receipt the issuer may already have cut over, even
            // if the last confirmation was lost. Retry promptly.
            if e.pending.is_some() {
                self.renew = self.renew.min(t + 5000);
            }
            match result {
                Some(None) => return,
                Some(Some(c)) => {
                    self.config = Some(c);
                    let mut jitter = [0; 4];
                    let _ = crate::random::fill(&mut jitter);
                    self.renew = t + 41_400_000 + u64::from(u32::from_be_bytes(jitter)) % 3_600_001;
                    self.expires = t + 86_390_000;
                    self.backoff = 0;
                }
                None => {}
            }
            self.enroll = None;
            let _ = send(w, id, 0, &[]);
        }
        if let Some(s) = self.session.as_mut()
            && (t >= self.renew || t >= self.expires || s.drive(w, t, &self.recent).is_none())
        {
            let _ = send(w, s.id, 0, &[]);
            self.session = None;
        }
    }
}
