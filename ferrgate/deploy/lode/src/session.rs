//! One bounded, non-resumable TLS connection per TCP generation.
use crate::Wire;
use alloc::{sync::Arc, vec, vec::Vec};
use ferrix_lode_core::live::Frame;
use rustls::{
    ClientConfig, client::UnbufferedClientConnection, pki_types::ServerName,
    unbuffered::ConnectionState,
};
const MAX: usize = 32768;
pub struct Session {
    pub id: u32,
    conn: UnbufferedClientConnection,
    input: Vec<u8>,
    output: Vec<u8>,
    pub plain: Vec<u8>,
    pub request: Vec<u8>,
    pub enrolling: bool,
    pub proved: bool,
    hello: bool,
    active: bool,
    deadline: u64,
    started: u64,
    window: u64,
    updates: u8,
    emitted: u8,
}
impl Session {
    pub fn start(id: u32, config: Arc<ClientConfig>, t: u64) -> Option<Self> {
        let name = ServerName::try_from(include_str!(concat!(env!("OUT_DIR"), "/name"))).ok()?;
        let conn = UnbufferedClientConnection::new(config, name).ok()?;
        Some(Self {
            id,
            conn,
            input: Vec::new(),
            output: vec![0; MAX],
            plain: Vec::new(),
            request: Vec::new(),
            hello: false,
            enrolling: false,
            proved: false,
            active: false,
            deadline: t + 8000,
            started: t,
            window: t,
            updates: 0,
            emitted: 0,
        })
    }
    pub fn deadline(&self) -> u64 {
        self.deadline.min(self.started + 3_590_000)
    }
    pub fn input(&mut self, bytes: &[u8]) -> Option<()> {
        if self.input.len() + bytes.len() > MAX {
            return None;
        }
        self.input.extend_from_slice(bytes);
        Some(())
    }
    pub fn record(&mut self, frame: &Frame, t: u64) -> bool {
        if !self.active || t >= self.deadline {
            return true;
        }
        if self.emitted >= 64 || self.plain.len() >= 24 * 65 {
            return false;
        }
        self.emitted += 1;
        self.plain.extend_from_slice(frame);
        true
    }
    pub fn drive(
        &mut self,
        pipe: &Wire,
        t: u64,
        history: &alloc::collections::VecDeque<(u64, Frame)>,
    ) -> Option<()> {
        if t >= self.deadline || t >= self.started + 3_590_000 {
            return None;
        }
        if t >= self.window + 1000 {
            self.window = t;
            self.updates = 0;
            self.emitted = 0;
        }
        for _ in 0..24 {
            let status = self.conn.process_tls_records(&mut self.input);
            let mut discard = status.discard;
            let mut stop = false;
            match status.state.ok()? {
                ConnectionState::EncodeTlsData(mut e) => {
                    let n = e.encode(&mut self.output).ok()?;
                    send(pipe, self.id, 2, &self.output[..n])?;
                }
                ConnectionState::TransmitTlsData(t) => t.done(),
                ConnectionState::BlockedHandshake => stop = true,
                ConnectionState::ReadTraffic(mut traffic) => {
                    if !self.hello && !self.enrolling {
                        return None;
                    }
                    while let Some(record) = traffic.next_record() {
                        let r = record.ok()?;
                        discard += r.discard;
                        if self.enrolling {
                            self.request.extend_from_slice(r.payload);
                            if self.request.len() > if self.proved { 64 } else { 32 } {
                                return None;
                            }
                            continue;
                        }
                        for &b in r.payload {
                            self.request.push(b);
                            if self.request.len() != 24 {
                                continue;
                            }
                            let mut expected = [0u8; 24];
                            expected[0] = 2;
                            expected[5] = self.request[5];
                            expected[8] = self.request[8];
                            self.updates += 1;
                            if self.updates > 12
                                || self.request != expected
                                || !matches!(expected[5], 0 | 6)
                                || !(1..=60).contains(&expected[8])
                            {
                                return None;
                            }
                            self.deadline = t + u64::from(expected[8]) * 1000;
                            let was = self.active;
                            self.active = expected[5] != 0;
                            self.request.clear();
                            if !self.active {
                                self.plain.clear();
                            }
                            self.plain.extend_from_slice(&[0; 24]);
                            if self.active && !was {
                                for (_, f) in history
                                    .iter()
                                    .filter(|(at, _)| t.saturating_sub(*at) <= 30000)
                                {
                                    if self.emitted >= 64 {
                                        break;
                                    }
                                    self.emitted += 1;
                                    self.plain.extend_from_slice(f);
                                }
                            }
                            send(pipe, self.id, if self.active { 4 } else { 3 }, &[])?;
                        }
                    }
                }
                ConnectionState::WriteTraffic(mut write) => {
                    if !self.hello {
                        if self.enrolling {
                            if self.conn.alpn_protocol() != Some(b"lode-enroll/1") {
                                return None;
                            }
                            self.hello = true;
                        } else {
                            if self.conn.alpn_protocol() != Some(b"lode-live/1".as_slice()) {
                                return None;
                            }
                            self.hello = true;
                            let mut hello = [0; 24];
                            hello[..3].copy_from_slice(&[3, 6, 16]);
                            self.plain.extend_from_slice(&hello);
                        }
                    } else {
                        if !self.plain.is_empty() {
                            let n = write.encrypt(&self.plain, &mut self.output).ok()?;
                            send(pipe, self.id, 2, &self.output[..n])?;
                            self.plain.clear();
                        }
                        stop = true;
                    }
                }
                _ => return None,
            }
            if discard != 0 {
                self.input.drain(..discard);
            }
            if stop {
                return Some(());
            }
        }
        None
    }
}
pub fn send(pipe: &Wire, id: u32, kind: u8, payload: &[u8]) -> Option<()> {
    let mut b = [0; 1024];
    b[..4].copy_from_slice(&id.to_le_bytes());
    b[4] = kind;
    if payload.is_empty() {
        return pipe.write(&b[..5]).ok();
    }
    for chunk in payload.chunks(1019) {
        b[5..5 + chunk.len()].copy_from_slice(chunk);
        pipe.write(&b[..5 + chunk.len()]).ok()?;
    }
    Some(())
}
