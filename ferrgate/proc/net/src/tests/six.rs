//! Over IPv6: the client on one side is the router and everybody behind it,
//! and every frame `fg-net` sends is held to the rules `netd` holds it to.

use ferrix_netswitch::steer::{Declared, Held, Steering};

use super::*;

const OURS: [u8; 16] = [0x20, 1, 0xD, 0xB8, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0x91];
const ROUTER: [u8; 16] = [0xFE, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];

/// The `last` address of the client network `net`.
fn far(net: u8, last: u8) -> [u8; 16] {
    [0x20, 1, 0xD, 0xB8, 0, 9, 0, net, 0, 0, 0, 0, 0, 0, 0, last]
}

fn six(address: [u8; 16]) -> IpAddress {
    IpAddress::V6(Ipv6::new(address))
}

fn lease_six() -> LeaseSix {
    LeaseSix {
        address: OURS,
        router: Some(ROUTER),
    }
}

/// A world with an IPv6 address alone, a UDP listener on 443, and clients in two
/// networks.
struct Six {
    world: World,
    rules: Steering,
}

impl Six {
    fn new() -> Six {
        let mut plan = plan();
        plan.steered_udp = vec![443];
        plan.listeners.push(Listener {
            udp: true,
            ..listener(443)
        });
        let mut world = World::with(plan);
        world.net.lease_gone();
        world.net.lease_six(Some(lease_six()));
        for address in [ROUTER, far(1, 7), far(1, 8), far(2, 7)] {
            let cidr = IpCidr::new(six(address), 128);
            let address = Address { cidr, peer: None };
            world.client.add_address(world.link, address).unwrap();
        }
        world.client.routes_mut().add(Route {
            destination: IpCidr::new(six(OURS), 128),
            gateway: None,
            interface: world.link,
            metric: 100,
            origin: Origin::Static,
        });
        let mut rules = Steering::new(SERVER_MAC);
        let mut declared = Declared::default();
        declared.tcp[0] = 80;
        declared.udp[0] = 443;
        (declared.tcp_count, declared.udp_count) = (1, 1);
        rules.declare(0, declared).unwrap();
        Six { world, rules }
    }

    /// Move frames until nothing moves, each of the server's held to the rules. The
    /// Linux side answers for the address, so `fg-net` hears no solicitation.
    fn settle(&mut self) {
        let held = Held {
            four: None,
            six: Some(OURS),
        };
        let world = &mut self.world;
        for _ in 0..2_000 {
            let mut moved = false;
            while let Some(outgoing) = world.client.poll_transmit(world.now) {
                moved = true;
                let frame = &outgoing.frame;
                let asks = frame.get(20) == Some(&58) && frame.get(54) == Some(&135);
                if asks {
                    answer(&mut world.client, world.link, frame, world.now);
                } else {
                    world.net.frame_in(frame, world.now);
                }
            }
            while let Some(frame) = world.net.frame_out(world.now) {
                moved = true;
                assert_eq!(self.rules.from_unit(0, &frame, held), Ok(()), "{frame:x?}");
                world.client.receive(world.link, &frame, world.now);
            }
            moved |= world.serve();
            if !moved {
                let next = [world.client.poll_at(), world.net.poll_at()];
                match next.into_iter().flatten().min() {
                    Some(at) if at <= world.now + 50 => {
                        world.now = at.max(world.now) + 1;
                        world.client.on_timer(world.now);
                        world.net.on_timer(world.now);
                    }
                    _ => return,
                }
            }
        }
        panic!("the wire never settled");
    }

    fn connect(&mut self, from: [u8; 16]) -> SocketId {
        let world = &mut self.world;
        let socket = world.client.open_tcp(Family::V6);
        world
            .client
            .bind(socket, Endpoint::new(six(from), 0))
            .unwrap();
        let _ = world
            .client
            .connect(socket, Endpoint::new(six(OURS), 80), world.now);
        self.settle();
        socket
    }

    /// Ask on `socket`, and what came back.
    fn get(&mut self, socket: SocketId) -> String {
        let ask = b"GET / HTTP/1.1\r\nHost: a\r\n\r\n";
        let _ = self.world.client.send(socket, ask, None, self.world.now);
        self.settle();
        String::from_utf8(self.world.drain(socket)).unwrap()
    }
}

