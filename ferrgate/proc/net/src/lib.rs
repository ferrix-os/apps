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

use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec::Vec;

use ferrix_net::iface::Address;
use ferrix_net::route::Origin;
use ferrix_net::{
    Config, Endpoint, Error, Family, Interface, IpAddress, IpCidr, Ipv4, Millis, Route, SocketId,
    Stack,
};

/// The most heap one connection's waiting bytes may hold (its peer's
/// records not yet taken into TCP's send queue, in [`PIECE`]s). Past it the connection is
/// reset: a client that reads nothing while it asks for more can no longer
/// grow fg-net's heap (finding FG-F1, the N150's `memory allocation of
/// 2097152 bytes failed`).
pub const MOST_UNSENT: usize = 1_048_576;
/// The most heap every connection's waiting bytes may hold together,
/// bounded well below the unit's 32 MiB.
pub const MOST_UNSENT_ALL: usize = MOST_UNSENT.saturating_mul(8);

/// Why bytes were not taken into an [`Outbox`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// The connection's own bound, [`MOST_UNSENT`].
    Connection,
    /// Every connection's together, [`MOST_UNSENT_ALL`].
    All,
    /// The heap refused the room.
    Heap,
}

/// The size of an [`Outbox`]'s pieces: each a heap class exactly
/// (`ferrgate-heap` rounds a request up to a power of two), so what an
/// outbox holds of the heap is its pieces' count times this.
pub const PIECE: usize = 16_384;

/// A connection's bytes from its peer waiting for the stack, kept in pieces
/// of [`PIECE`] bytes, filled in order, so no allocation grows past a piece
/// and the heap it holds is counted exactly; bounded by [`MOST_UNSENT`].
#[derive(Debug, Default)]
pub struct Outbox {
    pieces: VecDeque<Vec<u8>>,
    /// Bytes of the first piece already sent.
    sent: usize,
    held: usize,
}

impl Outbox {
    /// Take `bytes`, given `all` bytes of the heap already held by every
    /// connection's outbox.
    ///
    /// # Errors
    ///
    /// [`Full`] past a bound or when the heap refuses: nothing is taken.
    pub fn push(&mut self, bytes: &[u8], all: usize) -> Result<(), Full> {
        if bytes.is_empty() {
            return Ok(());
        }
        let room = self
            .pieces
            .back()
            .map_or(0, |piece| PIECE.saturating_sub(piece.len()));
        let more = bytes.len().saturating_sub(room).div_ceil(PIECE);
        let grows = more.saturating_mul(PIECE);
        if self.heap().saturating_add(grows) > MOST_UNSENT {
            return Err(Full::Connection);
        }
        if all.saturating_add(grows) > MOST_UNSENT_ALL {
            return Err(Full::All);
        }
        self.pieces.try_reserve(more).map_err(|_| Full::Heap)?;
        let mut fresh: Vec<Vec<u8>> = Vec::new();
        fresh.try_reserve_exact(more).map_err(|_| Full::Heap)?;
        for _ in 0..more {
            let mut piece = Vec::new();
            piece.try_reserve_exact(PIECE).map_err(|_| Full::Heap)?;
            fresh.push(piece);
        }
        let (first, rest) = bytes.split_at(room.min(bytes.len()));
        if let Some(piece) = self.pieces.back_mut() {
            piece.extend_from_slice(first);
        }
        for (piece, chunk) in fresh.iter_mut().zip(rest.chunks(PIECE)) {
            piece.extend_from_slice(chunk);
        }
        self.pieces.extend(fresh);
        self.held = self.held.saturating_add(bytes.len());
        Ok(())
    }

    /// The heap it holds: its pieces.
    #[must_use]
    pub fn heap(&self) -> usize {
        self.pieces.len().saturating_mul(PIECE)
    }

    /// The next bytes to send: the rest of the first piece.
    #[must_use]
    pub fn front(&self) -> &[u8] {
        self.pieces
            .front()
            .and_then(|piece| piece.get(self.sent..))
            .unwrap_or(&[])
    }

