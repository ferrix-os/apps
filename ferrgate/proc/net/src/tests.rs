//! fg-net on the host, end to end: a client's own `ferrix-net` stack on one
//! side of a length of wire, `fg-net` on the other, and `fg-http`'s code
//! answering what arrives from a bundle.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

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
        max_connections: 4,
        max_per_address: 2,
        backlog: 8,
        idle: 15_000,
        allow_from: None,
        rate: None,
    }
}

fn plan() -> Plan {
    Plan {
        mac: SERVER_MAC,
        mtu: 1500,
        steered: vec![80, 443],
        listeners: vec![listener(80)],
        upstreams: vec![upstream(8080)],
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
    /// Connections handed to fg-http's code, and the bytes it read.
    handed: usize,
    read: usize,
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
        let mut net = Net::new(plan, 11).unwrap();
        net.lease(lease());
        let (client, link) = client();
        World {
            client,
            link,
            net,
            now: 1,
            http: BTreeMap::new(),
            bundle: build(&sources).unwrap(),
            handed: 0,
            read: 0,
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
            self.handed += 1;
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
            connection: 0,
        };
        let ids: Vec<u32> = self.http.keys().copied().collect();
        for id in ids {
            let mut buffer = [0_u8; 4096];
            match self.net.read(id, &mut buffer) {
                Read::Bytes(length) => {
                    self.read += length;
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
fn connections_left_open_from_one_address_are_freed_when_idle_and_a_good_client_is_served() {
    // The box's case: every client comes from one address (a relay), and
    // connections nobody ends held their places until none was left.
    let mut plan = plan();
    plan.listeners = vec![Listener {
        idle: 15_000,
        port: 80,
        max_connections: 64,
        max_per_address: 16,
        backlog: 32,
        allow_from: None,
        rate: None,
    }];
    let mut world = World::with(plan);
    let left: Vec<SocketId> = (0..16).map(|_| world.connect(80)).collect();
    world.settle();
    assert_eq!(world.net.open(), 16);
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
    assert_eq!(Net::new(bad, 1).err(), Some(PlanError::NotSteered(8080)));
    let mut twice = plan();
    twice.listeners.push(listener(80));
    assert_eq!(Net::new(twice, 1).err(), Some(PlanError::Twice(80)));
    let mut zero = plan();
    zero.listeners[0].max_connections = 0;
    assert_eq!(Net::new(zero, 1).err(), Some(PlanError::Limit(80)));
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
    let mut net = Net::new(plan(), 3).unwrap();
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
fn an_upstream_that_refuses_fails_its_connection() {
    let mut net = Net::new(plan(), 4).unwrap();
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

/// The admin listener's case (`docs/LIVE-CONTENT.md`, 12100 Q4): a client
/// outside `allow_from` is closed at accept. fg-http's code is never handed
/// the connection and reads none of its bytes.
#[test]
fn a_client_outside_the_allowed_range_is_refused_before_a_byte_is_read() {
    let mut plan = plan();
    plan.steered.push(9180);
    plan.listeners.push(Listener {
        allow_from: Some(([10, 8, 0, 0], 24)),
        ..listener(9180)
    });
    let mut world = World::with(plan);
    let socket = world.connect(9180);
    let _ = world.client.send(
        socket,
        b"PUT /.well-known/ferrgate/bundle HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\n\r\nFGUP",
        None,
        world.now,
    );
    world.settle();
    assert_eq!(world.handed, 0, "fg-http was handed the connection");
    assert_eq!(world.read, 0, "a byte of it was read");
    assert_eq!(world.net.kept_out(), (1, 0));
    assert_eq!(world.net.open(), 0);
    assert!(world.drain(socket).is_empty());
    // The public listener is not affected.
    let public = world.connect(80);
    world.client.send(public, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now).unwrap();
    world.settle();
    assert!(String::from_utf8(world.drain(public)).unwrap().starts_with("HTTP/1.1 200 OK"));
    assert_eq!(world.handed, 1);
}

/// Its control: the same client inside the range is handed on and read.
#[test]
fn a_client_inside_the_allowed_range_is_handed_on() {
    let mut plan = plan();
    plan.steered.push(9180);
    plan.listeners.push(Listener {
        allow_from: Some(([10, 0, 2, 0], 24)),
        ..listener(9180)
    });
    let mut world = World::with(plan);
    let socket = world.connect(9180);
    world.client.send(socket, b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", None, world.now).unwrap();
    world.settle();
    assert_eq!(world.handed, 1);
    assert!(world.read > 0);
    assert_eq!(world.net.kept_out(), (0, 0));
    assert!(String::from_utf8(world.drain(socket)).unwrap().starts_with("HTTP/1.1 200 OK"));
}

#[test]
fn a_rate_limited_listener_takes_so_many_connections_per_window() {
    let mut plan = plan();
    plan.listeners[0].rate = Some(2);
    plan.listeners[0].max_per_address = 4;
    let mut world = World::with(plan);
    let _first = world.connect(80);
    let _second = world.connect(80);
    let third = world.connect(80);
    world.settle();
    assert_eq!(world.handed, 2);
    assert_eq!(world.net.kept_out(), (0, 1));
    assert!(world.client.send(third, b"x", None, world.now).is_err() || world.drain(third).is_empty());
    // A window later, one more is taken.
    world.now += RATE_WINDOW;
    let _fourth = world.connect(80);
    world.settle();
    assert_eq!(world.handed, 3);
}

#[test]
fn a_prefix_holds_its_addresses_and_no_other() {
    let at = |a: [u8; 4]| ferrgate_proto::Endpoint {
        address: [a[0], a[1], a[2], a[3], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        v6: false,
        port: 1,
    };
    assert!(inside(&at([10, 8, 0, 7]), ([10, 8, 0, 0], 24)));
    assert!(inside(&at([10, 8, 0, 255]), ([10, 8, 0, 0], 24)));
    assert!(!inside(&at([10, 8, 1, 7]), ([10, 8, 0, 0], 24)));
    assert!(!inside(&at([10, 0, 2, 2]), ([10, 8, 0, 8], 32)));
    assert!(inside(&at([10, 8, 0, 8]), ([10, 8, 0, 8], 32)));
    assert!(inside(&at([192, 0, 2, 1]), ([0, 0, 0, 0], 0)));
    let v6 = ferrgate_proto::Endpoint { v6: true, ..at([10, 8, 0, 7]) };
    assert!(!inside(&v6, ([10, 8, 0, 0], 24)));
}
