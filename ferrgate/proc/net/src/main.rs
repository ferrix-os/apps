//! `fg-net` (`docs/PROCESSES.md` §3.3): a unit of the service running
//! Ferrix's own TCP/IP stack. Frames come and go on netd's steered ring
//! (its `net` end, NS-6a), at the address of netd's DHCP lease; or, in a
//! test with no declared ports, on a `wire` link to a client unit in netd's
//! place, at a fixed test address. A TLS listener's connections go to `fg-tls` on the rings of the
//! `cipher` link, each announced with an `Accepted`; a cleartext listener's
//! to `fg-http` on the `clear` link, with an `Opened` whose `tls` is false.
//!
//! With a `sock` link, `fg-proxy` asks it for outbound connections with
//! `Connect`, to the plan's upstreams alone; their bytes go on that link's
//! rings. The upstreams are on an `uplink` wire with a fixed address until
//! netd routes outbound connections.
//!
//! Its listeners and upstreams are the plan's: the configuration handed to
//! it as a data file, validated whole at its start (a listener on a port
//! the image does not steer is refused, and so is the start).

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_net::{ConnectError, Lease, Listener, Net, Outbox, Plan, Read, Uplink};
use ferrgate_proto::{Alpn, Endpoint, MOST, Message, Name, Why, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Bell, Joined, Unit, join, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;

mod ring;

use ring::Ring;

ferrix_rt::entry!(main);

/// Each ring's capacity.
const RING: usize = 65_536;
/// fg-net's MAC on the wire.
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x00, 0x00, 0x0F];
/// The fixed test lease.
const ADDRESS: [u8; 4] = [10, 0, 2, 15];
/// The uplink: its MAC, its address on the upstreams' network.
const UPLINK: Uplink = Uplink {
    mac: [0x52, 0x54, 0x00, 0x00, 0x01, 0x0F],
    address: [10, 0, 3, 15],
    prefix: 24,
};
/// The longest sleep with nothing to do: a frame or a peer's bell wakes it
/// before.
const CEILING: u64 = 1_000_000_000;
/// The largest frame.
const FRAME: usize = 2048;
/// How long a connection may move no byte either way before it is closed,
/// milliseconds: a client quiet in its handshake or between requests, or a
/// connection whose processes never both ended it (`Net::idle`).
const IDLE: u64 = 60_000;

/// A connection's state on its peer's rings.
#[derive(Default)]
struct Flow {
    /// Bytes from the peer not yet taken by the stack, bounded.
    to_network: Outbox,
    /// Reset for holding more than its bound: closed with `Refused`.
    overflowed: bool,
    /// The peer ended it: close once `to_network` is sent.
    ended: bool,
    /// The network's side ended: nothing more to read.
    network_done: bool,
}

/// A process on rings: the next one (fg-tls or fg-http) or fg-proxy.
struct Peer {
    link: Channel<Kernel>,
    rings: Joined,
    flows: BTreeMap<u32, Flow>,
    /// fg-proxy's ids for its outbound connections, by fg-net's.
    ids: BTreeMap<u32, u32>,
    /// Connections reset for holding too much unsent.
    overflows: u64,
}