    /// `taken` bytes of [`Outbox::front`] were sent.
    pub fn sent(&mut self, taken: usize) {
        let taken = taken.min(self.front().len());
        self.sent = self.sent.saturating_add(taken);
        self.held = self.held.saturating_sub(taken);
        if self
            .pieces
            .front()
            .is_some_and(|piece| self.sent >= piece.len())
        {
            self.pieces.pop_front();
            self.sent = 0;
        }
    }

    /// Bytes held.
    #[must_use]
    pub const fn held(&self) -> usize {
        self.held
    }

    /// Whether nothing is held.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.held == 0
    }

    /// Drop everything held.
    pub fn clear(&mut self) {
        self.pieces = VecDeque::new();
        self.sent = 0;
        self.held = 0;
    }
}

/// The interface's name inside the stack.
const NAME: &[u8] = b"wire0";
/// The uplink's interface name.
const UPLINK: &[u8] = b"wire1";

/// A listener of the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    /// Its TCP port: one the image steers to the unit.
    pub port: u16,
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
    /// The listeners, in the plan's order: a listener's index is its id.
    pub listeners: Vec<Listener>,
    /// The upstreams outbound connections may go to, and nothing else
    /// (`docs/PROCESSES.md` §3.3: an outbound connection is a capability).
    pub upstreams: Vec<ferrgate_proto::Endpoint>,
}

/// Why a plan is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    /// A listener on a port the image does not steer to the unit.
    NotSteered(u16),
    /// Two listeners on one port.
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
    address: [u8; 16],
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

/// The listener index of an outbound connection.
const OUTBOUND: usize = usize::MAX;

/// `fg-net`'s state.
pub struct Net {
    stack: Stack,
    interface: u32,
    plan: Plan,
    lease: Option<Lease>,
    listening: Vec<Option<SocketId>>,
    connections: BTreeMap<u32, Connection>,
    next: u32,
    uplink: Option<u32>,
    /// The latest time the stack was given.
    clock: Millis,
    /// Connections closed to admit a new client at a cap, for the process
    /// to tell their peers.
    reclaimed: Vec<u32>,
    /// New connections refused because every place was busy.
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
    /// Take `plan`, its stack seeded with `seed` (the kernel's random
    /// bytes, for initial sequence numbers and ports).
    ///
    /// # Errors
    ///
    /// [`PlanError`] for a listener the image does not steer, two on one
    /// port, or a limit of zero.
    pub fn new(plan: Plan, seed: u64) -> Result<Net, PlanError> {
        for (at, listener) in plan.listeners.iter().enumerate() {
            if !plan.steered.contains(&listener.port) {
                return Err(PlanError::NotSteered(listener.port));
            }
            if plan
                .listeners
                .iter()
                .take(at)
                .any(|other| other.port == listener.port)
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
        let mut stack = Stack::new(Config::default());
        stack.seed(seed);
        let interface = stack.add_interface(Interface::ethernet(0, NAME, plan.mac, plan.mtu));
        let _ = stack.set_up(interface, true);
        let listening = plan.listeners.iter().map(|_| None).collect();
        Ok(Net {
            stack,
            interface,
            plan,
            lease: None,
            listening,
            connections: BTreeMap::new(),
            next: 1,
            uplink: None,
            clock: 0,
            reclaimed: Vec::new(),
            refused: 0,
        })
    }

    /// The address `netd` says the machine has now: bind the listeners to
    /// it. A different address than before drops every connection first.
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
        for (slot, listener) in self.listening.iter_mut().zip(&self.plan.listeners) {
            let socket = self.stack.open_tcp(Family::V4);
            let bound = self
                .stack
                .bind(socket, Endpoint::new(address, listener.port))
                .and_then(|()| self.stack.listen(socket, listener.backlog));
            if bound.is_ok() {
                *slot = Some(socket);
            } else {
                self.stack.close(socket);
            }
        }
        self.lease = Some(lease);
    }

