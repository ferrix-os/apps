//! fg-net on the host, end to end: a client's own `ferrix-net` stack on one
//! side of a length of wire, `fg-net` on the other, and `fg-http`'s code
//! answering what arrives from a bundle.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

mod scale;
mod six;

use ferrgate_bundle::{Bundle, Source, build};
use ferrgate_http::{After, Connection, Site};
use ferrgate_http1::response::Policy;
use ferrgate_http1::{HttpDate, Options};
use ferrix_net::iface::Address;

use super::*;

const SERVER_MAC: [u8; 6] = [0x52, 0x54, 0, 0, 0, 2];
const CLIENT_MAC: [u8; 6] = [0x52, 0x54, 0, 0, 0, 1];
const SERVER: [u8; 4] = [10, 0, 2, 15];
const CLIENT: [u8; 4] = [10, 0, 2, 2];
const INDEX: &str = "<h1>served over ferrix-net</h1>\n";

fn listener(port: u16) -> Listener {
    Listener {
        port,
        udp: false,
        max_connections: 4,
        max_per_address: 2,
        backlog: 8,
        idle: 15_000,
    }
}

fn plan() -> Plan {
    Plan {
        mac: SERVER_MAC,
        mtu: 1500,
        steered: vec![80, 443],
        steered_udp: vec![],
        listeners: vec![listener(80)],
        upstreams: vec![upstream(8080)],
        outbound: None,
    }
}

fn lease() -> Lease {
    Lease {
        address: SERVER,
        prefix: 24,
        router: Some(CLIENT),
    }
}

/// The client: a stack of its own on the wire, and its interface's index.
fn client() -> (Stack, u32) {
    let mut stack = Stack::new(Config::default());
    stack.seed(7);
    let interface = stack.add_interface(Interface::ethernet(0, b"eth0", CLIENT_MAC, 1500));
    stack.set_up(interface, true).unwrap();
    stack
        .add_address(
            interface,
            Address {
                cidr: IpCidr::new(IpAddress::V4(Ipv4::new(CLIENT)), 24),
                peer: None,
            },
        )
        .unwrap();
    stack.routes_mut().add(Route {
        destination: IpCidr::new(IpAddress::V4(Ipv4::UNSPECIFIED), 0),
        gateway: None,
        interface,
        metric: 100,
        origin: Origin::Static,
    });
    (stack, interface)
}

/// The wire, the clock, and the server's connections answered by fg-http.
struct World {
    client: Stack,
    link: u32,
    net: Net,
    now: Millis,
    http: BTreeMap<u32, Connection>,
    bundle: Vec<u8>,
}

impl World {
    fn new() -> World {
        World::with(plan())
    }

    fn with(plan: Plan) -> World {
        let sources = vec![Source {
            path: "index.html".into(),
            content_type: "text/html; charset=utf-8".into(),
            contents: INDEX.as_bytes().to_vec(),
        }];
        let mut net = Net::new(plan, &[11; 32]).unwrap();
        net.lease(lease());
        let (client, link) = client();
        World {
            client,
            link,
            net,
            now: 1,
            http: BTreeMap::new(),
            bundle: build(&sources).unwrap(),
        }
    }

    /// Move frames both ways, accept, and answer, until nothing moves.
    fn settle(&mut self) {
        for _ in 0..20_000 {
            let mut moved = false;
            while let Some(outgoing) = self.client.poll_transmit(self.now) {
                self.net.frame_in(&outgoing.frame, self.now);
                moved = true;
            }
            while let Some(frame) = self.net.frame_out(self.now) {
                self.client.receive(self.link, &frame, self.now);
                moved = true;
            }
            moved |= self.serve();
            if !moved {
                let next = [self.client.poll_at(), self.net.poll_at()]
                    .into_iter()
                    .flatten()
                    .min();
                match next {
                    Some(at) if at <= self.now + 50 => {
                        self.now = at.max(self.now) + 1;
                        self.client.on_timer(self.now);
                        self.net.on_timer(self.now);
                    }
                    _ => return,
                }
            }
        }
        panic!("the wire never settled");
    }

