//! Protection is applied last on send, removed before any state change.
use super::Error;
use alloc::{boxed::Box, vec, vec::Vec};
use ferrgate_quic::{Level, Packet, reassembly::Buffer, reconstruct};
use rustls::quic::{Keys, PacketKey, PacketKeySet, Secrets};

#[derive(Default)]
struct Window {
    next: u64,
    seen: u128,
}
impl Window {
    fn accept(&mut self, n: u64) -> bool {
        if n >= self.next {
            let advance = n + 1 - self.next;
            self.seen = if advance >= 128 {
                0
            } else {
                self.seen << advance
            };
            self.next = n + 1;
        }
        let behind = self.next - 1 - n;
        if behind >= 128 || self.seen & (1 << behind) != 0 {
            return false;
        }
        self.seen |= 1 << behind;
        true
    }
}

pub(super) struct Space {
    pub keys: Option<Keys>,
    pub sent: u64,
    received: Window,
    pub crypto: Buffer,
    pub offset: u64,
    update: Option<Update>,
    pub updates: u64,
}

/// The 1-RTT keys' succession (RFC 9001 §6): the peer may move to the next
/// ones at any time, and this follows.
struct Update {
    secrets: Secrets,
    next: PacketKeySet,
    /// For packets from before the last move that arrive after it.
    previous: Option<Box<dyn PacketKey>>,
    phase: bool,
    /// The first packet number of this phase.
    since: u64,
}

pub(super) fn long(first: u8, dst: &[u8], src: &[u8]) -> Vec<u8> {
    let mut out = vec![first, 0, 0, 0, 1, dst.len() as u8];
    out.extend_from_slice(dst);
    out.push(src.len() as u8);
    out.extend_from_slice(src);
    out
}

impl Space {
    pub fn new(keys: Option<Keys>) -> Self {
        Self {
            keys,
            sent: 0,
            received: Window::default(),
            crypto: Buffer::new(32768),
            offset: 0,
            update: None,
            updates: 0,
        }
    }

    /// Take the 1-RTT `keys`, and the `secrets` of those after them.
    pub fn ready(&mut self, keys: Keys, mut secrets: Secrets) {
        self.keys = Some(keys);
        self.update = Some(Update {
            next: secrets.next_packet_keys(),
            secrets,
            previous: None,
            phase: false,
            since: 0,
        });
    }

    pub fn open(&mut self, p: &Packet<'_>) -> Result<Option<(u64, Vec<u8>)>, Error> {
        let Some(keys) = &mut self.keys else {
            return Ok(None);
        };
        let mut header = p.header.to_vec();
        let first = header.first_mut().ok_or(Error::Framing)?;
        let mut truncated = p.protected.get(..4).ok_or(Error::Framing)?.to_vec();
        keys.remote
            .header
            .decrypt_in_place(
                p.protected.get(4..20).ok_or(Error::Framing)?,
                first,
                &mut truncated,
            )
            .map_err(|_| Error::Crypto)?;
        let flags = *first;
        let size = usize::from((flags & 3) + 1);
        truncated.truncate(size);
        let pn = reconstruct(self.received.next, &truncated)?;
        header.extend_from_slice(&truncated);
        let mut body = p.protected.get(size..).ok_or(Error::Framing)?.to_vec();
        let phase = flags & 0x04 != 0;
        // Another phase than this one's: a packet from before the last move,
        // or the first of the next.
        let other = self
            .update
            .as_mut()
            .filter(|update| p.level == Level::Application && update.phase != phase);
        let len = if let Some(update) = other {
            let old = pn < update.since;
            let key = match &update.previous {
                Some(previous) if old => previous,
                _ if old => return Ok(None),
                _ => &update.next.remote,
            };
            let Ok(clear) = key.decrypt_in_place(pn, &header, &mut body) else {
                return Ok(None);
            };
            let len = clear.len();
            if !old {
                let next = update.secrets.next_packet_keys();
                let PacketKeySet { local, remote } = core::mem::replace(&mut update.next, next);
                keys.local.packet = local;
                update.previous = Some(core::mem::replace(&mut keys.remote.packet, remote));
                update.phase = phase;
                update.since = pn;
                self.updates += 1;
            }
            len
        } else {
            let Ok(clear) = keys.remote.packet.decrypt_in_place(pn, &header, &mut body) else {
                return Ok(None);
            };
            clear.len()
        };
        if flags
            & if p.level == Level::Application {
                0x18
            } else {
                0x0c
            }
            != 0
            || len == 0
        {
            return Err(Error::Framing);
        }
        if !self.received.accept(pn) {
            return Ok(None);
        }
        body.truncate(len);
        Ok(Some((pn, body)))
    }

    pub fn seal(
        &mut self,
        level: Level,
        dst: &[u8],
        src: &[u8],
        body: Vec<u8>,
    ) -> Result<Vec<u8>, Error> {
        self.seal_with_token(level, dst, src, body, &[])
    }

    pub fn seal_with_token(
        &mut self,
        level: Level,
        dst: &[u8],
        src: &[u8],
        mut body: Vec<u8>,
        token: &[u8],
    ) -> Result<Vec<u8>, Error> {
        if token.len() > 64 || dst.len() > 20 || src.len() > 20 {
            return Err(Error::Limit);
        }
        let keys = &self.keys.as_ref().ok_or(Error::Crypto)?.local;
        // Bound use of each secret well below the AEAD confidentiality limit.
        if self.sent >= 1 << 20 || body.is_empty() || body.len() > 1100 {
            return Err(Error::Limit);
        }
        let pn = self.sent;
        self.sent += 1;
        let mut header = match level {
            Level::Initial => {
                let mut h = long(0xc3, dst, src);
                ferrgate_quic::put(&mut h, token.len() as u64)?;
                h.extend_from_slice(token);
                h
            }
            Level::Handshake => long(0xe3, dst, src),
            Level::Application => {
                let phase = self.update.as_ref().is_some_and(|update| update.phase);
                let mut h = vec![0x43 | u8::from(phase) << 2];
                h.extend_from_slice(dst);
                h
            }
        };
        if level != Level::Application {
            if level == Level::Initial {
                let padded = 1200usize.saturating_sub(header.len() + 22);
                if body.len() > padded {
                    return Err(Error::Limit);
                }
                body.resize(padded, 0)
            }
            header.extend_from_slice(&(0x4000 | (body.len() as u16 + 20)).to_be_bytes());
        }
        let mut num = (pn as u32).to_be_bytes();
        let start = header.len();
        header.extend_from_slice(&num);
        let tag = keys
            .packet
            .encrypt_in_place(pn, &header, &mut body)
            .map_err(|_| Error::Crypto)?;
        body.extend_from_slice(tag.as_ref());
        header.truncate(start);
        keys.header
            .encrypt_in_place(
                body.get(..16).ok_or(Error::Crypto)?,
                header.first_mut().ok_or(Error::Crypto)?,
                &mut num,
            )
            .map_err(|_| Error::Crypto)?;
        header.extend_from_slice(&num);
        header.extend_from_slice(&body);
        Ok(header)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_window() {
        let mut w = Window::default();
        for n in [2, 0, 1, 128, 127, 7, 500, 499] {
            assert!(w.accept(n));
            assert!(!w.accept(n));
        }
        assert!(!w.accept(128));
    }
}