impl Peer {
    /// Join `link`'s rings.
    fn join(link: Channel<Kernel>) -> Result<Peer, &'static str> {
        let rings = join(&link, RING)?;
        Ok(Peer {
            link,
            rings,
            flows: BTreeMap::new(),
            ids: BTreeMap::new(),
            overflows: 0,
        })
    }

    /// The peer's id for fg-net's connection `id`.
    fn theirs(&self, id: u32) -> u32 {
        self.ids.get(&id).copied().unwrap_or(id)
    }

    /// fg-net's connection for the peer's id `theirs`.
    fn ours(&self, theirs: u32) -> Option<u32> {
        if self.ids.is_empty() {
            return Some(theirs);
        }
        self.ids
            .iter()
            .find(|&(_, &id)| id == theirs)
            .map(|(&ours, _)| ours)
    }

    /// The network's bytes to the peer's rings.
    fn network_bytes(&mut self, net: &mut Net, chunk: &mut [u8]) -> bool {
        let mut moved = false;
        let mut outgoing = self.rings.outgoing();
        let ids: Vec<u32> = self.flows.keys().copied().collect();
        for id in ids {
            let theirs = self.theirs(id);
            let Some(flow) = self.flows.get_mut(&id) else {
                continue;
            };
            if flow.network_done {
                continue;
            }
            if self.rings.writer.room(&outgoing).unwrap_or(0) < MOST_PAYLOAD.saturating_add(64) {
                break;
            }
            let (kind, length) = match net.read(id, chunk) {
                Read::Bytes(length) => (Kind::Data, length),
                Read::Ended => (Kind::End, 0),
                Read::Failed => (Kind::Reset, 0),
                Read::Empty => continue,
            };
            moved = true;
            flow.network_done = kind != Kind::Data;
            flow.ended |= kind == Kind::Reset;
            let payload = chunk.get(..length).unwrap_or(&[]);
            let _ = self.rings.writer.send(&mut outgoing, theirs, kind, payload);
        }
        moved
    }

    /// The peer's records into its flows; `all` is every flow's unsent
    /// bytes. A flow past its bound, or past every flow's, is reset and
    /// its bytes dropped (`Outbox`, finding FG-F1).
    fn records_in(&mut self, record: &mut [u8; MOST_PAYLOAD], all: &mut usize) -> bool {
        let mut moved = false;
        let mut incoming = self.rings.incoming();
        let pressed = self.rings.reader.pressed(&incoming).unwrap_or(false);
        while let Ok(Some(got)) = self.rings.reader.receive(&mut incoming, record) {
            moved = true;
            let Some(id) = self.ours(got.connection) else {
                continue;
            };
            let Some(flow) = self.flows.get_mut(&id) else {
                continue;
            };
            if flow.overflowed {
                continue;
            }
            if got.kind == Kind::Data {
                let bytes = record.get(..got.length).unwrap_or(&[]);
                let before = flow.to_network.heap();
                match flow.to_network.push(bytes, *all) {
                    Ok(()) => {
                        *all = all.saturating_add(flow.to_network.heap().saturating_sub(before));
                    }
                    Err(_) => {
                        *all = all.saturating_sub(before);
                        flow.to_network.clear();
                        flow.overflowed = true;
                        flow.ended = true;
                        self.overflows = self.overflows.saturating_add(1);
                    }
                }
            } else {
                flow.ended = true;
            }
        }
        // Room is free in a ring that was full: the writer's bell.
        if pressed && moved {
            ring(&self.link);
        }
        moved
    }

    /// The flows' bytes to the network; ended flows closed.
    fn records_out(&mut self, net: &mut Net, millis: u64, all: &mut usize) -> bool {
        let mut moved = false;
        let mut done = Vec::new();
        for (id, flow) in &mut self.flows {
            while !flow.to_network.is_empty() {
                match net.write(*id, flow.to_network.front(), millis) {
                    Some(0) => break,
                    Some(taken) => {
                        moved = true;
                        let before = flow.to_network.heap();
                        flow.to_network.sent(taken);
                        *all = all.saturating_sub(before.saturating_sub(flow.to_network.heap()));
                    }
                    None => {
                        *all = all.saturating_sub(flow.to_network.heap());
                        flow.to_network.clear();
                        flow.ended = true;
                    }
                }
            }
            if flow.ended && flow.to_network.is_empty() {
                done.push((*id, flow.overflowed));
            }
        }
        for (id, overflowed) in done {
            moved = true;
            net.close(id);
            self.flows.remove(&id);
            let theirs = self.theirs(id);
            self.ids.remove(&id);
            send(
                &self.link,
                &Message::Closed {
                    connection: theirs,
                    why: if overflowed {
                        Why::Refused
                    } else {
                        Why::Finished
                    },
                },
            );
        }
        moved
    }

    /// Mark a connection the peer reset.
    fn reset(&mut self, theirs: u32) {
        if let Some(id) = self.ours(theirs)
            && let Some(flow) = self.flows.get_mut(&id)
        {
            flow.ended = true;
        }
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-net: {why}");
            return 1;
        }
    };
    let Some(config) = ferrgate_unit::plan(&unit, "fg-net") else {
        return 7;
    };
    let Ok(mut bell) = Bell::new(5) else {
        ferrix_rt::notice!("fg-net: no bell");
        return 5;
    };
    let tls_of: Vec<bool> = config
        .listeners
        .iter()
        .map(|listener| listener.tls)
        .collect();
    // A TLS listener's connections go to fg-tls on the `cipher` link, a
    // cleartext listener's to fg-http on the `clear` link.
    let cipher = match peer(&mut unit, "cipher", tls_of.contains(&true)) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
    let plain = match peer(&mut unit, "clear", tls_of.contains(&false)) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
    let upstreams: Vec<Endpoint> = ferrgate_unit::config::upstream(&config)
        .map(|([a, b, c, d], port, _)| Endpoint {
            address: [a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            v6: false,
            port,
        })
        .into_iter()
        .collect();
    // fg-proxy's outbound connections, when the plan has an upstream.
    let (sock, uplink) = if upstreams.is_empty() {
        (None, None)
    } else {
        match (unit.end("sock"), unit.end("uplink")) {
            (Some(sock), Some(uplink)) => match Peer::join(sock) {
                Ok(peer) => (Some(peer), Some(uplink)),
                Err(why) => {
                    ferrix_rt::notice!("fg-net: sock rings: {why}");
                    return 3;
                }
            },
            _ => {
                ferrix_rt::notice!(
                    "fg-net: the plan has an upstream, and no `sock` or `uplink` link"
                );
                return 2;
            }
        }
    };
    // After its peers are joined, which wait for it no longer than their
    // own patience.
    // The real network when the service declared ports (its `net` end,
    // netd's), else a test's `wire` in netd's place.
    let wire = match unit.net_end() {
        Some(end) => match Ring::take(end, bell.port()) {
            Ok(ring) => Wire::Netd(Box::new(ring)),
            Err(why) => {
                ferrix_rt::notice!("fg-net: {why}");
                return 2;
            }
        },
        None => match unit.end("wire") {
            Some(wire) => Wire::Test(wire),
            None => {
                ferrix_rt::notice!("fg-net: no `net` end and no `wire` link");
                return 2;
            }
        },
    };
    let plan = Plan {
        mac: match &wire {
            Wire::Netd(ring) => ring.mac,
            Wire::Test(_) => MAC,
        },
        mtu: match &wire {
            Wire::Netd(ring) => ring.mtu,
            Wire::Test(_) => 1500,
        },
        steered: ferrgate_unit::config::STEERED.to_vec(),
        listeners: config
            .listeners
            .iter()
            .map(|listener| Listener {
                port: listener.port,
                max_connections: usize::try_from(listener.max_connections).unwrap_or(usize::MAX),
                max_per_address: usize::try_from(listener.max_connections_per_ip)
                    .unwrap_or(usize::MAX),
                backlog: 16,
                idle: u64::from(listener.idle_timeout).saturating_mul(1_000),
            })
            .collect(),
        upstreams,
    };
    let ports: Vec<u16> = plan
        .listeners
        .iter()
        .map(|listener| listener.port)
        .collect();
    let Ok(mut net) = Net::new(plan, now()) else {
        ferrix_rt::notice!("fg-net: the plan was refused");
        return 4;
    };
    // netd's lease comes as ADDRESS; a test's wire has a fixed one.
    if matches!(wire, Wire::Test(_)) {
        net.lease(Lease {
            address: ADDRESS,
            prefix: 24,
            router: None,
        });
    }
    if uplink.is_some() && !net.uplink(UPLINK) {
        ferrix_rt::notice!("fg-net: the uplink did not come up");
        return 4;
    }
    ferrix_rt::notice!(
        "fg-net start {}: the plan's listeners at {ports:?} on {}{}",
        unit.generation,
        match &wire {
            Wire::Netd(_) => "netd's ring, at its lease's address",
            Wire::Test(_) => "a test's wire, at 10.0.2.15",
        },
        if sock.is_some() {
            "; fg-proxy's outbound to the plan's upstream alone, from 10.0.3.15"
        } else {
            ""
        }
    );
    let Ok(record): Result<Box<[u8; MOST_PAYLOAD]>, _> =
        vec![0_u8; MOST_PAYLOAD].into_boxed_slice().try_into()
    else {
        return 5;
    };
    let mut state = State {
        net,
        cipher,
        plain,
        tls_of,
        sock,
        wire,
        uplink,
        frame: vec![0_u8; FRAME],
        chunk: vec![0_u8; MOST_PAYLOAD],
        record,
        refused_said: 0,
        refused_at: 0,
        overflows_said: 0,
        heap_said: 0,
        heap_at: 0,
    };
    loop {
        let millis = now().checked_div(1_000_000).unwrap_or(0);
        let moved = match state.turn(millis) {
            Ok(moved) => moved,
            Err(why) => {
                ferrix_rt::notice!("fg-net: {why}");
                return 6;
            }
        };
        if !moved {
            // Until a frame or a peer's bell, the stack's next timer, or the
            // ceiling.
            let timer = state.net.poll_at().map_or(CEILING, |at| {
                at.saturating_sub(millis).saturating_mul(1_000_000)
            });
            // netd's ring: no sleep if it has completed something already.
            if let Wire::Netd(ring) = &mut state.wire
                && ring.pending()
            {
                continue;
            }
            let links = state.links();
            bell.wait(
                &links,
                now().saturating_add(timer.clamp(1_000_000, CEILING)),
            );
            if let Wire::Netd(ring) = &mut state.wire {
                ring.woke();
            }
        }
    }
}