    /// Accept and answer what the server has: fg-http's code over the bytes.
    fn serve(&mut self) -> bool {
        let mut moved = false;
        while let Some(accepted) = self.net.accept() {
            self.http
                .insert(accepted.connection, Connection::new(Options::default()));
            moved = true;
        }
        let digest = ferrix_sha256::digest(&self.bundle);
        let bundle = Bundle::open(&self.bundle, &digest).unwrap();
        let site = Site {
            files: &bundle,
            tls: false,
            policy: Policy::DEFAULT,
            hidden: false,
            routes: &[],
            peer: None,
            sni: None,
            redirect: false,
            limiter: None,
            log: None,
            connection: 0,
        };
        let ids: Vec<u32> = self.http.keys().copied().collect();
        for id in ids {
            let mut buffer = [0_u8; 4096];
            match self.net.read(id, &mut buffer) {
                Read::Bytes(length) => {
                    let mut out = Vec::new();
                    let connection = self.http.get_mut(&id).unwrap();
                    let after = connection.receive(
                        &buffer[..length],
                        &site,
                        &HttpDate::from_unix(0),
                        &mut out,
                    );
                    let mut sent = 0;
                    while sent < out.len() {
                        let taken = self.net.write(id, &out[sent..], self.now).unwrap();
                        assert!(taken > 0, "the response did not fit the send buffer");
                        sent += taken;
                    }
                    if after == After::Close {
                        self.net.close(id);
                        self.http.remove(&id);
                    }
                    moved = true;
                }
                Read::Ended | Read::Failed => {
                    self.net.close(id);
                    self.http.remove(&id);
                    moved = true;
                }
                Read::Empty => {}
            }
        }
        moved
    }

    fn connect(&mut self, port: u16) -> SocketId {
        let socket = self.client.open_tcp(Family::V4);
        let _ = self.client.connect(
            socket,
            Endpoint::new(IpAddress::V4(Ipv4::new(SERVER)), port),
            self.now,
        );
        self.settle();
        socket
    }

    fn drain(&mut self, socket: SocketId) -> Vec<u8> {
        let mut out = Vec::new();
        let mut chunk = [0_u8; 2048];
        loop {
            match self.client.recv(socket, &mut chunk, false) {
                Ok(received) if received.bytes > 0 => {
                    out.extend_from_slice(&chunk[..received.bytes])
                }
                _ => return out,
            }
        }
    }
}

#[test]
fn tcp_memory_distinguishes_lost_streams_from_queues_and_teardown() {
    let mut world = World::new();
    assert_eq!(world.net.tcp_memory(), TcpMemory::default());
    for _ in 0..3 {
        world.connect(80);
    }
    let id = *world.http.keys().next().unwrap();
    assert_eq!(world.net.write(id, b"hello", world.now), Some(5));
    let sample = world.net.tcp_memory();
    assert_eq!(
        (sample.streams, sample.pending, sample.tx_queued),
        (3, 1, 5)
    );
    assert_eq!(sample.unaccounted, 0);

    // Recreate the old leak's end state: a closed socket without an owner
    // or a request for the stack to reap it.
    let socket = world.net.connections.remove(&id).unwrap().socket;
    let Some(ferrix_net::Socket::Stream(stream)) = world.net.stack.socket_mut(socket) else {
        panic!("lost stream");
    };
    stream.connection.abort();
    world.net.on_timer(world.now);
    let lost = world.net.tcp_memory();
    assert_eq!(lost.unaccounted, 1);
    assert!(lost.unaccounted_bytes > 0);
    world.net.stack.close(socket);
    let closing = world.net.tcp_memory();
    assert_eq!((closing.closing, closing.unaccounted), (1, 0));
    world.net.on_timer(world.now);
    let clean = world.net.tcp_memory();
    assert_eq!(
        (clean.streams, clean.closing, clean.unaccounted_bytes),
        (2, 0, 0)
    );
}

#[test]
fn response_tail_leaves_without_a_return_ack() {
    let mut world = World::new();
    let socket = world.connect(80);
    let id = *world.http.keys().next().unwrap();
    let body = vec![0x5a; 1501];
    assert_eq!(world.net.write(id, &body, world.now), Some(body.len()));
    // Deliberately leave client ACKs queued and never advance the clock.
    while let Some(frame) = world.net.frame_out(world.now) {
        world.client.receive(world.link, &frame, world.now);
    }
    assert_eq!(world.drain(socket), body);
}

