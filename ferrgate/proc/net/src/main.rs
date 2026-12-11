//! `fg-net` (`docs/PROCESSES.md` §3.3): a unit of the service running
//! Ferrix's own TCP/IP stack. Frames come and go on its `wire` link: netd's
//! steered ring once Ferrix's NS-6a lands, a test's client unit until then;
//! the address is a fixed test lease until netd's `ADDRESS` (NS-6a's
//! DHCP). A cleartext listener's connections go to `fg-http` on the rings of
//! the `plain` link, each announced with an `Opened` whose `tls` is false.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_net::{Lease, Listener, Net, Plan, Read};
use ferrgate_proto::{Alpn, MOST, Message, Name, Why, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Joined, Unit, join, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The rings' capacity.
const RING: usize = 65_536;
/// The wire's MAC: the machine's, in a real image.
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x00, 0x00, 0x0F];
/// The test lease's address.
const ADDRESS: [u8; 4] = [10, 0, 2, 15];
/// The longest idle wait, in nanoseconds.
const IDLE: u64 = 10_000_000;
/// The largest frame.
const FRAME: usize = 2048;

/// One connection, as fg-net holds it.
#[derive(Default)]
struct Flow {
    /// fg-http's answer, not yet taken by the stack.
    to_client: Vec<u8>,
    /// fg-http ended its side: close once `to_client` is sent.
    ended: bool,
    /// The client ended its side, and fg-http was told.
    client_done: bool,
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-net: {why}");
            return 1;
        }
    };
    // A TLS listener's connections go to fg-tls on the `cipher` link; a
    // cleartext listener's to fg-http on the `plain` link.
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
    let plain = next;
    let port: u16 = if tls { 443 } else { 80 };
    let rings = match join(&plain, RING) {
        Ok(rings) => rings,
        Err(why) => {
            ferrix_rt::notice!("fg-net: rings: {why}");
            return 3;
        }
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
    ferrix_rt::notice!(
        "fg-net start {}: rings joined with {}, listening on 10.0.2.15:{port}",
        unit.generation,
        if tls { "fg-tls" } else { "fg-http" }
    );
    let Ok(record): Result<Box<[u8; MOST_PAYLOAD]>, _> =
        vec![0_u8; MOST_PAYLOAD].into_boxed_slice().try_into()
    else {
        return 5;
    };
    let mut state = State {
        net,
        rings,
        wire,
        plain,
        tls,
        flows: BTreeMap::new(),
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
            // doorbell yet, so fg-http's answers wait at worst this long.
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

/// What fg-net holds while it runs.
struct State {
    net: Net,
    rings: Joined,
    wire: Channel<Kernel>,
    /// The link to fg-tls (`cipher`) or fg-http (`plain`).
    plain: Channel<Kernel>,
    /// Whether the next process is fg-tls.
    tls: bool,
    flows: BTreeMap<u32, Flow>,
    frame: Vec<u8>,
    chunk: Vec<u8>,
    record: Box<[u8; MOST_PAYLOAD]>,
}

impl State {
    /// One turn: answers whether anything moved.
    fn turn(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = self.frames_in(millis)?;
        moved |= self.announce();
        moved |= self.clients_bytes();
        moved |= self.answers_in();
        moved |= self.control_in()?;
        moved |= self.answers_out(millis);
        moved |= self.frames_out(millis)?;
        Ok(moved)
    }

    fn frames_in(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = false;
        while let Some((length, _)) = read(&self.wire, &mut self.frame)? {
            self.net
                .frame_in(self.frame.get(..length).unwrap_or(&[]), millis);
            moved = true;
        }
        Ok(moved)
    }

    /// New connections, announced to fg-tls or fg-http.
    fn announce(&mut self) -> bool {
        let mut moved = false;
        while let Some(accepted) = self.net.accept() {
            moved = true;
            self.flows.insert(accepted.connection, Flow::default());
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
            send(&self.plain, &message);
        }
        moved
    }

    /// The clients' bytes, into fg-http's ring as it has room.
    fn clients_bytes(&mut self) -> bool {
        let mut moved = false;
        let mut outgoing = self.rings.outgoing();
        for (id, flow) in &mut self.flows {
            if flow.client_done {
                continue;
            }
            if self.rings.writer.room(&outgoing).unwrap_or(0) < MOST_PAYLOAD.saturating_add(64) {
                break;
            }
            let (kind, length) = match self.net.read(*id, &mut self.chunk) {
                Read::Bytes(length) => (Kind::Data, length),
                Read::Ended => (Kind::End, 0),
                Read::Failed => (Kind::Reset, 0),
                Read::Empty => continue,
            };
            moved = true;
            flow.client_done = kind != Kind::Data;
            flow.ended |= kind == Kind::Reset;
            let payload = self.chunk.get(..length).unwrap_or(&[]);
            let _ = self.rings.writer.send(&mut outgoing, *id, kind, payload);
        }
        moved
    }

    /// fg-http's answers, kept for their clients.
    fn answers_in(&mut self) -> bool {
        let mut moved = false;
        let mut incoming = self.rings.incoming();
        while let Ok(Some(got)) = self.rings.reader.receive(&mut incoming, &mut self.record) {
            moved = true;
            let Some(flow) = self.flows.get_mut(&got.connection) else {
                continue;
            };
            if got.kind == Kind::Data {
                flow.to_client
                    .extend_from_slice(self.record.get(..got.length).unwrap_or(&[]));
            } else {
                flow.ended = true;
            }
        }
        moved
    }

    /// The next process's control: a connection it resets.
    fn control_in(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&self.plain, &mut message)? {
            moved = true;
            let close = decode(message.get(..length).unwrap_or(&[]));
            // A graceful end comes as an end record after the answer's last
            // bytes; only a reset ends a connection at once.
            if let Ok(Message::Close {
                connection,
                graceful: false,
            }) = close
                && let Some(flow) = self.flows.get_mut(&connection)
            {
                flow.ended = true;
            }
        }
        Ok(moved)
    }

    /// Answers to the clients, and ends once sent.
    fn answers_out(&mut self, millis: u64) -> bool {
        let mut moved = false;
        let mut done = Vec::new();
        for (id, flow) in &mut self.flows {
            if !flow.to_client.is_empty() {
                match self.net.write(*id, &flow.to_client, millis) {
                    Some(0) => {}
                    Some(taken) => {
                        moved = true;
                        flow.to_client.drain(..taken.min(flow.to_client.len()));
                    }
                    None => {
                        flow.to_client.clear();
                        flow.ended = true;
                    }
                }
            }
            if flow.ended && flow.to_client.is_empty() {
                done.push(*id);
            }
        }
        for id in done {
            moved = true;
            self.net.close(id);
            self.flows.remove(&id);
            send(
                &self.plain,
                &Message::Closed {
                    connection: id,
                    why: Why::Finished,
                },
            );
        }
        moved
    }

    /// Frames out, and the stack's timers.
    fn frames_out(&mut self, millis: u64) -> Result<bool, &'static str> {
        let mut moved = false;
        while let Some(out) = self.net.frame_out(millis) {
            moved = true;
            self.wire
                .write(&out)
                .map_err(|_| "the wire took no frame")?;
        }
        if self.net.poll_at().is_some_and(|at| at <= millis) {
            self.net.on_timer(millis);
            moved = true;
        }
        Ok(moved)
    }
}

/// Send one control message on `link`.
fn send(link: &Channel<Kernel>, message: &Message) {
    let mut bytes = [0_u8; MOST];
    if let Ok(length) = encode(message, &mut bytes) {
        let _ = link.write(bytes.get(..length).unwrap_or(&[]));
    }
}