/// The Linux side's advertisement for a solicitation in `frame`.
fn answer(client: &mut Stack, link: u32, frame: &[u8], now: Millis) {
    use ferrix_netwire::{ethernet, icmpv6, ipv6};
    let asker: [u8; 16] = frame[22..38].try_into().unwrap();
    let body = [&[0x60, 0, 0, 0][..], &OURS, &[2, 1], &SERVER_MAC].concat();
    let mut out = vec![0; 14 + 40 + 4 + body.len()];
    ethernet::Header {
        destination: CLIENT_MAC,
        source: SERVER_MAC,
        vlan: None,
        ethertype: ethernet::ethertype::IPV6,
    }
    .emit(&mut out)
    .unwrap();
    ipv6::Header {
        traffic_class: 0,
        flow_label: 0,
        next_header: 58,
        hop_limit: 255,
        source: OURS,
        destination: asker,
    }
    .emit(4 + body.len(), &mut out[14..])
    .unwrap();
    icmpv6::Message {
        kind: 136,
        code: 0,
        body: &body,
    }
    .emit(OURS, asker, &mut out[54..])
    .unwrap();
    client.receive(link, &out, now);
}

#[test]
fn a_file_is_served_over_ipv6_through_the_router() {
    let mut world = Six::new();
    let socket = world.connect(far(1, 7));
    assert!(world.get(socket).ends_with(INDEX));
    // A lease of the other family comes and goes without it.
    world.world.net.lease(lease());
    world.world.net.lease_gone();
    let got = world.get(socket);
    assert!(
        got.ends_with(INDEX),
        "{got:?} {} {:?} {}",
        world.world.net.open(),
        world.world.client.readiness(socket),
        world.world.now
    );
    // Another router changes the way, not the connection.
    world.world.net.lease_six(Some(LeaseSix {
        address: OURS,
        router: None,
    }));
    world.world.net.lease_six(Some(lease_six()));
    assert!(world.get(socket).ends_with(INDEX));
    world.world.net.lease_six(None);
    assert_eq!(world.world.net.open(), 0);
    let late = world.connect(far(1, 8));
    assert_eq!(world.get(late), "");
}

#[test]
fn an_ipv6_client_is_its_network() {
    let mut world = Six::new();
    let held: Vec<SocketId> = [7, 8].map(|last| world.connect(far(1, last))).into();
    assert_eq!(world.world.net.open(), 2);
    // At the cap of two for the network: a third address of it finds no place yet,
    // another network does.
    let _third = world.connect(far(1, 7));
    assert_eq!(world.world.net.open(), 2);
    let other = world.connect(far(2, 7));
    assert_eq!(world.world.net.open(), 3);
    assert!(world.get(other).ends_with(INDEX));
    assert!(world.get(held[0]).ends_with(INDEX));
}

#[test]
fn datagrams_cross_with_their_ipv6_peer_and_go_back_to_it_alone() {
    use ferrgate_ring::decode_datagram;
    use ferrgate_ring::{Bytes, Endpoint as Peer, HEADER, Kind, MOST_PAYLOAD, Reader, Writer};
    let mut world = Six::new();
    let mut in_ring = vec![0; HEADER + 65_536];
    let mut out_ring = vec![0; HEADER + 65_536];
    let mut quic_in = Reader::create(&mut Bytes(&mut in_ring), 65_536).unwrap();
    let mut to_quic = Writer::attach(&Bytes(&mut in_ring)).unwrap();
    let mut from_quic = Reader::create(&mut Bytes(&mut out_ring), 65_536).unwrap();
    let mut quic_out = Writer::attach(&Bytes(&mut out_ring)).unwrap();
    let mut buffer = Box::new([0; MOST_PAYLOAD]);

    let inner = &mut world.world;
    let socket = inner.client.open_udp(Family::V6);
    let from = Endpoint::new(six(far(1, 7)), 5_000);
    inner.client.bind(socket, from).unwrap();
    let to = Endpoint::new(six(OURS), 443);
    inner
        .client
        .send(socket, &[7; 1_200], Some(to), inner.now)
        .unwrap();
    world.settle();
    let inner = &mut world.world;
    let now = inner.now;
    let mut bytes = Bytes(&mut in_ring);
    assert!(
        inner
            .net
            .to_quic(&mut to_quic, &mut bytes, &mut buffer, now)
            .unwrap()
    );
    let record = quic_in.receive(&mut bytes, &mut buffer).unwrap().unwrap();
    assert_eq!((record.connection, record.kind), (1, Kind::Datagram));
    let (peer, body) = decode_datagram(&buffer[..record.length]).unwrap();
    let tag = |last| Peer::V6 {
        address: far(1, last),
        port: 5_000,
    };
    assert_eq!((peer, body), (tag(7), &[7; 1_200][..]));
    // Back to it, and not to one that never wrote.
    let mut bytes = Bytes(&mut out_ring);
    for last in [8, 7] {
        let body = [last; 40];
        assert!(
            quic_out
                .send_datagram(&mut bytes, 1, &tag(last), &body)
                .unwrap()
        );
    }
    let inner = &mut world.world;
    inner
        .net
        .from_quic(&mut from_quic, &mut bytes, &mut buffer, now)
        .unwrap();
    world.settle();
    assert_eq!(world.world.drain(socket), [7; 40]);
}