#[test]
fn a_file_is_served_over_tcp_end_to_end() {
    let mut world = World::new();
    let socket = world.connect(80);
    world
        .client
        .send(
            socket,
            b"GET / HTTP/1.1\r\nHost: 10.0.2.15\r\n\r\n",
            None,
            world.now,
        )
        .unwrap();
    world.settle();
    let answer = String::from_utf8(world.drain(socket)).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
    assert!(answer.ends_with(INDEX), "{answer}");
    assert_eq!(world.net.open(), 1);
    // A refused request closes the connection from the server's side.
    world
        .client
        .send(
            socket,
            b"GET /../x HTTP/1.1\r\nHost: a\r\n\r\n",
            None,
            world.now,
        )
        .unwrap();
    world.settle();
    let answer = String::from_utf8(world.drain(socket)).unwrap();
    assert!(answer.starts_with("HTTP/1.1 400 "), "{answer}");
    assert_eq!(world.net.open(), 0);
}

#[test]
fn a_port_with_no_listener_is_not_served() {
    let mut world = World::new();
    let socket = world.connect(443);
    assert!(world.client.send(socket, b"x", None, world.now).is_err());
    assert_eq!(world.net.open(), 0);
}

#[test]
fn idle_connections_at_a_cap_give_way_to_a_new_client() {
    // The box's case: idle sockets held open at the per-address cap.
    let mut world = World::new();
    let first = world.connect(80);
    let second = world.connect(80);
    world.settle();
    assert_eq!(world.net.open(), 2);
    world.now += SETTLE;
    let third = world.connect(80);
    world
        .client
        .send(third, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now)
        .unwrap();
    world.settle();
    assert!(
        String::from_utf8(world.drain(third))
            .unwrap()
            .starts_with("HTTP/1.1 200 OK"),
        "the new client is served"
    );
    assert_eq!(world.net.open(), 2, "the oldest idle one gave way");
    assert_eq!(world.net.refused(), 0);
    let _ = (first, second);
}

#[test]
fn busy_connections_at_a_cap_refuse_a_new_client() {
    let mut world = World::new();
    let first = world.connect(80);
    let second = world.connect(80);
    world.settle();
    // Each mid-request: its head begun, not ended.
    for socket in [first, second] {
        world
            .client
            .send(socket, b"GET / HTTP/1.1\r\nHost: a\r\n", None, world.now)
            .unwrap();
    }
    world.settle();
    let third = world.connect(80);
    world
        .client
        .send(third, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now)
        .ok();
    world.settle();
    assert!(world.drain(third).is_empty(), "no place for it");
    assert_eq!(world.net.refused(), 0, "it waits first");
    world.now += WAIT;
    world.settle();
    assert_eq!(world.net.refused(), 1);
    // The busy ones are not taken: they finish and are answered.
    for socket in [first, second] {
        world.client.send(socket, b"\r\n", None, world.now).unwrap();
    }
    world.settle();
    for socket in [first, second] {
        assert!(
            String::from_utf8(world.drain(socket))
                .unwrap()
                .starts_with("HTTP/1.1 200 OK")
        );
    }
}

#[test]
fn a_connection_awaiting_its_client_is_not_closed_for_a_new_one() {
    // A TLS server that has answered the hello waits a round trip for the
    // client's half. It spoke last, so it once looked idle, and more than a
    // cap's worth of parallel handshakes from one address reset each other.
    let mut world = World::new();
    let first = world.connect(80);
    let _second = world.connect(80);
    let id = *world.http.keys().next().unwrap();
    assert_eq!(world.net.write(id, b"hello", world.now), Some(5));
    world.settle();
    let third = world.connect(80);
    world
        .client
        .send(third, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now)
        .unwrap();
    world.settle();
    assert!(world.net.reclaimed().is_empty());
    assert_eq!((world.net.open(), world.net.refused()), (2, 0));
    assert_eq!(world.drain(first), b"hello");
    assert!(world.drain(third).is_empty(), "it waits");
    // One ends, and the third has its place at once.
    world.client.close(first);
    world.settle();
    assert!(world.drain(third).starts_with(b"HTTP/1.1 200 OK"));
    assert_eq!((world.net.open(), world.net.refused()), (2, 0));
}