/// The peer on link `name`, joined, when the plan needs it.
fn peer(unit: &mut Unit, name: &str, needed: bool) -> Result<Option<Peer>, i32> {
    if !needed {
        return Ok(None);
    }
    let Some(link) = unit.end(name) else {
        ferrix_rt::notice!("fg-net: the plan's listeners need a `{name}` link");
        return Err(2);
    };
    match Peer::join(link) {
        Ok(peer) => Ok(Some(peer)),
        Err(why) => {
            ferrix_rt::notice!("fg-net: {name} rings: {why}");
            Err(3)
        }
    }
}

/// Where frames come and go.
enum Wire {
    /// A test's client unit, in netd's place.
    Test(Channel<Kernel>),
    /// netd's ring (NS-6a).
    Netd(Box<Ring>),
}

/// The process's state.
struct State {
    net: Net,
    /// fg-tls, for the TLS listeners.
    cipher: Option<Peer>,
    /// fg-http, for the cleartext listeners.
    plain: Option<Peer>,
    /// Whether each listener, by the plan's index, is TLS.
    tls_of: Vec<bool>,
    sock: Option<Peer>,
    wire: Wire,
    uplink: Option<Channel<Kernel>>,
    frame: Vec<u8>,
    chunk: Vec<u8>,
    record: Box<[u8; MOST_PAYLOAD]>,
    /// Refusals already said, and when the next line may be.
    refused_said: u64,
    refused_at: u64,
    /// Overflow resets already said.
    overflows_said: u64,
    /// The heap's high water last said, and when the next line may be.
    heap_said: usize,
    heap_at: u64,
}