    /// The lease ended: every connection and listener goes, and nothing is
    /// served until the next.
    pub fn lease_gone(&mut self) {
        let connections = core::mem::take(&mut self.connections);
        for connection in connections.values() {
            self.stack.close(connection.socket);
        }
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
        if self.lease.is_some() {
            self.stack.receive(self.interface, frame, now);
        }
    }

    /// The next frame for the ring, if any.
    pub fn frame_out(&mut self, now: Millis) -> Option<Vec<u8>> {
        self.stack.poll_transmit(now).map(|outgoing| outgoing.frame)
    }

    /// When the stack next needs [`Net::on_timer`].
    #[must_use]
    pub fn poll_at(&self) -> Option<Millis> {
        self.stack.poll_at()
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

    /// The next connection a listener accepted within its limits, if any;
    /// those past a limit are closed at once.
    pub fn accept(&mut self) -> Option<Accepted> {
        for at in 0..self.listening.len() {
            let Some(Some(listening)) = self.listening.get(at).copied() else {
                continue;
            };
            let listener = *self.plan.listeners.get(at)?;
            while let Ok(socket) = self.stack.accept(listening) {
                let (Some(remote), Some(local)) = (
                    self.stack.remote_endpoint(socket),
                    self.stack.local_endpoint(socket),
                ) else {
                    self.stack.close(socket);
                    continue;
                };
                let peer = endpoint(remote);
                let (all, from) = self.counts(at, &peer.address);
                let full = all >= listener.max_connections;
                if (full || from >= listener.max_per_address)
                    && !self.reclaim(at, (!full).then_some(peer.address))
                {
                    // Every place is busy: refused, and counted for the log.
                    self.refused = self.refused.saturating_add(1);
                    self.stack.close(socket);
                    continue;
                }
                let connection = self.next;
                self.next = self.next.wrapping_add(1).max(1);
                self.connections.insert(
                    connection,
                    Connection {
                        socket,
                        listener: at,
                        address: peer.address,
                        connecting: false,
                        active: self.clock,
                        last_in: self.clock,
                        last_out: self.clock,
                    },
                );
                return Some(Accepted {
                    connection,
                    listener: u16::try_from(at).unwrap_or(u16::MAX),
                    peer,
                    local: endpoint(local),
                });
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
        if self.stack.connect(socket, remote, now).is_err() {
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
                connecting: true,
                active: now,
                last_in: now,
                last_out: now,
            },
        );
        Ok(connection)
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
        self.clock = self.clock.max(now);
        let clock = self.clock;
        let quiet: Vec<u32> = self
            .connections
            .iter()
            .filter(|(_, record)| {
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

    /// Close the oldest idle connection (no request in flight) of listener
    /// `at`, from `address` when the per-address cap is the full one, to
    /// admit a new client: whether one was. A connection mid-request is
    /// never taken.
    fn reclaim(&mut self, at: usize, address: Option<[u8; 16]>) -> bool {
        let oldest = self
            .connections
            .iter()
            .filter(|(_, record)| {
                record.listener == at
                    && !record.busy()
                    && address.is_none_or(|address| record.address == address)
            })
            .min_by_key(|(_, record)| record.last_in.max(record.last_out))
            .map(|(&id, _)| id);
        let Some(id) = oldest else {
            return false;
        };
        self.close(id);
        self.reclaimed.push(id);
        true
    }

    /// The connections closed to admit new clients since last asked.
    pub fn reclaimed(&mut self) -> Vec<u32> {
        core::mem::take(&mut self.reclaimed)
    }

    /// How many new connections were refused, every place busy.
    #[must_use]
    pub const fn refused(&self) -> u64 {
        self.refused
    }

    /// How many connections are open.
    #[must_use]
    pub fn open(&self) -> usize {
        self.connections.len()
    }
}

#[cfg(test)]
mod tests;