#[test]
fn a_waiting_client_takes_a_place_once_one_has_been_quiet() {
    let mut world = World::new();
    let _first = world.connect(80);
    let _second = world.connect(80);
    let third = world.connect(80);
    world
        .client
        .send(third, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now)
        .unwrap();
    world.settle();
    let at = world.net.poll_at().unwrap();
    assert!(at > world.now && at <= world.now + SETTLE, "{at}");
    world.now = at;
    world.net.on_timer(at);
    world.settle();
    assert_eq!(world.net.reclaimed().len(), 1);
    assert!(world.drain(third).starts_with(b"HTTP/1.1 200 OK"));
}

#[test]
fn no_more_wait_than_the_cap_per_address() {
    let mut world = World::new();
    let all: Vec<SocketId> = (0..5).map(|_| world.connect(80)).collect();
    world.settle();
    assert_eq!((world.net.open(), world.net.refused()), (2, 1));
    // Nobody waits past a lease that ended.
    world.net.lease_gone();
    assert!(world.net.waiting.is_empty());
    drop(all);
}

#[test]
fn connections_left_open_from_one_address_are_freed_when_idle_and_a_good_client_is_served() {
    // The box's case: every client comes from one address (a relay), and
    // connections nobody ends held their places until none was left.
    let mut plan = plan();
    plan.listeners = vec![Listener {
        idle: 15_000,
        port: 80,
        udp: false,
        max_connections: 64,
        max_per_address: 16,
        backlog: 32,
    }];
    let mut world = World::with(plan);
    let left: Vec<SocketId> = (0..16).map(|_| world.connect(80)).collect();
    world.settle();
    assert_eq!(world.net.open(), 16);
    world.now += SETTLE;
    // The seventeenth, a good client, is served at once: the oldest idle
    // connection gives way.
    let good = world.connect(80);
    world
        .client
        .send(good, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now)
        .unwrap();
    world.settle();
    let answer = String::from_utf8(world.drain(good)).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
    assert_eq!(world.net.open(), 16);
    // Past the listener's idle timeout every idle one is closed.
    world.now += 15_001;
    let quiet = world.net.idle(world.now, 60_000);
    assert_eq!(quiet.len(), 16);
    assert_eq!(world.net.open(), 0);
    drop(left);
}

#[test]
fn a_keep_alive_connection_is_closed_at_its_idle_timeout_and_not_before() {
    let mut world = World::new();
    let socket = world.connect(80);
    world.now += 14_000;
    world
        .client
        .send(
            socket,
            b"GET / HTTP/1.1\r\nHost: a\r\n\r\n",
            None,
            world.now,
        )
        .unwrap();
    world.settle();
    assert!(
        String::from_utf8(world.drain(socket))
            .unwrap()
            .starts_with("HTTP/1.1 200 OK")
    );
    // Bytes moved: its quiet time starts again.
    world.now += 14_000;
    assert!(world.net.idle(world.now, 60_000).is_empty());
    assert_eq!(world.net.open(), 1);
    world.now += 1_001;
    assert_eq!(world.net.idle(world.now, 60_000).len(), 1);
}

#[test]
fn nothing_is_served_without_a_lease_and_a_new_address_drops_connections() {
    let mut world = World::new();
    let _socket = world.connect(80);
    assert_eq!(world.net.open(), 1);
    world.net.lease(Lease {
        address: [10, 0, 2, 16],
        ..lease()
    });
    assert_eq!(world.net.open(), 0);
    world.net.lease_gone();
    assert_eq!(world.net.current_lease(), None);
    let socket = world.connect(80);
    assert!(world.client.send(socket, b"x", None, world.now).is_err());
}

