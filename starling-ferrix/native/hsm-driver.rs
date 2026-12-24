// Ferrix TLS signing driver. Service keys are bound to different entry points.
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use ferrgate_keyproto::{ChannelError, Refusal, Request, encode_response, parse_request};
use ferrix_oci_boot::{KMS, Link, Session, Slot, federate};
use spin::Mutex;

/// Signatures a slot may ask for in one second.
const PER_SECOND: u8 = 16;
/// A kept connection is used again if it was within this long, milliseconds.
const KEPT_QUIET: u64 = 50_000;
/// And made within this long: its certificate is looked at again after.
const KEPT_AGE: u64 = 600_000;
/// How long a kept connection may take to answer before a new one is made.
const KEPT_ANSWER: u64 = 2_000;

/// The KMS connection of the last signature, and the stack it lives in.
struct Kept {
    net: Net,
    id: u32,
    link: Link,
    attempt: usize,
    made: u64,
    used: u64,
}

/// Whether `frame` is from one of the services the driver talks to.
fn internal(frame: &[u8], attempt: usize) -> bool {
    frame.get(12..15) == Some(&[8, 0, 0x45])
        && frame.get(23) == Some(&6)
        && [META, AUTH, KMS].iter().any(|host| {
            dest(host, attempt).is_ok_and(|to| {
                frame.get(26..30) == Some(&to.address[..4])
                    && frame.get(34..36) == Some(&to.port.to_be_bytes())
            })
        })
}

/// Send what `net` has ready.
fn flush(net: &mut Net, wire: &Wire, t: u64) {
    let mut batch = Batch::default();
    batch.clear();
    while !batch.full() {
        match net.frame_into(t, |len| batch.reserve(len)) {
            Some(n) if n > 0 => {}
            _ => break,
        }
    }
    if batch.count() != 0 {
        // A frame the driver has no room for is sent again by TCP.
        let _ = wire.write(batch.bytes());
    }
}

struct State {
    wire: &'static Wire,
    mac: [u8; 6],
    session: Option<Session>,
    /// One for the process: each one made leaks its provider's tables.
    client: Option<Client>,
    kept: Option<Kept>,
    queued: VecDeque<Vec<u8>>,
    attempt: usize,
    window: u64,
    count: [u8; 2],
}
pub struct Driver(Mutex<State>);
impl core::fmt::Debug for Driver {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Ferrix TLS provider")
    }
}