impl State {
    /// The wire's channel: a test's wire, or netd's end.
    fn base(&self) -> &Channel<Kernel> {
        match &self.wire {
            Wire::Test(wire) => wire,
            Wire::Netd(ring) => ring.end(),
        }
    }

    /// Every link it sleeps on, in a fixed order: the wire, the uplink,
    /// fg-tls, fg-http, fg-proxy (a missing one's place kept by the wire).
    fn links(&self) -> Vec<&Channel<Kernel>> {
        [
            Some(self.base()),
            self.uplink.as_ref(),
            self.cipher.as_ref().map(|peer| &peer.link),
            self.plain.as_ref().map(|peer| &peer.link),
            self.sock.as_ref().map(|peer| &peer.link),
        ]
        .into_iter()
        .map(|link| link.unwrap_or(self.base()))
        .collect()
    }

    /// One turn: whether anything moved.
    fn turn(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = self.frames_in(millis)?;
        moved |= self.announce();
        for next in [&mut self.cipher, &mut self.plain].into_iter().flatten() {
            moved |= next_control(next)?;
        }
        moved |= self.sock_control(millis)?;
        moved |= self.settled();
        let mut all = [&self.cipher, &self.plain, &self.sock]
            .into_iter()
            .flatten()
            .flat_map(|peer| peer.flows.values())
            .fold(0_usize, |sum, flow| {
                sum.saturating_add(flow.to_network.heap())
            });
        for peer in [&mut self.cipher, &mut self.plain, &mut self.sock]
            .into_iter()
            .flatten()
        {
            let wrote = peer.network_bytes(&mut self.net, &mut self.chunk);
            if wrote {
                ring(&peer.link);
            }
            moved |= wrote;
            moved |= peer.records_in(&mut self.record, &mut all);
            moved |= peer.records_out(&mut self.net, millis, &mut all);
        }
        moved |= self.frames_out(millis)?;
        moved |= self.reap(millis);
        Ok(moved)
    }

