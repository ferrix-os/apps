//! `fg-net` (`docs/PROCESSES.md` §3.3): Ferrix's own TCP/IP stack,
//! `ferrix-net`'s [`Stack`], over the ring `netd` steers a unit's declared
//! ports to (Ferrix's NS-6a, `docs/microkernel/NATIVE-SERVICES-NET.md`).
//!
//! The interface to the platform is narrow, so it can be driven on the host
//! before NS-6a's code exists: Ethernet frames in ([`Net::frame_in`]) and
//! out ([`Net::frame_out`]), and the machine's address as a fact `netd`
//! learns from the Linux side's DHCP lease ([`Net::lease`],
//! [`Net::lease_gone`]). With no lease nothing is served, and a changed
//! address drops every connection and rebinds the listeners.
//!
//! The listeners are the plan's, each on a port the image steers to the
//! unit: a listener on a port that is not steered is refused when the plan is
//! taken ([`PlanError::NotSteered`], `docs/CONFIG.md` §5.1 rule 4), never a
//! silent dead listener. Each accepted connection gets an id for the rings
//! and a [`ferrgate_proto::Message::Accepted`]'s facts; past its listener's
//! connection limit, or its address's, it is closed at once and never
//! handed on (`docs/SECURITY.md` §1).

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

mod quic;
#[cfg(target_os = "none")]
pub mod ring;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ferrix_net::iface::Address;
use ferrix_net::route::Origin;
use ferrix_net::{
    Config, Endpoint, Error, Family, Interface, IpAddress, IpCidr, Ipv4, Ipv6, Millis, Route,
    SocketId, Stack,
};

/// The interface's name inside the stack.
const NAME: &[u8] = b"wire0";
/// The uplink's interface name.
const UPLINK: &[u8] = b"wire1";

/// A listener of the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    /// A port the image steers to the unit on the chosen transport.
    pub port: u16,
    /// Only a dedicated HTTP/3 listener uses UDP.
    pub udp: bool,
    /// The most connections it holds at once.
    pub max_connections: usize,
    /// The most from one client address.
    pub max_per_address: usize,
    /// Its accept backlog.
    pub backlog: usize,
    /// How long a keep-alive connection may stay quiet, no request in
    /// flight, before it is closed, milliseconds (the plan's `idle_timeout`).
    pub idle: Millis,
}

/// What `fg-net` is given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The wire's MAC, the machine's one (NET.1).
    pub mac: [u8; 6],
    /// The link's MTU.
    pub mtu: u32,
    /// The TCP ports the image steers to the unit.
    pub steered: Vec<u16>,
    /// UDP grants are independent, even when TCP uses the same port.
    pub steered_udp: Vec<u16>,
    /// The listeners, in the plan's order: a listener's index is its id.
    pub listeners: Vec<Listener>,
    /// The upstreams outbound connections may go to, and nothing else
    /// (`docs/PROCESSES.md` §3.3: an outbound connection is a capability).
    pub upstreams: Vec<ferrgate_proto::Endpoint>,
    /// The ports outbound connections leave from, first and last: a range the
    /// image steers to the unit, for `netd` drops a unit's frame from any other
    /// port (Ferrix's NATIVE-SERVICES-NET §3). `None` leaves the choice to the
    /// stack: a test's wire, which nothing steers.
    pub outbound: Option<(u16, u16)>,
}

/// Why a plan is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// A listener on a port the image does not steer to the unit.
    NotSteered(u16),
    /// Two listeners on one port and transport.
    Twice(u16),
    /// A limit of zero.
    Limit(u16),
}

/// The machine's address, as `netd` read it from the Linux side's lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    /// The address.
    pub address: [u8; 4],
    /// Its prefix length.
    pub prefix: u8,
    /// The router, if the lease named one.
    pub router: Option<[u8; 4]>,
}

/// The machine's IPv6 address, as `netd` read it from the Linux side's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseSix {
    /// The address, alone: what else is on its link is reached by the router.
    pub address: [u8; 16],
    /// The router, a link-local address.
    pub router: Option<[u8; 16]>,
}

/// Who a client is, for the limits by address: an IPv4 address, or an IPv6 one's
/// network of /64, since the rest of it is the client's to choose.
fn who(peer: &ferrgate_proto::Endpoint) -> [u8; 16] {
    let mut who = peer.address;
    if peer.v6 {
        who.iter_mut().skip(8).for_each(|byte| *byte = 0);
        if let Some(last) = who.last_mut() {
            *last = 1;
        }
    }
    who
}

