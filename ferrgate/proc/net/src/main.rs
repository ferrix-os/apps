//! `fg-net` (`docs/PROCESSES.md` §3.3): a unit of the service running
//! Ferrix's own TCP/IP stack. Frames come and go on netd's steered ring
//! (its `net` end, NS-6a), at the address of netd's DHCP lease; or, in a
//! test with no declared ports, on a `wire` link to a client unit in netd's
//! place, at a fixed test address. A TLS listener's connections go to `fg-tls` on the rings of the
//! `cipher` link, each announced with an `Accepted`; a cleartext listener's
//! to `fg-http` on the `clear` link, with an `Opened` whose `tls` is false.
//! A dedicated HTTP/3 listener sends whole peer-tagged datagrams on
//! `quic`. Its records keep the plan's listener index in either direction.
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

use ferrgate_heap as _;
use ferrgate_net::ring::Ring;
use ferrgate_net::{ConnectError, Lease, Listener, Net, Plan, Read, Uplink};
use ferrgate_proto::{Alpn, Endpoint, MOST, Message, Name, Why, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Bell, Joined, Unit, join, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;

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
    /// Bytes from the peer not yet taken by the stack.
    to_network: Vec<u8>,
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

    /// The peer's records into its flows.
    fn records_in(&mut self, record: &mut [u8; MOST_PAYLOAD]) -> bool {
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
            if got.kind == Kind::Datagram {
                // A datagram on a stream link cannot name or end a flow.
                continue;
            }
            if got.kind == Kind::Data {
                flow.to_network
                    .extend_from_slice(record.get(..got.length).unwrap_or(&[]));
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
    fn records_out(&mut self, net: &mut Net, millis: u64) -> bool {
        let mut moved = false;
        let mut done = Vec::new();
        for (id, flow) in &mut self.flows {
            if !flow.to_network.is_empty() {
                match net.write(*id, &flow.to_network, millis) {
                    Some(0) => {}
                    Some(taken) => {
                        moved = true;
                        flow.to_network.drain(..taken.min(flow.to_network.len()));
                    }
                    None => {
                        flow.to_network.clear();
                        flow.ended = true;
                    }
                }
            }
            if flow.ended && flow.to_network.is_empty() {
                done.push(*id);
            }
        }
        for id in done {
            moved = true;
            net.close(id);
            self.flows.remove(&id);
            let theirs = self.theirs(id);
            self.ids.remove(&id);
            send(
                &self.link,
                &Message::Closed {
                    connection: theirs,
                    why: Why::Finished,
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
    let mut facts = unit.facts();
    let test_wire = unit.test_wire();
    let config = if test_wire {
        ferrgate_unit::quic_test_plan(&unit, "fg-net")
    } else {
        ferrgate_unit::plan(&unit, "fg-net")
    };
    let Some(config) = config else {
        return 7;
    };
    let Ok(mut bell) = Bell::new(6) else {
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
    let clear = config
        .listeners
        .iter()
        .any(|listener| !listener.udp() && !listener.tls);
    let plain = match peer(&mut unit, "clear", clear) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
    let udp = config.listeners.iter().any(|listener| listener.udp());
    let quic = match peer(&mut unit, "quic", udp) {
        Ok(peer) => peer,
        Err(code) => return code,
    };
    if let Some(peer) = &quic
        && peer.rings.writer.room(&peer.rings.outgoing()).unwrap_or(0) < ferrgate_ring::SLACK
    {
        ferrix_rt::notice!("fg-net: quic ring cannot hold a full datagram record");
        return 3;
    }
    let upstreams: Vec<Endpoint> = ferrgate_unit::config::upstream(&config)
        .map(|([a, b, c, d], port, _)| Endpoint {
            address: [a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            v6: false,
            port,
        })
        .into_iter()
        .collect();
    // fg-proxy's outbound connections, when the plan has an upstream.
    // With no `sock` link there is no fg-proxy to open one for: another unit
    // answers the plan's proxied route itself (`fg-status`).
    let sock = unit.end("sock");
    let (sock, uplink) = if upstreams.is_empty() || sock.is_none() {
        (None, None)
    } else {
        match (sock, unit.end("uplink")) {
            (Some(sock), Some(uplink)) => match Peer::join(sock) {
                Ok(peer) => (Some(peer), Some(uplink)),
                Err(why) => {
                    ferrix_rt::notice!("fg-net: sock rings: {why}");
                    return 3;
                }
            },
            _ => {
                ferrix_rt::notice!("fg-net: the plan has an upstream, and no `uplink` link");
                return 2;
            }
        }
    };
    // After its peers are joined, which wait for it no longer than their
    // own patience.
    // The real network when the service declared ports (its `net` end,
    // netd's), else a test's `wire` in netd's place.
    let wire = match unit.net_end() {
        Some(end) => match Ring::take(end, bell.port(), "fg-net") {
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
        // A plan with such a listener was read against the same grant.
        steered_udp: if udp {
            ferrgate_unit::config::STEERED_UDP.to_vec()
        } else {
            Vec::new()
        },
        listeners: config
            .listeners
            .iter()
            .map(|listener| Listener {
                port: listener.port,
                udp: listener.udp(),
                max_connections: usize::try_from(listener.max_connections).unwrap_or(usize::MAX),
                max_per_address: usize::try_from(listener.max_connections_per_ip)
                    .unwrap_or(usize::MAX),
                backlog: 16,
                idle: u64::from(listener.idle_timeout).saturating_mul(1_000),
            })
            .collect(),
        upstreams,
        // Its upstreams are on the test's uplink, which nothing steers.
        outbound: None,
    };
    let ports: Vec<u16> = plan
        .listeners
        .iter()
        .map(|listener| listener.port)
        .collect();
    // What sequence numbers and SYN cookies are made from: the kernel's random
    // bytes, never the clock, which a stranger can guess.
    let mut secret = [0; 32];
    if ferrix_rt::native::lift_calls::random_fill(Kernel, &mut secret).is_err() {
        ferrix_rt::notice!("fg-net: no random bytes");
        return 4;
    }
    let Ok(mut net) = Net::new(plan, &secret) else {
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
        quic,
        tls_of,
        sock,
        wire,
        uplink,
        frame: vec![0_u8; FRAME],
        chunk: vec![0_u8; MOST_PAYLOAD],
        record,
        accepted: 0,
        refused_said: 0,
        refused_at: 0,
    };
    let mut unaccounted = false;
    loop {
        let millis = now().checked_div(1_000_000).unwrap_or(0);
        let moved = match state.turn(millis) {
            Ok(moved) => moved,
            Err(why) => {
                ferrix_rt::notice!("fg-net: {why}");
                return 6;
            }
        };
        if let Wire::Netd(ring) = &state.wire
            && facts.due()
        {
            let tcp = state.net.tcp_memory();
            if unaccounted != (tcp.unaccounted > 0) {
                unaccounted = tcp.unaccounted > 0;
                ferrix_rt::notice!(
                    "fg-net: TCP memory: {} unaccounted ({} bytes), {} streams, {} open, {} pending, {} closing, {} rx bytes, {} tx bytes",
                    tcp.unaccounted,
                    tcp.unaccounted_bytes,
                    tcp.streams,
                    state.net.open(),
                    tcp.pending,
                    tcp.closing,
                    tcp.rx_queued,
                    tcp.tx_queued
                );
            }
            let [frames_in, bytes_in, frames_out, bytes_out] = ring.moved;
            let [unmatched, backlog, _, udp, icmp, other] = state.net.unmatched_reasons();
            let [_, malformed, not_ours] = state.net.packet_drops();
            let [cookies, came_back] = state.net.cookies();
            facts.tell(&[
                u64::try_from(state.net.open()).unwrap_or(0),
                state.net.refused(),
                frames_in,
                bytes_in,
                frames_out,
                bytes_out,
                state.accepted,
                unmatched,
                backlog,
                udp,
                icmp,
                other,
                malformed,
                not_ours,
                cookies,
                came_back,
                tcp.streams,
                tcp.pending,
                tcp.closing,
                tcp.unaccounted,
                tcp.unaccounted_bytes,
                tcp.rx_queued,
                tcp.tx_queued,
            ]);
        }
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
    /// fg-quic, for dedicated UDP listeners. No stream flow table is used.
    quic: Option<Peer>,
    /// Whether each listener, by the plan's index, is TLS.
    tls_of: Vec<bool>,
    sock: Option<Peer>,
    wire: Wire,
    uplink: Option<Channel<Kernel>>,
    frame: Vec<u8>,
    chunk: Vec<u8>,
    record: Box<[u8; MOST_PAYLOAD]>,
    /// Refusals already said, and when the next line may be.
    /// Connections accepted so far.
    accepted: u64,
    refused_said: u64,
    refused_at: u64,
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
    /// fg-tls, fg-http, fg-proxy, fg-quic (a missing one's place kept by the wire).
    fn links(&self) -> Vec<&Channel<Kernel>> {
        [
            Some(self.base()),
            self.uplink.as_ref(),
            self.cipher.as_ref().map(|peer| &peer.link),
            self.plain.as_ref().map(|peer| &peer.link),
            self.sock.as_ref().map(|peer| &peer.link),
            self.quic.as_ref().map(|peer| &peer.link),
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
        for peer in [&mut self.cipher, &mut self.plain, &mut self.sock]
            .into_iter()
            .flatten()
        {
            let wrote = peer.network_bytes(&mut self.net, &mut self.chunk);
            if wrote {
                ring(&peer.link);
            }
            moved |= wrote;
            moved |= peer.records_in(&mut self.record);
            moved |= peer.records_out(&mut self.net, millis);
        }
        moved |= self.datagrams(millis)?;
        moved |= self.frames_out(millis)?;
        moved |= self.reap(millis);
        Ok(moved)
    }

    /// QUIC has only wake-ups on the control channel. The rings carry
    /// whole datagrams, and neither direction uses TCP ids or credit.
    fn datagrams(&mut self, millis: u64) -> Result<bool, &'static str> {
        let Some(peer) = &mut self.quic else {
            return Ok(false);
        };
        let mut woke = false;
        let mut message = [0; MOST];
        for _ in 0..32 {
            let Some((length, handle)) = read(&peer.link, &mut message)? else {
                break;
            };
            if handle.is_some()
                || !matches!(
                    decode(message.get(..length).unwrap_or(&[])),
                    Ok(Message::Wake)
                )
            {
                return Err("unexpected control message on quic");
            }
            woke = true;
        }
        let mut outgoing = peer.rings.outgoing();
        let mut incoming = peer.rings.incoming();
        let wrote = self
            .net
            .to_quic(
                &mut peer.rings.writer,
                &mut outgoing,
                &mut self.record,
                millis,
            )
            .map_err(|_| "invalid outgoing quic ring")?;
        let pressed = peer
            .rings
            .reader
            .pressed(&incoming)
            .map_err(|_| "invalid quic ring index")?;
        let took = self
            .net
            .from_quic(
                &mut peer.rings.reader,
                &mut incoming,
                &mut self.record,
                millis,
            )
            .map_err(|_| "invalid incoming quic ring")?;
        if wrote || (pressed && took) {
            ring(&peer.link);
        }
        Ok(woke || wrote || took)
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
            self.accepted = self.accepted.saturating_add(1);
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
