//! `fg-net` (`docs/PROCESSES.md` §3.3): a unit of the service running
//! Ferrix's own TCP/IP stack. Frames come and go on its `wire` link: netd's
//! steered ring once Ferrix's NS-6a lands, a test's client unit until then;
//! the address is a fixed test lease until netd's `ADDRESS` (NS-6a's
//! DHCP). A TLS listener's connections go to `fg-tls` on the rings of the
//! `cipher` link, each announced with an `Accepted`; a cleartext listener's
//! to `fg-http` on the `plain` link, with an `Opened` whose `tls` is false.
//!
//! With a `sock` link, `fg-proxy` asks it for outbound connections with
//! `Connect`, to the plan's upstreams alone; their bytes go on that link's
//! rings. The upstreams are on an `uplink` wire with a fixed address until
//! netd routes outbound connections.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_net::{ConnectError, Lease, Listener, Net, Plan, Read, Uplink};
use ferrgate_proto::{Alpn, Endpoint, MOST, Message, Name, Why, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Joined, Unit, join, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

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
/// The plan's one upstream, 10.0.3.2:8080.
const UPSTREAM: Endpoint = Endpoint {
    address: [10, 0, 3, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    v6: false,
    port: 8080,
};
/// The longest idle wait.
const IDLE: u64 = 10_000_000;
/// The largest frame.
const FRAME: usize = 2048;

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
        while let Ok(Some(got)) = self.rings.reader.receive(&mut incoming, record) {
            moved = true;
            let Some(id) = self.ours(got.connection) else {
                continue;
            };
            let Some(flow) = self.flows.get_mut(&id) else {
                continue;
            };
            if got.kind == Kind::Data {
                flow.to_network
                    .extend_from_slice(record.get(..got.length).unwrap_or(&[]));
            } else {
                flow.ended = true;
            }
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
    let (next, tls) = match (unit.end("cipher"), unit.end("plain")) {
        (Some(cipher), _) => (cipher, true),
        (None, Some(plain)) => (plain, false),
        (None, None) => {
            ferrix_rt::notice!("fg-net: no `cipher` or `plain` link");
            return 2;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-net: no `wire` link");
        return 2;
    };
    let port: u16 = if tls { 443 } else { 80 };
    let next = match Peer::join(next) {
        Ok(peer) => peer,
        Err(why) => {
            ferrix_rt::notice!("fg-net: rings: {why}");
            return 3;
        }
    };
    // fg-proxy's outbound connections, when the service has it.
    let (sock, uplink) = match (unit.end("sock"), unit.end("uplink")) {
        (Some(sock), Some(uplink)) => match Peer::join(sock) {
            Ok(peer) => (Some(peer), Some(uplink)),
            Err(why) => {
                ferrix_rt::notice!("fg-net: sock rings: {why}");
                return 3;
            }
        },
        _ => (None, None),
    };
    let plan = Plan {
        mac: MAC,
        mtu: 1500,
        steered: vec![port],
        listeners: vec![Listener {
            port,
            max_connections: 64,
            max_per_address: 16,
            backlog: 16,
        }],
        upstreams: if sock.is_some() {
            vec![UPSTREAM]
        } else {
            Vec::new()
        },
    };
    let Ok(mut net) = Net::new(plan, now()) else {
        ferrix_rt::notice!("fg-net: the plan was refused");
        return 4;
    };
    net.lease(Lease {
        address: ADDRESS,
        prefix: 24,
        router: None,
    });
    if uplink.is_some() && !net.uplink(UPLINK) {
        ferrix_rt::notice!("fg-net: the uplink did not come up");
        return 4;
    }
    ferrix_rt::notice!(
        "fg-net start {}: rings joined with {}, listening on 10.0.2.15:{port}{}",
        unit.generation,
        if tls { "fg-tls" } else { "fg-http" },
        if sock.is_some() {
            "; fg-proxy's outbound to 10.0.3.2:8080 alone, from 10.0.3.15"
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
        next,
        sock,
        wire,
        uplink,
        tls,
        frame: vec![0_u8; FRAME],
        chunk: vec![0_u8; MOST_PAYLOAD],
        record,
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
            // Until the stack's next timer, at most IDLE: rings carry no
            // doorbell yet, so the peers' bytes wait at worst this long.
            let timer = state.net.poll_at().map_or(IDLE, |at| {
                at.saturating_sub(millis).saturating_mul(1_000_000)
            });
            let _ = state.wire.wait_one(
                Signals::READABLE,
                Deadline::At(now().saturating_add(timer.clamp(1_000_000, IDLE))),
            );
        }
    }
}

/// The process's state.
struct State {
    net: Net,
    next: Peer,
    sock: Option<Peer>,
    wire: Channel<Kernel>,
    uplink: Option<Channel<Kernel>>,
    tls: bool,
    frame: Vec<u8>,
    chunk: Vec<u8>,
    record: Box<[u8; MOST_PAYLOAD]>,
}

impl State {
    /// One turn: whether anything moved.
    fn turn(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = self.frames_in(millis)?;
        moved |= self.announce();
        moved |= self.next_control()?;
        moved |= self.sock_control(millis)?;
        moved |= self.settled();
        moved |= self.next.network_bytes(&mut self.net, &mut self.chunk);
        moved |= self.next.records_in(&mut self.record);
        moved |= self.next.records_out(&mut self.net, millis);
        if let Some(sock) = &mut self.sock {
            moved |= sock.network_bytes(&mut self.net, &mut self.chunk);
            moved |= sock.records_in(&mut self.record);
            moved |= sock.records_out(&mut self.net, millis);
        }
        moved |= self.frames_out(millis)?;
        Ok(moved)
    }

    /// Frames from both wires into the stack.
    fn frames_in(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = false;
        while let Some((length, _)) = read(&self.wire, &mut self.frame)? {
            self.net
                .frame_in(self.frame.get(..length).unwrap_or(&[]), millis);
            moved = true;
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
            self.next.flows.insert(accepted.connection, Flow::default());
            let message = if self.tls {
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
            send(&self.next.link, &message);
        }
        moved
    }

    /// The next process's control: a reset. A graceful end comes as an end
    /// record after the answer's last bytes.
    fn next_control(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&self.next.link, &mut message)? {
            moved = true;
            if let Ok(Message::Close {
                connection,
                graceful: false,
            }) = decode(message.get(..length).unwrap_or(&[]))
            {
                self.next.reset(connection);
            }
        }
        Ok(moved)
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
        while let Some((uplink, out)) = self.net.transmit(millis) {
            moved = true;
            let wire = match (&self.uplink, uplink) {
                (Some(link), true) => link,
                _ => &self.wire,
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