/// A second interface, on the trusted internal network the plan's upstreams
/// are on, with a fixed address: a test's stand-in until netd routes
/// outbound connections (Ferrix's NS-6a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uplink {
    /// Its MAC.
    pub mac: [u8; 6],
    /// Its IPv4 address.
    pub address: [u8; 4],
    /// The network's prefix length.
    pub prefix: u8,
}

/// Why an outbound connection was not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectError {
    /// The destination is not one of the plan's upstreams.
    NotAnUpstream,
    /// The stack refused it.
    Stack,
}

/// A connection accepted and handed on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Accepted {
    /// Its id on the rings.
    pub connection: u32,
    /// The listener, by its index in the plan.
    pub listener: u16,
    /// The client.
    pub peer: ferrgate_proto::Endpoint,
    /// The address and port it reached.
    pub local: ferrgate_proto::Endpoint,
}

/// What a read gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Read {
    /// This many bytes.
    Bytes(usize),
    /// Nothing yet.
    Empty,
    /// The client finished sending.
    Ended,
    /// The connection is gone: reset, timed out, or no such id.
    Failed,
}

/// One connection's record.
#[derive(Debug, Clone, Copy)]
struct Connection {
    socket: SocketId,
    listener: usize,
    /// Whose it is ([`who`]), and whether it came over IPv6.
    address: [u8; 16],
    v6: bool,
    /// An outbound connection not yet established.
    connecting: bool,
    /// The clock when bytes last moved either way, or when it was made.
    active: Millis,
    /// The clock when the client's bytes last came, and when the server's
    /// last went: a client that spoke last has a request in flight (busy);
    /// one the server answered last is idle, reclaimable at a cap.
    last_in: Millis,
    last_out: Millis,
}

impl Connection {
    /// Whether a request is in flight: the client spoke after the server.
    const fn busy(&self) -> bool {
        self.last_in > self.last_out
    }
}

/// How long a connection must have been quiet before it may give its place to
/// a new client. One that was just accepted, or is waiting for its client's
/// half of a handshake, looks idle for a round trip or two.
pub const SETTLE: Millis = 2_000;
/// How long a new client waits for a place before it is refused.
pub const WAIT: Millis = 5_000;

/// The most connections that wait out their last minute: two and a half
/// kilobytes each. Unbounded, twenty thousand short requests from one client
/// took the unit past its memory limit and the service with it.
const RESTING: usize = 2_048;
/// The most closed here that their clients have not closed, each with up to
/// 256 KiB its client has not taken. The plan's caps count open ones alone.
const CLOSING: usize = 64;

/// A connection the stack made that has no place yet.
#[derive(Debug, Clone, Copy)]
struct Waiting {
    socket: SocketId,
    listener: usize,
    peer: ferrgate_proto::Endpoint,
    local: ferrgate_proto::Endpoint,
    since: Millis,
}

/// Whether there is a place for a new client.
enum Place {
    Free,
    /// If this connection, quiet long enough, is closed.
    Instead(u32),
    /// Not before then, unless a connection ends.
    At(Millis),
    /// Every connection it could take has a request in flight.
    Busy,
}

/// The listener index of an outbound connection.
const OUTBOUND: usize = usize::MAX;

/// A snapshot after a turn, including TCP streams the application cannot see.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TcpMemory {
    /// All stream sockets, including TIME-WAIT, excluding listeners.
    pub streams: u64,
    /// On a listener's pending or ready queue, or waiting for admission.
    pub pending: u64,
    /// Given back to TCP for teardown, including TIME-WAIT.
    pub closing: u64,
    /// Streams left after accounting for every owner and the closing set.
    pub unaccounted: u64,
    /// Native heap blocks for those stream records alone, excluding buffers.
    pub unaccounted_bytes: u64,
    /// Payload waiting to be read.
    pub rx_queued: u64,
    /// Payload written but not yet acknowledged.
    pub tx_queued: u64,
}