impl Driver {
    pub fn new(wire: &'static Wire, mac: [u8; 6]) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            wire,
            mac,
            session: None,
            client: None,
            kept: None,
            queued: VecDeque::new(),
            attempt: 0,
            window: 0,
            count: [0; 2],
        })))
    }
    /// Before the web reads the wire: the frames a signature set aside, and
    /// the kept connection's timers.
    pub fn drain(&self, net: &mut Net, t: u64) {
        let mut state = self.0.lock();
        while let Some(f) = state.queued.pop_front() {
            net.frame_in(&f, t)
        }
        let wire = state.wire;
        if let Some(kept) = &mut state.kept
            && kept.net.poll_at().is_some_and(|at| at <= t)
        {
            kept.net.on_timer(t);
            flush(&mut kept.net, wire, t);
        }
    }
    /// Whether `frame` was the kept connection's. One that ends it is left
    /// to the caller, whose stack answers it as one for no connection.
    pub fn takes(&self, frame: &[u8], t: u64) -> bool {
        let mut state = self.0.lock();
        let wire = state.wire;
        let Some(kept) = &mut state.kept else {
            return false;
        };
        if !internal(frame, kept.attempt) {
            return false;
        }
        const FIN_OR_RST: u8 = 5;
        if frame.get(47).is_none_or(|flags| flags & FIN_OR_RST != 0) {
            state.kept = None;
            return false;
        }
        kept.net.frame_in(frame, t);
        flush(&mut kept.net, wire, t);
        true
    }
    /// When [`Driver::drain`] is next needed.
    pub fn deadline(&self) -> u64 {
        let state = self.0.lock();
        let kept = state.kept.as_ref().and_then(|kept| kept.net.poll_at());
        kept.unwrap_or(u64::MAX)
    }
    /// Changes with each signature the web asks for.
    pub fn asked(&self) -> (u64, u8) {
        let s = self.0.lock();
        (s.window, s.count[0])
    }
    /// If the web's signatures for this second are spent, when more are.
    pub fn spent(&self) -> Option<u64> {
        let s = self.0.lock();
        (s.window == ms() / 1000 && s.count[0] >= PER_SECOND).then(|| (s.window + 1) * 1000)
    }
    pub fn voice(&self, hash: &[u8]) -> Res<Vec<u8>> {
        self.perform(Slot::Voice, hash)
    }
    fn perform(&self, slot: Slot, hash: &[u8]) -> Res<Vec<u8>> {
        if !matches!(hash.len(), 32 | 48) {
            return Err(59);
        }
        let mut s = self.0.try_lock().ok_or(85u16)?;
        let second = ms() / 1000;
        if s.window != second {
            s.window = second;
            s.count = [0; 2]
        }
        let quota = &mut s.count[usize::from(slot == Slot::Voice)];
        if *quota >= PER_SECOND {
            return Err(86);
        }
        *quota += 1;
        let result = s.sign(slot, hash);
        if let Err(code) = result {
            s.attempt = (s.attempt + 1) % 6;
            if code == 401 {
                s.session = None
            }
        }
        result
    }
}
impl State {
    fn sign(&mut self, slot: Slot, hash: &[u8]) -> Res<Vec<u8>> {
        let clock = lift_calls::clock_read(Kernel, 1).map_err(|_| 79u16)?;
        if let Some(kept) = self.kept.take()
            && kept.attempt == self.attempt
            && ms().saturating_sub(kept.used) < KEPT_QUIET
            && ms().saturating_sub(kept.made) < KEPT_AGE
            && let Some(session) = self.session.as_mut().filter(|s| s.fresh(clock))
        {
            let Kept {
                net,
                id,
                mut link,
                attempt,
                made,
                ..
            } = kept;
            let mut boot = Boot {
                wire: self.wire,
                net,
                packets: Batch::default(),
                attempt,
                queued: &mut self.queued,
            };
            let mut stream = Tcp {
                boot: &mut boot,
                id,
                end: ms() + KEPT_ANSWER,
                keep: true,
            };
            let result = session.sign_server(clock, slot, hash, |request| {
                link.request(&mut stream, request)
            });
            drop(stream);
            let net = boot.net;
            match result {
                Ok(signature) => {
                    self.keep(net, id, link, attempt, made);
                    return Ok(signature);
                }
                // The KMS answered, and refused: a new connection would not help.
                Err(code) if (100..600).contains(&code) => return Err(code),
                // The far end had let go of it.
                Err(_) => {}
            }
        }
        self.sign_anew(slot, hash, clock)
    }
    fn keep(&mut self, net: Net, id: u32, link: Link, attempt: usize, made: u64) {
        if link.is_open() {
            self.kept = Some(Kept {
                net,
                id,
                link,
                attempt,
                made,
                used: ms(),
            });
        }
    }
    /// Sign over a connection of its own, and keep that.
    fn sign_anew(&mut self, slot: Slot, hash: &[u8], clock: u64) -> Res<Vec<u8>> {
        let mut seed = [0; 8];
        lift_calls::random_fill(Kernel, &mut seed).map_err(|_| 80u16)?;
        let attempt = self.attempt;
        let plan = Plan {
            mac: self.mac,
            mtu: 1500,
            steered: vec![],
            steered_udp: vec![],
            listeners: vec![],
            upstreams: vec![
                dest(META, attempt)?,
                dest(AUTH, attempt)?,
                dest(KMS, attempt)?,
            ],
        };
        let mut net = Net::new(plan, u64::from_ne_bytes(seed)).map_err(|_| 81u16)?;
        let lease = include!(concat!(env!("OUT_DIR"), "/address.rs"));
        net.lease(lease);
        let mut boot = Boot {
            wire: self.wire,
            net,
            packets: Batch::default(),
            attempt,
            queued: &mut self.queued,
        };
        let client = match &mut self.client {
            Some(client) => {
                client.set_time(clock)?;
                client
            }
            none => none.insert(Client::new(&RANDOM, clock)?),
        };
        if !self.session.as_ref().is_some_and(|s| s.fresh(clock)) {
            self.session = Some(federate(&mut boot, client, |_| {})?);
        }
        let mut link = client.link(KMS)?;
        let made = ms();
        let mut stream = boot.open(KMS)?;
        let signature =
            self.session
                .as_mut()
                .ok_or(87u16)?
                .sign_server(clock, slot, hash, |request| {
                    link.request(&mut stream, request)
                })?;
        stream.keep = link.is_open();
        let id = stream.id;
        drop(stream);
        let net = boot.net;
        self.keep(net, id, link, attempt, made);
        Ok(signature)
    }
}
impl KeyChannel for Driver {
    fn call(&self, req: &[u8]) -> Result<Vec<u8>, ChannelError> {
        let result = match parse_request(req) {
            Ok(Request::Public { key: 1 }) => {
                Ok(include_bytes!(concat!(env!("OUT_DIR"), "/spki.der")).to_vec())
            }
            Ok(Request::SignTls13Server {
                key: 1,
                transcript_hash,
            }) => self
                .perform(Slot::Web, transcript_hash)
                .map_err(|_| Refusal::SigningFailed),
            Ok(_) => Err(Refusal::NotGranted),
            Err(e) => Err(e),
        };
        Ok(encode_response(result.as_deref().map_err(|r| *r)))
    }
}
