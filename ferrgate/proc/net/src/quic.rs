//! The `quic` link carries whole datagrams in both directions. The record's
//! connection field identifies the UDP socket by its original plan index,
//! not a TCP connection or a QUIC connection id. The peer tag is the source
//! on input, the destination on reply.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ferrgate_ring::{
    Corrupt, ENDPOINT_V6, Endpoint as Peer, Kind, MOST_PAYLOAD, Memory, Reader, SLACK, Writer,
    decode_datagram,
};
use ferrix_net::{Endpoint, IpAddress, IpCidr, Ipv4, Ipv6, Millis, SocketId};

use super::Net;

/// The most different paths fg-net will remember across all UDP listeners.
/// The QUIC process still owns validation, Retry and connection limits.
const MAX_PATHS: usize = 4096;
/// A noisy process cannot keep fg-net from serving TCP or polling timers.
const REPLIES: usize = 32;

/// A peer of a listener: its place, and the peer's address and port.
type Path = (u32, IpAddress, u16);

/// Listener, source address and port, with an expiry based on inbound
/// traffic alone. A ring writer gets no general outbound UDP socket.
#[derive(Default)]
pub(super) struct Peers {
    paths: BTreeMap<Path, Millis>,
    sweep: Millis,
}

impl Peers {
    /// Forget the peers of one family: the address they spoke to is gone.
    pub(super) fn forget(&mut self, v6: bool) {
        self.paths
            .retain(|(_, address, _), _| address.is_v4() == v6);
    }

    fn room(&mut self, peer: &Path, now: Millis) -> bool {
        if self.paths.len() >= MAX_PATHS && now >= self.sweep {
            self.paths.retain(|_, until| *until > now);
            self.sweep = now.saturating_add(1000);
        }
        self.paths.len() < MAX_PATHS || self.paths.contains_key(peer)
    }
}

impl Net {
    /// Move at most one packet per UDP listener to fg-quic. Leave packets
    /// queued when the ring is pressed. A datagram too large to fit one
    /// record is discarded whole, never delivered as a prefix.
    ///
    /// # Errors
    ///
    /// The peer's ring indices are invalid.
    pub fn to_quic<M: Memory>(
        &mut self,
        writer: &mut Writer,
        outgoing: &mut M,
        buffer: &mut [u8; MOST_PAYLOAD],
        now: Millis,
    ) -> Result<bool, Corrupt> {
        let mut moved = false;
        let of = |sockets: &[Option<SocketId>]| {
            let listeners = self.plan.listeners.iter().zip(sockets).enumerate();
            listeners
                .filter(|(_, (listener, _))| listener.udp)
                .map(|(index, (listener, socket))| (index, listener.idle, *socket))
                .collect::<Vec<_>>()
        };
        let both = [of(&self.listening), of(&self.listening_six)];
        for (index, idle, socket) in both.into_iter().flatten() {
            let (Some(socket), Ok(id)) = (socket, u32::try_from(index)) else {
                continue;
            };
            if writer.room(outgoing)? < SLACK {
                break;
            }
            let room = MOST_PAYLOAD.saturating_sub(ENDPOINT_V6);
            let into = buffer.get_mut(..room).ok_or(Corrupt::Record)?;
            let Ok(packet) = self.stack.recv(socket, into, false) else {
                continue;
            };
            moved = true;
            let Some(Endpoint { address, port }) = packet.remote else {
                continue;
            };
            if packet.truncated != 0 || port == 0 || !self.may_be_a_peer(address) {
                continue;
            }
            let key = (id, address, port);
            if !self.peers.room(&key, now) {
                continue;
            }
            let body = into.get(..packet.bytes).ok_or(Corrupt::Record)?;
            if writer.send_datagram(outgoing, id, &tag(address, port), body)? {
                self.peers.paths.insert(key, now.saturating_add(idle));
            }
        }
        Ok(moved)
    }

    /// Whether a datagram can come from `address`: another machine's own.
    fn may_be_a_peer(&self, address: IpAddress) -> bool {
        match address {
            IpAddress::V4(ip) => self.lease.is_some_and(|lease| {
                let local = Ipv4::new(lease.address);
                let subnet = IpCidr::new(IpAddress::V4(local), lease.prefix);
                !(ip.is_unspecified()
                    || ip.is_multicast()
                    || ip.is_broadcast()
                    || ip.is_loopback()
                    || ip == local
                    || (lease.prefix < 31 && subnet.broadcast() == Some(ip)))
            }),
            IpAddress::V6(ip) => self.lease_six.is_some_and(|lease| {
                !(ip.is_unspecified()
                    || ip.is_multicast()
                    || ip.is_loopback()
                    || ip == Ipv6::new(lease.address))
            }),
        }
    }

    /// Take only datagrams addressed to a current UDP peer on the same
    /// listener. The socket has DF set. An oversize or unroutable reply
    /// is lost, just as on the wire, and cannot stall other paths.
    ///
    /// # Errors
    ///
    /// Invalid ring indices or a malformed record.
    pub fn from_quic<M: Memory>(
        &mut self,
        reader: &mut Reader,
        incoming: &mut M,
        buffer: &mut [u8; MOST_PAYLOAD],
        now: Millis,
    ) -> Result<bool, Corrupt> {
        let mut moved = false;
        for _ in 0..REPLIES {
            let Some(got) = reader.receive(incoming, buffer)? else {
                break;
            };
            moved = true;
            if got.kind != Kind::Datagram {
                continue;
            }
            let Some(index) = usize::try_from(got.connection).ok() else {
                continue;
            };
            if !self
                .plan
                .listeners
                .get(index)
                .is_some_and(|listener| listener.udp)
            {
                continue;
            }
            let payload = buffer.get(..got.length).ok_or(Corrupt::Record)?;
            let (peer, body) = decode_datagram(payload)?;
            let (address, port, sockets) = match peer {
                Peer::V4 { address, port } => {
                    (IpAddress::V4(Ipv4::new(address)), port, &self.listening)
                }
                Peer::V6 { address, port } => {
                    (IpAddress::V6(Ipv6::new(address)), port, &self.listening_six)
                }
            };
            let Some(Some(socket)) = sockets.get(index).copied() else {
                continue;
            };
            let key = (got.connection, address, port);
            if self.peers.paths.get(&key).is_some_and(|&until| now < until) {
                let peer = Endpoint::new(address, port);
                let _ = self.stack.send(socket, body, Some(peer), now);
            }
        }
        Ok(moved)
    }
}

/// A peer as the ring's record names it.
const fn tag(address: IpAddress, port: u16) -> Peer {
    match address {
        IpAddress::V4(address) => Peer::V4 {
            address: address.octets(),
            port,
        },
        IpAddress::V6(address) => Peer::V6 {
            address: address.octets(),
            port,
        },
    }
}