/// `fg-net`'s state.
pub struct Net {
    stack: Stack,
    interface: u32,
    plan: Plan,
    lease: Option<Lease>,
    lease_six: Option<LeaseSix>,
    /// Each listener's socket, by the plan's index, on the IPv4 address and on the IPv6
    /// one.
    listening: Vec<Option<SocketId>>,
    listening_six: Vec<Option<SocketId>>,
    /// Sources that may receive replies on the QUIC link.
    peers: quic::Peers,
    connections: BTreeMap<u32, Connection>,
    /// New clients without a place, the oldest first: at most a listener's
    /// backlog, and its cap per address, of each.
    waiting: Vec<Waiting>,
    next: u32,
    uplink: Option<u32>,
    /// The latest time the stack was given.
    clock: Millis,
    /// The next port an outbound connection tries, in the plan's range.
    leaves_from: u16,
    /// Connections closed to admit a new client at a cap, for the process
    /// to tell their peers.
    reclaimed: Vec<u32>,
    /// New connections refused because no place came free in time.
    refused: u64,
}

/// An endpoint in `ferrgate-proto`'s terms.
fn endpoint(endpoint: Endpoint) -> ferrgate_proto::Endpoint {
    match endpoint.address {
        IpAddress::V4(address) => {
            let mut bytes = [0; 16];
            let [a, b, c, d] = address.octets();
            for (slot, byte) in bytes.iter_mut().zip([a, b, c, d]) {
                *slot = byte;
            }
            ferrgate_proto::Endpoint {
                address: bytes,
                v6: false,
                port: endpoint.port,
            }
        }
        IpAddress::V6(address) => ferrgate_proto::Endpoint {
            address: address.octets(),
            v6: true,
            port: endpoint.port,
        },
    }
}

impl Net {
    /// Take `plan`, its stack seeded with `secret` (the kernel's random
    /// bytes, for initial sequence numbers and ports).
    ///
    /// # Errors
    ///
    /// [`PlanError`] for a listener the image does not steer, two on one
    /// port and transport, or a limit of zero.
    pub fn new(plan: Plan, secret: &[u8; 32]) -> Result<Net, PlanError> {
        for (at, listener) in plan.listeners.iter().enumerate() {
            let ports = if listener.udp {
                &plan.steered_udp
            } else {
                &plan.steered
            };
            if listener.port == 0 || !ports.contains(&listener.port) {
                return Err(PlanError::NotSteered(listener.port));
            }
            if plan
                .listeners
                .iter()
                .take(at)
                .any(|other| other.port == listener.port && other.udp == listener.udp)
            {
                return Err(PlanError::Twice(listener.port));
            }
            if listener.max_connections == 0
                || listener.max_per_address == 0
                || listener.backlog == 0
            {
                return Err(PlanError::Limit(listener.port));
            }
        }
        // Somewhere in the range, not at its start: a unit started again must
        // not meet its predecessor's connection at the far end.
        let leaves_from = plan.outbound.map_or(0, |(first, last)| {
            let ports = u64::from(last.saturating_sub(first)).saturating_add(1);
            let some = secret
                .last_chunk()
                .map_or(0, |last| u64::from_le_bytes(*last));
            let offset = some.checked_rem(ports).unwrap_or(0);
            first.saturating_add(u16::try_from(offset).unwrap_or(0))
        });
        let mut stack = Stack::new(Config {
            most_resting: RESTING,
            most_closing: CLOSING,
            ..Config::default()
        });
        stack.seed_secret(secret);
        let interface = stack.add_interface(Interface::ethernet(0, NAME, plan.mac, plan.mtu));
        let _ = stack.set_up(interface, true);
        let none = || plan.listeners.iter().map(|_| None).collect();
        let (listening, listening_six) = (none(), none());
        Ok(Net {
            stack,
            interface,
            plan,
            lease: None,
            lease_six: None,
            listening,
            listening_six,
            peers: quic::Peers::default(),
            connections: BTreeMap::new(),
            waiting: Vec::new(),
            next: 1,
            uplink: None,
            leaves_from,
            clock: 0,
            reclaimed: Vec::new(),
            refused: 0,
        })
    }

    /// The IPv4 address `netd` says the machine has now: bind the listeners to
    /// it. A different address than before drops every connection to it first.
    pub fn lease(&mut self, lease: Lease) {
        if self.lease == Some(lease) {
            return;
        }
        self.lease_gone();
        let address = IpAddress::V4(Ipv4::new(lease.address));
        let cidr = IpCidr::new(address, lease.prefix);
        if self
            .stack
            .add_address(self.interface, Address { cidr, peer: None })
            .is_err()
        {
            return;
        }
        if let Some(router) = lease.router {
            self.stack.routes_mut().add(Route {
                destination: IpCidr::new(IpAddress::V4(Ipv4::UNSPECIFIED), 0),
                gateway: Some(IpAddress::V4(Ipv4::new(router))),
                interface: self.interface,
                metric: 100,
                origin: Origin::Static,
            });
        }
        self.listening = self.listen(address, Family::V4);
        self.lease = Some(lease);
    }