    /// The heap's use, when its high water rose by 256 KiB since last said,
    /// and once a minute: at most a line every 10 s.
    fn say_heap(&mut self, millis: u64) {
        if millis < self.heap_at {
            return;
        }
        let usage = ferrgate_heap::usage();
        let risen = usage.high >= self.heap_said.saturating_add(262_144);
        let minute = millis >= self.heap_at.saturating_add(50_000);
        if !risen && !minute && self.heap_said != 0 {
            return;
        }
        ferrix_rt::notice!(
            "fg-net heap: {} KiB in use, high water {} KiB, {} KiB taken of the unit's limit, {} request(s) refused",
            usage.in_use / 1024,
            usage.high / 1024,
            usage.taken / 1024,
            usage.refused
        );
        self.heap_said = usage.high.max(1);
        self.heap_at = millis.saturating_add(10_000);
    }

    /// Connections idle past [`IDLE`] closed, each peer told `Timeout`.
    fn reap(&mut self, millis: u64) -> bool {
        let mut quiet = self.net.idle(millis, IDLE);
        // And those closed to admit a new client at a cap.
        quiet.extend(self.net.reclaimed());
        let refused = self.net.refused();
        if refused > self.refused_said && millis >= self.refused_at {
            // At most a line every 10 s: a flood must not flood the log.
            ferrix_rt::notice!(
                "fg-net: {} new connections refused, every place busy",
                refused.saturating_sub(self.refused_said)
            );
            self.refused_said = refused;
            self.refused_at = millis.saturating_add(10_000);
        }
        let overflows = [&self.cipher, &self.plain, &self.sock]
            .into_iter()
            .flatten()
            .fold(0_u64, |sum, peer| sum.saturating_add(peer.overflows));
        if overflows > self.overflows_said && millis >= self.refused_at {
            ferrix_rt::notice!(
                "fg-net: {} connection(s) reset: more than {} KiB waiting for a client that does not read",
                overflows.saturating_sub(self.overflows_said),
                ferrgate_net::MOST_UNSENT / 1024
            );
            self.overflows_said = overflows;
            self.refused_at = millis.saturating_add(10_000);
        }
        self.say_heap(millis);
        for &id in &quiet {
            for peer in [&mut self.cipher, &mut self.plain, &mut self.sock]
                .into_iter()
                .flatten()
            {
                if peer.flows.remove(&id).is_some() {
                    let theirs = peer.theirs(id);
                    peer.ids.remove(&id);
                    send(
                        &peer.link,
                        &Message::Closed {
                            connection: theirs,
                            why: Why::Timeout,
                        },
                    );
                }
            }
        }
        !quiet.is_empty()
    }

    /// Frames from both wires into the stack.
    fn frames_in(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = false;
        match &mut self.wire {
            Wire::Netd(ring) => {
                moved |= ring.lease(&mut self.net);
                moved |= ring.frames_in(&mut self.net, millis)?;
            }
            Wire::Test(wire) => {
                while let Some((length, _)) = read(wire, &mut self.frame)? {
                    self.net
                        .frame_in(self.frame.get(..length).unwrap_or(&[]), millis);
                    moved = true;
                }
            }
        }
        if let Some(uplink) = &self.uplink {
            while let Some((length, _)) = read(uplink, &mut self.frame)? {
                self.net
                    .uplink_frame_in(self.frame.get(..length).unwrap_or(&[]), millis);
                moved = true;
            }
        }
        Ok(moved)
    }