#[test]
fn a_plan_with_a_listener_on_a_port_not_steered_is_refused() {
    let mut bad = plan();
    bad.listeners.push(listener(8080));
    assert_eq!(
        Net::new(bad, &[1; 32]).err(),
        Some(PlanError::NotSteered(8080))
    );
    let mut twice = plan();
    twice.listeners.push(listener(80));
    assert_eq!(Net::new(twice, &[1; 32]).err(), Some(PlanError::Twice(80)));
    let mut zero = plan();
    zero.listeners[0].max_connections = 0;
    assert_eq!(Net::new(zero, &[1; 32]).err(), Some(PlanError::Limit(80)));
}

const UPLINK: Uplink = Uplink {
    mac: [0x52, 0x54, 0, 0, 1, 15],
    address: [10, 0, 3, 15],
    prefix: 24,
};
const UPSTREAM_MAC: [u8; 6] = [0x52, 0x54, 0, 0, 1, 2];
const UPSTREAM: [u8; 4] = [10, 0, 3, 2];

fn upstream(port: u16) -> ferrgate_proto::Endpoint {
    let mut address = [0; 16];
    address[..4].copy_from_slice(&UPSTREAM);
    ferrgate_proto::Endpoint {
        address,
        v6: false,
        port,
    }
}

/// An upstream on the uplink's network: its own stack, listening on 8080.
fn upstream_stack() -> (Stack, u32, SocketId) {
    let mut stack = Stack::new(Config::default());
    stack.seed(9);
    let interface = stack.add_interface(Interface::ethernet(0, b"eth0", UPSTREAM_MAC, 1500));
    stack.set_up(interface, true).unwrap();
    stack
        .add_address(
            interface,
            Address {
                cidr: IpCidr::new(IpAddress::V4(Ipv4::new(UPSTREAM)), 24),
                peer: None,
            },
        )
        .unwrap();
    let listening = stack.open_tcp(Family::V4);
    stack
        .bind(
            listening,
            Endpoint::new(IpAddress::V4(Ipv4::new(UPSTREAM)), 8080),
        )
        .unwrap();
    stack.listen(listening, 4).unwrap();
    (stack, interface, listening)
}

/// Move the uplink's frames both ways for a while.
fn pump(net: &mut Net, upstream: &mut Stack, link: u32, now: &mut Millis) {
    for _ in 0..50 {
        while let Some((uplink, frame)) = net.transmit(*now) {
            assert!(uplink, "a frame for the upstream left by the client's wire");
            upstream.receive(link, &frame, *now);
        }
        while let Some(outgoing) = upstream.poll_transmit(*now) {
            net.uplink_frame_in(&outgoing.frame, *now);
        }
        *now += 1;
        net.on_timer(*now);
        upstream.on_timer(*now);
    }
}

#[test]
fn an_outbound_connection_goes_to_a_plan_upstream_alone_and_carries_bytes() {
    let mut net = Net::new(plan(), &[3; 32]).unwrap();
    net.lease(lease());
    assert!(net.uplink(UPLINK));
    assert_eq!(
        net.connect(upstream(8081), 1),
        Err(ConnectError::NotAnUpstream)
    );
    let mut elsewhere = upstream(8080);
    elsewhere.address[3] = 3;
    assert_eq!(net.connect(elsewhere, 1), Err(ConnectError::NotAnUpstream));

    let (mut up, link, listening) = upstream_stack();
    let id = net.connect(upstream(8080), 1).unwrap();
    assert_eq!(
        net.read(id, &mut [0; 16]),
        Read::Empty,
        "connecting reads empty"
    );
    assert_eq!(net.connected(), None, "still connecting, not settled");
    let mut now = 1;
    pump(&mut net, &mut up, link, &mut now);
    let (settled, local) = net.connected().expect("established");
    assert_eq!(settled, id);
    assert_eq!(local.unwrap().address[..4], UPLINK.address);
    let socket = up.accept(listening).expect("the upstream accepted");

    assert_eq!(net.write(id, b"GET / HTTP/1.1\r\n\r\n", now), Some(18));
    pump(&mut net, &mut up, link, &mut now);
    let mut got = [0_u8; 64];
    let received = up.recv(socket, &mut got, false).unwrap();
    assert_eq!(&got[..received.bytes], b"GET / HTTP/1.1\r\n\r\n");
    up.send(socket, b"HTTP/1.1 204 No Content\r\n\r\n", None, now)
        .unwrap();
    up.close(socket);
    pump(&mut net, &mut up, link, &mut now);
    let mut back = [0_u8; 64];
    let Read::Bytes(length) = net.read(id, &mut back) else {
        panic!("no answer");
    };
    assert_eq!(&back[..length], b"HTTP/1.1 204 No Content\r\n\r\n");
    assert_eq!(net.read(id, &mut back), Read::Ended);
}

