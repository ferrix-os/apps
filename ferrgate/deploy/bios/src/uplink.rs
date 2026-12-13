//! One fixed upstream. No TLS identity or plaintext crosses this interface.
use super::{Error, Net, Read, ReadError, Wire};
pub(super) const DEST: Option<ferrgate_proto::Endpoint> =
    include!(concat!(env!("OUT_DIR"), "/relay.rs"));
#[derive(Default)]
pub(super) struct Pump {
    link: Option<Wire>,
    socket: Option<u32>,
    ready: bool,
    pending_close: Option<u32>,
    quiet: bool,
    next: u64,
    until: u64,
    retry: u64,
    tx: alloc::vec::Vec<u8>,
    offset: usize,
}
impl Pump {
    pub fn id(&self) -> Option<u32> {
        self.socket
    }
    pub fn deadline(&self) -> u64 {
        if self.link.is_some() {
            self.next
        } else {
            u64::MAX
        }
    }
    pub fn detach(&mut self, net: &mut Net) {
        if let Some(id) = self.socket.take() {
            net.close(id);
        }
        *self = Self::default();
    }
    pub fn attach(&mut self, net: &mut Net, wire: Wire) {
        self.detach(net);
        if DEST.is_some() {
            self.link = Some(wire);
        }
    }
    fn close(&mut self, net: &mut Net, t: u64) {
        if let Some(id) = self.socket.take() {
            net.close(id);
            if self.ready {
                // CLOSE follows all accepted bytes. Retry it before OPEN
                // instead of losing the pipe on a full peer queue.
                self.pending_close = Some(id);
            }
        }
        self.quiet = false;
        self.ready = false;
        self.tx.clear();
        self.offset = 0;
        self.retry = (self.retry * 2).clamp(1000, 30000);
        let mut jitter = [0; 2];
        let _ = super::lift_calls::random_fill(super::Kernel, &mut jitter);
        self.next = t + self.retry + u64::from(u16::from_le_bytes(jitter)) % 1000;
    }
    pub fn step(&mut self, net: &mut Net, t: u64) {
        let (Some(dest), Some(link)) = (DEST, self.link.as_ref()) else {
            return;
        };
        if self.socket.is_none() {
            if t < self.next {
                return;
            }
            if let Some(old) = self.pending_close {
                match link.write(&header(old, 0)) {
                    Ok(()) => self.pending_close = None,
                    Err(Error::ShouldWait) => {
                        self.next = t + 500;
                        return;
                    }
                    Err(_) => {
                        self.detach(net);
                        return;
                    }
                }
            }
            self.socket = net.connect(dest, t).ok();
            self.until = t + 10000;
        }
        let Some(id) = self.socket else {
            self.close(net, t);
            return;
        };
        self.next = t + if self.quiet { 1000 } else { 100 };
        if t >= self.until {
            self.close(net, t);
            return;
        }
        if !self.ready {
            match net.connected() {
                None => return,
                Some((same, Some(_))) if same == id && link.write(&header(id, 1)).is_ok() => {
                    self.ready = true
                }
                _ => {
                    self.close(net, t);
                    return;
                }
            }
        }
        let mut buf = [0; 1024];
        for _ in 0..4 {
            if self.tx.is_empty() {
                match link.read(&mut buf, &mut []) {
                    Ok(m) if m.bytes >= 5 => {
                        if buf[..4] != id.to_le_bytes() {
                            continue;
                        }
                        match buf[4] {
                            2 if m.bytes > 5 => self.tx.extend_from_slice(&buf[5..m.bytes]),
                            5 if m.bytes == 9 => {
                                let delay = u32::from_le_bytes([buf[5], buf[6], buf[7], buf[8]]);
                                self.close(net, t);
                                self.next = t + u64::from(delay.clamp(1000, 900000));
                                return;
                            }
                            3 | 4 if m.bytes == 5 => {
                                self.quiet = buf[4] == 3;
                                self.retry = 0;
                                self.until = t + 65000;
                                continue;
                            }
                            _ => {
                                self.close(net, t);
                                return;
                            }
                        }
                    }
                    Err(ReadError::Failed(Error::ShouldWait)) => break,
                    _ => {
                        self.detach(net);
                        return;
                    }
                }
            }
            let Some(n) = net.write(id, &self.tx[self.offset..], t) else {
                self.close(net, t);
                return;
            };
            self.offset += n;
            if self.offset < self.tx.len() {
                break;
            }
            self.tx.clear();
            self.offset = 0;
        }
        buf[..5].copy_from_slice(&header(id, 2));
        for _ in 0..4 {
            match net.read(id, &mut buf[5..]) {
                Read::Bytes(n) if link.write(&buf[..5 + n]).is_ok() => {
                    self.next = t + 100;
                }
                Read::Empty => break,
                _ => {
                    self.close(net, t);
                    return;
                }
            }
        }
    }
}
fn header(id: u32, kind: u8) -> [u8; 5] {
    let mut b = [0; 5];
    b[..4].copy_from_slice(&id.to_le_bytes());
    b[4] = kind;
    b
}