    /// New connections, announced to fg-tls or fg-http.
    fn announce(&mut self) -> bool {
        let mut moved = false;
        while let Some(accepted) = self.net.accept() {
            moved = true;
            let tls = self
                .tls_of
                .get(usize::from(accepted.listener))
                .copied()
                .unwrap_or(false);
            let Some(next) = (if tls {
                self.cipher.as_mut()
            } else {
                self.plain.as_mut()
            }) else {
                self.net.close(accepted.connection);
                continue;
            };
            next.flows.insert(accepted.connection, Flow::default());
            let message = if tls {
                Message::Accepted {
                    connection: accepted.connection,
                    listener: accepted.listener,
                    peer: accepted.peer,
                    local: accepted.local,
                }
            } else {
                Message::Opened {
                    connection: accepted.connection,
                    listener: accepted.listener,
                    peer: accepted.peer,
                    tls: false,
                    alpn: Alpn::None,
                    sni: Name::EMPTY,
                }
            };
            send(&next.link, &message);
        }
        moved
    }

    /// fg-proxy's control: a connection to open, or one to reset.
    fn sock_control(&mut self, millis: u64) -> Result<bool, &'static str> {
        let Some(sock) = &mut self.sock else {
            return Ok(false);
        };
        let mut moved = false;
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&sock.link, &mut message)? {
            moved = true;
            match decode(message.get(..length).unwrap_or(&[])) {
                Ok(Message::Connect { connection, to }) => {
                    connect(&mut self.net, sock, connection, to, millis);
                }
                Ok(Message::Close {
                    connection,
                    graceful: false,
                }) => sock.reset(connection),
                _ => {}
            }
        }
        Ok(moved)
    }

    /// Outbound connections that settled, told to fg-proxy.
    fn settled(&mut self) -> bool {
        let Some(sock) = &mut self.sock else {
            return false;
        };
        let mut moved = false;
        while let Some((id, local)) = self.net.connected() {
            moved = true;
            let theirs = sock.theirs(id);
            let message = if let Some(local) = local {
                sock.flows.insert(id, Flow::default());
                Message::Connected {
                    connection: theirs,
                    local,
                }
            } else {
                ferrix_rt::notice!("fg-net: an outbound connection failed");
                sock.ids.remove(&id);
                Message::Closed {
                    connection: theirs,
                    why: Why::Refused,
                }
            };
            send(&sock.link, &message);
        }
        moved
    }

    /// Frames from the stack to their wires, and the stack's timers.
    fn frames_out(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = false;
        if let Wire::Netd(ring) = &mut self.wire {
            moved |= ring.frames_out(&mut self.net, millis);
        }
        while let Some((uplink, out)) = self.net.transmit(millis) {
            moved = true;
            let wire = match (&self.uplink, &self.wire, uplink) {
                (Some(link), _, true) => link,
                (_, Wire::Test(wire), _) => wire,
                // netd's ring took every frame above.
                (_, Wire::Netd(_), _) => continue,
            };
            wire.write(&out).map_err(|_| "the wire took no frame")?;
        }
        if self.net.poll_at().is_some_and(|at| at <= millis) {
            self.net.on_timer(millis);
            moved = true;
        }
        Ok(moved)
    }
}

/// The next process's control: a reset. A graceful end comes as an end
/// record after the answer's last bytes.
fn next_control(next: &mut Peer) -> Result<bool, &'static str> {
    let mut moved = false;
    let mut message = [0_u8; MOST];
    while let Some((length, _)) = read(&next.link, &mut message)? {
        moved = true;
        if let Ok(Message::Close {
            connection,
            graceful: false,
        }) = decode(message.get(..length).unwrap_or(&[]))
        {
            next.reset(connection);
        }
    }
    Ok(moved)
}

/// Open fg-proxy's connection `theirs` to `to`, or tell it why not.
fn connect(net: &mut Net, sock: &mut Peer, theirs: u32, to: Endpoint, millis: u64) {
    match net.connect(to, millis) {
        Ok(id) => {
            sock.ids.insert(id, theirs);
        }
        Err(error) => {
            if error == ConnectError::NotAnUpstream {
                ferrix_rt::notice!(
                    "fg-net: fg-proxy asked for a connection outside the plan's upstreams, refused"
                );
            } else {
                ferrix_rt::notice!("fg-net: the stack refused an outbound connection");
            }
            send(
                &sock.link,
                &Message::Closed {
                    connection: theirs,
                    why: Why::Refused,
                },
            );
        }
    }
}

/// Send a control message.
fn send(link: &Channel<Kernel>, message: &Message) {
    let mut bytes = [0_u8; MOST];
    if let Ok(length) = encode(message, &mut bytes) {
        let _ = link.write(bytes.get(..length).unwrap_or(&[]));
    }
}