#[test]
fn outbound_connections_leave_from_the_plans_range_and_stop_when_it_is_used_up() {
    let mut ranged = plan();
    ranged.outbound = Some((61_000, 61_002));
    let mut net = Net::new(ranged, &[7; 32]).unwrap();
    net.lease(lease());
    assert!(net.uplink(UPLINK));
    let (mut up, link, _listening) = upstream_stack();
    let mut now = 1;
    let mut from = Vec::new();
    for _ in 0..3 {
        let id = net.connect(upstream(8080), now).unwrap();
        pump(&mut net, &mut up, link, &mut now);
        let (settled, local) = net.connected().expect("settled");
        assert_eq!(settled, id);
        from.push(local.expect("established").port);
    }
    from.sort_unstable();
    assert_eq!(from, [61_000, 61_001, 61_002]);
    assert_eq!(
        net.connect(upstream(8080), now),
        Err(ConnectError::Stack),
        "a fourth has no port of its own"
    );
}

#[test]
fn new_upstreams_replace_the_plans() {
    let mut net = Net::new(plan(), &[8; 32]).unwrap();
    net.lease(lease());
    assert!(net.uplink(UPLINK));
    net.set_upstreams(vec![upstream(8081)]);
    assert_eq!(
        net.connect(upstream(8080), 1),
        Err(ConnectError::NotAnUpstream)
    );
    assert!(net.connect(upstream(8081), 1).is_ok());
}

#[test]
fn an_upstream_that_refuses_fails_its_connection() {
    let mut net = Net::new(plan(), &[4; 32]).unwrap();
    net.lease(lease());
    assert!(net.uplink(UPLINK));
    let (mut up, link, listening) = upstream_stack();
    up.close(listening);
    let id = net.connect(upstream(8080), 1).unwrap();
    let mut now = 1;
    pump(&mut net, &mut up, link, &mut now);
    assert_eq!(net.connected(), Some((id, None)));
    assert_eq!(net.open(), 0);
}

mod quic {
    use ferrgate_ring::{
        Bytes, Endpoint as Peer, HEADER, Kind, MOST_PAYLOAD, Reader, Writer, decode_datagram,
    };

    use super::*;

    const CAPACITY: usize = 65_536;
    const PORT: u16 = 443;
    const INDEX: u32 = 1;

    fn mixed() -> Plan {
        let mut plan = plan();
        plan.steered_udp.push(PORT);
        plan.listeners = vec![
            listener(PORT),
            Listener {
                udp: true,
                ..listener(PORT)
            },
        ];
        plan
    }

    fn server() -> Endpoint {
        Endpoint::new(IpAddress::V4(Ipv4::new(SERVER)), PORT)
    }

    fn peer(port: u16) -> Peer {
        Peer::V4 {
            address: CLIENT,
            port,
        }
    }

    /// The two sides of one link ring, in the same roles as in the units.
    struct Link {
        memory: Vec<u8>,
        reader: Reader,
        writer: Writer,
        buffer: [u8; MOST_PAYLOAD],
    }

    impl Link {
        fn new() -> Self {
            let mut memory = vec![0; HEADER + CAPACITY];
            let reader = Reader::create(&mut Bytes(&mut memory), CAPACITY).unwrap();
            let writer = Writer::attach(&Bytes(&mut memory)).unwrap();
            Self {
                memory,
                reader,
                writer,
                buffer: [0; MOST_PAYLOAD],
            }
        }

        fn pump(&mut self, world: &mut World) -> bool {
            world
                .net
                .to_quic(
                    &mut self.writer,
                    &mut Bytes(&mut self.memory),
                    &mut self.buffer,
                    world.now,
                )
                .unwrap()
        }