    /// The same of the IPv6 address, or none: what came over IPv4 is not touched. A
    /// router that changed alone changes the route alone.
    pub fn lease_six(&mut self, lease: Option<LeaseSix>) {
        if self.lease_six == lease {
            return;
        }
        let stays = self
            .lease_six
            .zip(lease)
            .is_some_and(|(old, new)| old.address == new.address);
        if let Some(router) = self.lease_six.and_then(|old| old.router) {
            for (destination, gateway) in Self::ways_six(router) {
                let _ = self
                    .stack
                    .routes_mut()
                    .remove(destination, self.interface, gateway);
            }
        }
        if !stays {
            self.drop_connections(true);
            for socket in self.listening_six.iter_mut().filter_map(Option::take) {
                self.stack.close(socket);
            }
            if let Some(old) = self.lease_six {
                let address = IpAddress::V6(Ipv6::new(old.address));
                let _ = self.stack.remove_address(self.interface, address);
            }
        }
        self.lease_six = None;
        let Some(new) = lease else {
            return;
        };
        let address = IpAddress::V6(Ipv6::new(new.address));
        if !stays {
            let cidr = IpCidr::new(address, 128);
            let added = self
                .stack
                .add_address(self.interface, Address { cidr, peer: None });
            if added.is_err() {
                return;
            }
        }
        if let Some(router) = new.router {
            for (destination, gateway) in Self::ways_six(router) {
                self.stack.routes_mut().add(Route {
                    destination,
                    gateway,
                    interface: self.interface,
                    metric: 100,
                    origin: Origin::Static,
                });
            }
        }
        if !stays {
            self.listening_six = self.listen(address, Family::V6);
        }
        self.lease_six = lease;
    }

    /// The ways by `router`: to the link's own addresses, its own among them, directly,
    /// and everywhere through it.
    fn ways_six(router: [u8; 16]) -> [(IpCidr, Option<IpAddress>); 2] {
        let mut link = router;
        link.iter_mut().skip(8).for_each(|byte| *byte = 0);
        let to = |address, prefix| IpCidr::new(IpAddress::V6(Ipv6::new(address)), prefix);
        [
            (to(link, 64), None),
            (to([0; 16], 0), Some(IpAddress::V6(Ipv6::new(router)))),
        ]
    }

    /// Close every connection of one family, and whoever waits to be one.
    fn drop_connections(&mut self, v6: bool) {
        self.peers.forget(v6);
        let stack = &mut self.stack;
        self.connections.retain(|_, connection| {
            if connection.v6 == v6 {
                stack.close(connection.socket);
            }
            connection.v6 != v6
        });
        self.waiting.retain(|waiting| {
            if waiting.peer.v6 == v6 {
                stack.close(waiting.socket);
            }
            waiting.peer.v6 != v6
        });
    }

    /// A socket for each listener on `address`, by the plan's index.
    fn listen(&mut self, address: IpAddress, family: Family) -> Vec<Option<SocketId>> {
        let mut listening = Vec::new();
        for listener in &self.plan.listeners {
            let local = Endpoint::new(address, listener.port);
            let (socket, bound) = if listener.udp {
                let socket = self.stack.open_udp(family);
                let Some(open) = self.stack.socket_mut(socket) else {
                    self.stack.close(socket);
                    listening.push(None);
                    continue;
                };
                // Never route a reply onto the private upstreams' uplink.
                let options = open.options_mut();
                options.device = Some(self.interface);
                options.udp_dont_fragment = true;
                (socket, self.stack.bind(socket, local))
            } else {
                let socket = self.stack.open_tcp(family);
                let bound = self
                    .stack
                    .bind(socket, local)
                    .and_then(|()| self.stack.listen(socket, listener.backlog));
                (socket, bound)
            };
            if bound.is_err() {
                self.stack.close(socket);
            }
            listening.push(bound.is_ok().then_some(socket));
        }
        listening
    }

