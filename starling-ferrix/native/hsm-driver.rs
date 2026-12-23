// Ferrix TLS signing driver. Service keys are bound to different entry points.
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use ferrgate_keyproto::{ChannelError, Refusal, Request, encode_response, parse_request};
use ferrix_oci_boot::{KMS, Session, Slot, federate};
use spin::Mutex;
struct State {
    wire: &'static Wire,
    mac: [u8; 6],
    session: Option<Session>,
    /// One for the process: each one made leaks its provider's tables.
    client: Option<Client>,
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
            queued: VecDeque::new(),
            attempt: 0,
            window: 0,
            count: [0; 2],
        })))
    }
    pub fn drain(&self, net: &mut Net, t: u64) {
        let mut state = self.0.lock();
        while let Some(mut f) = state.queued.pop_front() {
            net.frame_in(&mut f, t)
        }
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
        if *quota >= 16 {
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
        let clock = boot.clock();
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
        self.session
            .as_mut()
            .ok_or(87u16)?
            .sign_server(&mut boot, client, slot, hash)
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