        fn take(&mut self) -> Option<(u32, Peer, &[u8])> {
            let got = self
                .reader
                .receive(&mut Bytes(&mut self.memory), &mut self.buffer)
                .unwrap()?;
            assert_eq!(got.kind, Kind::Datagram);
            let (source, bytes) = decode_datagram(&self.buffer[..got.length]).unwrap();
            Some((got.connection, source, bytes))
        }

        fn reply(&mut self, id: u32, to: Peer, bytes: &[u8]) {
            assert!(
                self.writer
                    .send_datagram(&mut Bytes(&mut self.memory), id, &to, bytes)
                    .unwrap()
            );
        }

        fn flush(&mut self, world: &mut World) {
            assert!(
                world
                    .net
                    .from_quic(
                        &mut self.reader,
                        &mut Bytes(&mut self.memory),
                        &mut self.buffer,
                        world.now
                    )
                    .unwrap()
            );
        }
    }

    fn socket(world: &mut World, port: u16) -> SocketId {
        let id = world.client.open_udp(Family::V4);
        world
            .client
            .bind(id, Endpoint::new(IpAddress::V4(Ipv4::new(CLIENT)), port))
            .unwrap();
        id
    }

    fn send(world: &mut World, socket: SocketId, bytes: &[u8]) {
        assert_eq!(
            world.client.send(socket, bytes, Some(server()), world.now),
            Ok(bytes.len())
        );
        world.settle();
    }

    #[test]
    fn udp_needs_its_own_grant_and_can_share_a_tcp_port() {
        let mut plan = mixed();
        plan.steered_udp.clear();
        assert!(matches!(
            Net::new(plan, &[1; 32]),
            Err(PlanError::NotSteered(PORT))
        ));
        let mut duplicate = mixed();
        duplicate.listeners.push(duplicate.listeners[1]);
        assert!(matches!(
            Net::new(duplicate, &[1; 32]),
            Err(PlanError::Twice(PORT))
        ));
        let mut world = World::with(mixed());
        let client = socket(&mut world, 9001);
        send(&mut world, client, b"udp");
        assert_eq!(world.net.open(), 0);
        let _tcp = world.connect(PORT);
        assert_eq!(world.net.open(), 1);
        let mut inbound = Link::new();
        assert!(inbound.pump(&mut world));
        assert_eq!(inbound.take(), Some((INDEX, peer(9001), b"udp".as_slice())));
    }

    #[test]
    fn udp_alone_uses_index_zero_and_never_opens_tcp() {
        let mut plan = mixed();
        plan.steered.clear();
        plan.listeners.remove(0);
        let mut world = World::with(plan);
        let _tcp = world.connect(PORT);
        assert_eq!(world.net.open(), 0);
        let client = socket(&mut world, 9001);
        let mut inbound = Link::new();
        send(&mut world, client, b"initial");
        assert!(inbound.pump(&mut world));
        assert_eq!(inbound.take(), Some((0, peer(9001), b"initial".as_slice())));
        let mut outbound = Link::new();
        outbound.reply(0, peer(9001), b"retry");
        outbound.flush(&mut world);
        world.settle();
        let mut body = [0; 5];
        let reply = world.client.recv(client, &mut body, false).unwrap();
        assert_eq!(reply.remote, Some(server()));
        assert_eq!(&body, b"retry");
    }