    /// The IPv4 lease ended: every connection and listener on it goes, and nothing is
    /// served there until the next.
    pub fn lease_gone(&mut self) {
        self.drop_connections(false);
        for slot in &mut self.listening {
            if let Some(socket) = slot.take() {
                self.stack.close(socket);
            }
        }
        if let Some(lease) = self.lease.take() {
            let address = IpAddress::V4(Ipv4::new(lease.address));
            let _ = self.stack.remove_address(self.interface, address);
            if let Some(router) = lease.router {
                let _ = self.stack.routes_mut().remove(
                    IpCidr::new(IpAddress::V4(Ipv4::UNSPECIFIED), 0),
                    self.interface,
                    Some(IpAddress::V4(Ipv4::new(router))),
                );
            }
        }
    }

    /// The current lease.
    #[must_use]
    pub const fn current_lease(&self) -> Option<Lease> {
        self.lease
    }

    /// A frame from the ring.
    pub fn frame_in(&mut self, frame: &[u8], now: Millis) {
        self.clock = self.clock.max(now);
        if self.lease.is_some() || self.lease_six.is_some() {
            self.stack.receive(self.interface, frame, now);
        }
    }

    /// The next frame for the ring, if any.
    pub fn frame_out(&mut self, now: Millis) -> Option<Vec<u8>> {
        self.stack.poll_transmit(now).map(|outgoing| outgoing.frame)
    }

    /// Emit a frame into an exact-sized private batch slot, or zero when idle.
    pub fn frame_into<'a>(
        &mut self,
        now: Millis,
        reserve: impl FnOnce(usize) -> Option<&'a mut [u8]>,
    ) -> Option<usize> {
        self.stack.poll_transmit_into(now, reserve)
    }

    /// When [`Net::on_timer`] and then [`Net::accept`] are next needed.
    #[must_use]
    pub fn poll_at(&self) -> Option<Millis> {
        let waiting = self.waiting.iter().map(|waiting| {
            let place = match self.place(waiting.listener, &who(&waiting.peer)) {
                Place::Free | Place::Instead(_) => self.clock,
                Place::At(at) => at,
                Place::Busy => Millis::MAX,
            };
            place.min(waiting.since.saturating_add(WAIT))
        });
        waiting.chain(self.stack.poll_at()).min()
    }

    /// Let the clock reach `now`.
    pub fn on_timer(&mut self, now: Millis) {
        self.clock = self.clock.max(now);
        self.stack.on_timer(now);
    }

    /// How many connections are open, from `address` or in all.
    fn counts(&self, listener: usize, address: &[u8; 16]) -> (usize, usize) {
        let on_listener = self
            .connections
            .values()
            .filter(|connection| connection.listener == listener);
        let mut all = 0_usize;
        let mut from = 0_usize;
        for connection in on_listener {
            all = all.saturating_add(1);
            if connection.address == *address {
                from = from.saturating_add(1);
            }
        }
        (all, from)
    }

    /// Where a new client of listener `at` from `address` would go. At the
    /// cap per address only a connection from there can give way; at the
    /// listener's, the one quiet the longest. One mid-request never does.
    fn place(&self, at: usize, address: &[u8; 16]) -> Place {
        let Some(listener) = self.plan.listeners.get(at) else {
            return Place::Busy;
        };
        let (all, from) = self.counts(at, address);
        let own = from >= listener.max_per_address;
        if !own && all < listener.max_connections {
            return Place::Free;
        }
        self.connections
            .iter()
            .filter(|(_, record)| {
                record.listener == at && !record.busy() && (!own || record.address == *address)
            })
            .min_by_key(|(_, record)| record.active)
            .map_or(Place::Busy, |(&id, record)| {
                let settled = record.active.saturating_add(SETTLE);
                if settled <= self.clock {
                    Place::Instead(id)
                } else {
                    Place::At(settled)
                }
            })
    }

    /// Give `new` its place, if there is one.
    fn admit(&mut self, new: Waiting) -> Option<Accepted> {
        match self.place(new.listener, &who(&new.peer)) {
            Place::Free => {}
            Place::Instead(id) => {
                self.close(id);
                self.reclaimed.push(id);
            }
            Place::At(_) | Place::Busy => return None,
        }
        // Each HTTP write may finish a response. Avoid holding its
        // short final segment behind the peer's delayed ACK.
        if let Some(ferrix_net::Socket::Stream(stream)) = self.stack.socket_mut(new.socket) {
            stream.connection.set_no_delay(true);
        }
        let connection = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.connections.insert(
            connection,
            Connection {
                socket: new.socket,
                listener: new.listener,
                address: who(&new.peer),
                v6: new.peer.v6,
                connecting: false,
                active: self.clock,
                last_in: self.clock,
                last_out: self.clock,
            },
        );
        Some(Accepted {
            connection,
            listener: u16::try_from(new.listener).unwrap_or(u16::MAX),
            peer: new.peer,
            local: new.local,
        })
    }

    /// Refuse a new client: counted for the log.
    fn refuse(&mut self, socket: SocketId) {
        self.refused = self.refused.saturating_add(1);
        self.stack.close(socket);
    }

    /// Whether `new` may wait: its listener's backlog, and its address's cap,
    /// bound how many do.
    fn may_wait(&self, new: &Waiting, listener: &Listener) -> bool {
        let there = self
            .waiting
            .iter()
            .filter(|other| other.listener == new.listener);
        let from = there
            .clone()
            .filter(|other| who(&other.peer) == who(&new.peer));
        there.count() < listener.backlog && from.count() < listener.max_per_address
    }

    /// The next connection a listener accepted within its limits, if any.
    /// One past a limit waits up to [`WAIT`] for a place, then is refused.
    pub fn accept(&mut self) -> Option<Accepted> {
        let mut index = 0;
        while let Some(&waiting) = self.waiting.get(index) {
            if let Some(accepted) = self.admit(waiting) {
                self.waiting.remove(index);
                return Some(accepted);
            }
            if waiting.since.saturating_add(WAIT) <= self.clock {
                self.waiting.remove(index);
                self.refuse(waiting.socket);
            } else {
                index = index.saturating_add(1);
            }
        }
        let both = [&self.listening, &self.listening_six];
        let both = both.map(|listening| listening.iter().copied().enumerate().collect::<Vec<_>>());
        for (at, listening) in both.into_iter().flatten() {
            let Some(listening) = listening else {
                continue;
            };
            let listener = *self.plan.listeners.get(at)?;
            if listener.udp {
                continue;
            }
            while let Ok(socket) = self.stack.accept(listening) {
                let (Some(remote), Some(local)) = (
                    self.stack.remote_endpoint(socket),
                    self.stack.local_endpoint(socket),
                ) else {
                    self.stack.close(socket);
                    continue;
                };
                let new = Waiting {
                    socket,
                    listener: at,
                    peer: endpoint(remote),
                    local: endpoint(local),
                    since: self.clock,
                };
                if let Some(accepted) = self.admit(new) {
                    return Some(accepted);
                }
                if self.may_wait(&new, &listener) {
                    self.waiting.push(new);
                } else {
                    self.refuse(socket);
                }
            }
        }
        None
    }

    /// Read what `connection`'s client sent into `into`.
    pub fn read(&mut self, connection: u32, into: &mut [u8]) -> Read {
        let Some(record) = self.connections.get(&connection) else {
            return Read::Failed;
        };
        // A socket still connecting reads as ended in ferrix-net.
        if record.connecting {
            return Read::Empty;
        }
        match self.stack.recv(record.socket, into, false) {
            Ok(received) if received.bytes > 0 => {
                let clock = self.clock;
                if let Some(record) = self.connections.get_mut(&connection) {
                    record.active = clock;
                    record.last_in = clock.max(record.last_out.saturating_add(1));
                }
                Read::Bytes(received.bytes)
            }
            Ok(_) => Read::Ended,
            Err(Error::WouldBlock) => Read::Empty,
            Err(_) => Read::Failed,
        }
    }

    /// Send what it can of `bytes` to `connection`'s client: how many it
    /// took, `None` when the connection is gone.
    pub fn write(&mut self, connection: u32, bytes: &[u8], now: Millis) -> Option<usize> {
        self.clock = self.clock.max(now);
        let record = self.connections.get_mut(&connection)?;
        match self.stack.send(record.socket, bytes, None, now) {
            Ok(taken) => {
                if taken > 0 {
                    record.active = now;
                    record.last_out = now.max(record.last_in);
                }
                Some(taken)
            }
            Err(Error::WouldBlock) => Some(0),
            Err(_) => None,
        }
    }

    /// End `connection`: the stack closes it as TCP does, sending what is
    /// queued first.
    pub fn close(&mut self, connection: u32) {
        if let Some(record) = self.connections.remove(&connection) {
            self.stack.close(record.socket);
        }
    }

    /// Bring up the uplink with its fixed address (the stack adds the
    /// on-link route to its network). Whether it is up.
    pub fn uplink(&mut self, uplink: Uplink) -> bool {
        if self.uplink.is_some() {
            return false;
        }
        let interface =
            self.stack
                .add_interface(Interface::ethernet(1, UPLINK, uplink.mac, self.plan.mtu));
        let _ = self.stack.set_up(interface, true);
        let address = IpAddress::V4(Ipv4::new(uplink.address));
        if self
            .stack
            .add_address(
                interface,
                Address {
                    cidr: IpCidr::new(address, uplink.prefix),
                    peer: None,
                },
            )
            .is_err()
        {
            return false;
        }
        self.uplink = Some(interface);
        true
    }

    /// A frame from the uplink's wire.
    pub fn uplink_frame_in(&mut self, frame: &[u8], now: Millis) {
        if let Some(interface) = self.uplink {
            self.stack.receive(interface, frame, now);
        }
    }

    /// The next frame to send, and whether it goes out of the uplink.
    pub fn transmit(&mut self, now: Millis) -> Option<(bool, Vec<u8>)> {
        self.stack
            .poll_transmit(now)
            .map(|outgoing| (Some(outgoing.interface) == self.uplink, outgoing.frame))
    }

    /// Open a connection to `to`, if it is one of the plan's upstreams: its
    /// id. It reads empty until [`Net::connected`] says it is established.
    ///
    /// # Errors
    ///
    /// [`ConnectError::NotAnUpstream`] for anything else; the stack's
    /// refusal.
    pub fn connect(
        &mut self,
        to: ferrgate_proto::Endpoint,
        now: Millis,
    ) -> Result<u32, ConnectError> {
        if to.v6 || !self.plan.upstreams.contains(&to) {
            return Err(ConnectError::NotAnUpstream);
        }
        let [a, b, c, d, ..] = to.address;
        let remote = Endpoint::new(IpAddress::V4(Ipv4::new([a, b, c, d])), to.port);
        self.clock = self.clock.max(now);
        let socket = self.stack.open_tcp(Family::V4);
        if !self.bind_outbound(socket) || self.stack.connect(socket, remote, now).is_err() {
            self.stack.close(socket);
            return Err(ConnectError::Stack);
        }
        let connection = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        self.connections.insert(
            connection,
            Connection {
                socket,
                listener: OUTBOUND,
                address: to.address,
                v6: false,
                connecting: true,
                active: now,
                last_in: now,
                last_out: now,
            },
        );
        Ok(connection)
    }

    /// Bind `socket` to the next free port of the plan's outbound range:
    /// whether it has one, or needs none.
    fn bind_outbound(&mut self, socket: SocketId) -> bool {
        let Some((first, last)) = self.plan.outbound else {
            return true;
        };
        for _ in first..=last {
            let port = self.leaves_from.clamp(first, last);
            self.leaves_from = if port == last {
                first
            } else {
                port.saturating_add(1)
            };
            let local = Endpoint::new(IpAddress::V4(Ipv4::UNSPECIFIED), port);
            if self.stack.bind(socket, local).is_ok() {
                return true;
            }
        }
        false
    }

    /// The upstreams from here on: a unit that looks its upstream's name up
    /// learns its address after it started. Open connections stay.
    pub fn set_upstreams(&mut self, upstreams: Vec<ferrgate_proto::Endpoint>) {
        self.plan.upstreams = upstreams;
    }

    /// An outbound connection that settled: established, with the address
    /// it left from, or failed (`None`, and it is gone).
    pub fn connected(&mut self) -> Option<(u32, Option<ferrgate_proto::Endpoint>)> {
        // A connecting socket reads as ready (ferrix-net answers a read at
        // once), so only writable, an error or a hangup settles it.
        let (&id, record) = self.connections.iter_mut().find(|(_, record)| {
            let ready = self.stack.readiness(record.socket);
            record.connecting && (ready.writable || ready.error || ready.hangup)
        })?;
        let ready = self.stack.readiness(record.socket);
        let local = self.stack.local_endpoint(record.socket);
        if ready.writable && !ready.error {
            record.connecting = false;
            return Some((id, local.map(endpoint)));
        }
        self.close(id);
        Some((id, None))
    }

    /// Close every connection no byte has moved on, either way, for `limit`
    /// by `now`: one whose client went quiet in its handshake or request, or
    /// whose ends were never both closed by the processes behind it. Each
    /// held a place in its listener's and its address's counts until then.
    /// Answers their ids, for the process to tell their peers.
    pub fn idle(&mut self, now: Millis, limit: Millis) -> Vec<u32> {
        self.idle_except(now, limit, None)
    }

    /// The caller enforces a separate deadline for one outbound TLS stream.
    pub fn idle_except(&mut self, now: Millis, limit: Millis, stream: Option<u32>) -> Vec<u32> {
        self.clock = self.clock.max(now);
        let clock = self.clock;
        let quiet: Vec<u32> = self
            .connections
            .iter()
            .filter(|(id, record)| {
                if record.listener == OUTBOUND && stream == Some(**id) {
                    return false;
                }
                let quiet = clock.saturating_sub(record.active);
                // A keep-alive connection the server answered last waits its
                // listener's idle timeout; any other, `limit`.
                let idle = self
                    .plan
                    .listeners
                    .get(record.listener)
                    .filter(|_| !record.busy())
                    .map_or(limit, |listener| listener.idle.min(limit));
                quiet >= idle
            })
            .map(|(&id, _)| id)
            .collect();
        for &id in &quiet {
            self.close(id);
        }
        quiet
    }

    /// The connections closed to admit new clients since last asked.
    pub fn reclaimed(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.reclaimed)
    }

    /// How many new connections were refused, no place free in time.
    #[must_use]
    pub const fn refused(&self) -> u64 {
        self.refused
    }

    /// Components of the legacy no_socket counter.
    #[must_use]
    pub fn unmatched_reasons(&self) -> [u64; 6] {
        let c = self.stack.counters();
        [
            c.tcp_unmatched,
            c.tcp_backlog,
            c.tcp_charge,
            c.udp_unbound,
            c.icmp_unmatched,
            c.other_protocol,
        ]
    }
    /// Receive drops by reason, excluding driver queues.
    #[must_use]
    pub fn packet_drops(&self) -> [u64; 3] {
        let c = self.stack.counters();
        [c.no_socket, c.malformed, c.not_ours]
    }
    /// Connection requests answered with a SYN cookie, since as many waited as
    /// may, and how many of those became connections.
    #[must_use]
    pub const fn cookies(&self) -> [u64; 2] {
        let c = self.stack.counters();
        [c.cookies_sent, c.cookies_taken]
    }
    /// Account for the stack's streams without building a second socket table.
    /// Each stream belongs to one queue, an open connection, or TCP teardown.
    /// A failed handshake left in the table after losing its listener shows
    /// up in the remainder even though it never reached `accept`.
    #[must_use]
    pub fn tcp_memory(&self) -> TcpMemory {
        use ferrix_net::Socket;
        use ferrix_net::socket::StreamSocket;

        let count = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        let mut sample = TcpMemory {
            pending: count(self.waiting.len()),
            ..TcpMemory::default()
        };
        for (_, socket) in self.stack.sockets() {
            match socket {
                Socket::Listen(queue) => {
                    sample.pending = sample
                        .pending
                        .saturating_add(count(queue.pending.len()))
                        .saturating_add(count(queue.ready.len()));
                }
                Socket::Stream(stream) => {
                    sample.streams = sample.streams.saturating_add(1);
                    sample.closing = sample.closing.saturating_add(u64::from(stream.closing));
                    sample.rx_queued = sample
                        .rx_queued
                        .saturating_add(count(stream.connection.receive_queued()));
                    sample.tx_queued = sample
                        .tx_queued
                        .saturating_add(count(stream.connection.send_queued()));
                }
                _ => {}
            }
        }
        sample.unaccounted = sample
            .streams
            .saturating_sub(count(self.open()))
            .saturating_sub(sample.pending)
            .saturating_sub(sample.closing);
        let layout = core::alloc::Layout::new::<StreamSocket>();
        if let Some((_, block)) = ferrgate_heap::class_of(layout.size(), layout.align()) {
            sample.unaccounted_bytes = sample.unaccounted.saturating_mul(count(block));
        }
        sample
    }

    /// How many connections are open.
    #[must_use]
    pub fn open(&self) -> usize {
        self.connections.len()
    }
}

#[cfg(test)]
mod tests;