    #[test]
    fn two_udp_peers_keep_their_tags_and_boundaries_and_replies_set_df() {
        let mut world = World::with(mixed());
        let a = socket(&mut world, 9001);
        let b = socket(&mut world, 9002);
        let mut inbound = Link::new();
        let mut outbound = Link::new();
        send(&mut world, a, &[0xa1; 1200]);
        send(&mut world, b, b"second");
        assert!(inbound.pump(&mut world));
        assert!(inbound.pump(&mut world));
        assert!(!inbound.pump(&mut world));
        assert_eq!(
            inbound.take(),
            Some((INDEX, peer(9001), [0xa1; 1200].as_slice()))
        );
        assert_eq!(
            inbound.take(),
            Some((INDEX, peer(9002), b"second".as_slice()))
        );
        assert!(inbound.take().is_none());
        outbound.reply(INDEX, peer(9002), b"to b");
        outbound.reply(INDEX, peer(9001), &[0xc1; 1472]);
        outbound.flush(&mut world);
        for size in [4, 1472] {
            let frame = world
                .net
                .frame_out(world.now)
                .expect("one frame per datagram");
            assert_eq!(
                frame.len(),
                (14 + 20 + 8 + size).max(60),
                "Ethernet padding"
            );
            assert_eq!(&frame[12..14], &[8, 0], "IPv4");
            assert_eq!(&frame[20..22], &[0x40, 0], "DF and no fragment");
            assert_eq!(frame[23], 17, "UDP");
            world.client.receive(world.link, &frame, world.now);
        }
        assert!(world.net.frame_out(world.now).is_none());
        let mut body = [0; 1500];
        for (socket, expected) in [(a, [0xc1; 1472].as_slice()), (b, b"to b")] {
            let answer = world.client.recv(socket, &mut body, false).unwrap();
            assert_eq!(answer.remote, Some(server()));
            assert_eq!(&body[..answer.bytes], expected);
        }
    }

    #[test]
    fn replies_require_a_recent_peer_on_the_same_udp_socket_and_lease() {
        let mut world = World::with(mixed());
        let client = socket(&mut world, 9001);
        send(&mut world, client, b"hello");
        let mut inbound = Link::new();
        assert!(inbound.pump(&mut world));
        let mut outbound = Link::new();
        outbound.reply(0, peer(9001), b"tcp");
        outbound.reply(999, peer(9001), b"no such listener");
        outbound.reply(INDEX, peer(9002), b"unknown peer");
        outbound.reply(
            INDEX,
            Peer::V6 {
                address: [1; 16],
                port: 9001,
            },
            b"v6",
        );
        outbound.reply(INDEX, peer(9001), &[7; 1473]);
        assert!(
            outbound
                .writer
                .send(
                    &mut Bytes(&mut outbound.memory),
                    INDEX,
                    Kind::Data,
                    b"stream"
                )
                .unwrap()
        );
        outbound.flush(&mut world);
        assert!(world.net.frame_out(world.now).is_none());
        world.now += 15_000;
        outbound.reply(INDEX, peer(9001), b"expired");
        outbound.flush(&mut world);
        assert!(world.net.frame_out(world.now).is_none());
        send(&mut world, client, b"refresh");
        assert!(inbound.pump(&mut world));
        world.net.lease_gone();
        world.net.lease(lease());
        outbound.reply(INDEX, peer(9001), b"old lease");
        outbound.flush(&mut world);
        assert!(world.net.frame_out(world.now).is_none());
    }

    #[test]
    fn a_pressed_ring_keeps_the_packet_and_an_oversize_datagram_is_never_cut() {
        let mut world = World::with(mixed());
        let client = socket(&mut world, 9001);
        let mut inbound = Link::new();
        while inbound
            .writer
            .send_datagram(&mut Bytes(&mut inbound.memory), INDEX, &peer(9), &[1; 1200])
            .unwrap()
        {}
        send(&mut world, client, b"queued");
        assert!(!inbound.pump(&mut world));
        while inbound.take().is_some() {}
        assert!(inbound.pump(&mut world));
        assert_eq!(
            inbound.take(),
            Some((INDEX, peer(9001), b"queued".as_slice()))
        );
        send(&mut world, client, &[0; MOST_PAYLOAD]);
        assert!(inbound.pump(&mut world));
        assert!(inbound.take().is_none());
        send(&mut world, client, b"next");
        assert!(inbound.pump(&mut world));
        assert_eq!(
            inbound.take(),
            Some((INDEX, peer(9001), b"next".as_slice()))
        );
    }
}

/// netd's doorbells come to the port the unit's links ring.
#[test]
fn a_doorbell_of_netds_is_no_links() {
    for key in [ferrix_netring::BELL_SUBMIT, ferrix_netring::BELL_COMPLETE] {
        assert_eq!(ferrgate_unit::link_of(key), None);
    }
}
