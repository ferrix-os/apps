#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use ferrgate_proto::Endpoint;
use ferrgate_ring::{Bytes, Received};

use super::*;

const CAPACITY: usize = 4096;
const SIZE: usize = ferrgate_ring::HEADER + CAPACITY;

/// Four rings as plain bytes, each made by its reader.
struct World {
    network_in: Vec<u8>,
    network_out: Vec<u8>,
    application_in: Vec<u8>,
    application_out: Vec<u8>,
    /// The network side's writer into the child, and reader of its output.
    net_writer: Writer,
    net_reader: Reader,
    /// The application side's writer into the child, and reader of its output.
    app_writer: Writer,
    app_reader: Reader,
}

fn world() -> (World, Child<Cleartext>) {
    let mut network_in = vec![0; SIZE];
    let mut network_out = vec![0; SIZE];
    let mut application_in = vec![0; SIZE];
    let mut application_out = vec![0; SIZE];
    let child_net_in = Reader::create(&mut Bytes(&mut network_in), CAPACITY).unwrap();
    let net_reader = Reader::create(&mut Bytes(&mut network_out), CAPACITY).unwrap();
    let child_app_in = Reader::create(&mut Bytes(&mut application_in), CAPACITY).unwrap();
    let app_reader = Reader::create(&mut Bytes(&mut application_out), CAPACITY).unwrap();
    let net_writer = Writer::attach(&Bytes(&mut network_in)).unwrap();
    let child_net_out = Writer::attach(&Bytes(&mut network_out)).unwrap();
    let app_writer = Writer::attach(&Bytes(&mut application_in)).unwrap();
    let child_app_out = Writer::attach(&Bytes(&mut application_out)).unwrap();
    let child = Child::new(
        Cleartext,
        Side::new(child_net_in, child_net_out),
        Side::new(child_app_in, child_app_out),
    );
    (
        World {
            network_in,
            network_out,
            application_in,
            application_out,
            net_writer,
            net_reader,
            app_writer,
            app_reader,
        },
        child,
    )
}

impl World {
    fn turn(&mut self, child: &mut Child<Cleartext>) -> Out {
        let mut rings = Rings {
            network_in: Bytes(&mut self.network_in),
            network_out: Bytes(&mut self.network_out),
            application_in: Bytes(&mut self.application_in),
            application_out: Bytes(&mut self.application_out),
        };
        child.turn(&mut rings, 64)
    }

    fn network_sends(&mut self, connection: u32, kind: Kind, payload: &[u8]) -> bool {
        self.net_writer
            .send(&mut Bytes(&mut self.network_in), connection, kind, payload)
            .unwrap()
    }

    fn application_sends(&mut self, connection: u32, kind: Kind, payload: &[u8]) -> bool {
        self.app_writer
            .send(
                &mut Bytes(&mut self.application_in),
                connection,
                kind,
                payload,
            )
            .unwrap()
    }

    fn at_application(&mut self) -> Vec<(Received, Vec<u8>)> {
        let mut out = Vec::new();
        let mut buffer = [0_u8; MOST_PAYLOAD];
        while let Some(received) = self
            .app_reader
            .receive(&mut Bytes(&mut self.application_out), &mut buffer)
            .unwrap()
        {
            out.push((received, buffer[..received.length].to_vec()));
        }
        out
    }

    fn at_network(&mut self) -> Vec<(Received, Vec<u8>)> {
        let mut out = Vec::new();
        let mut buffer = [0_u8; MOST_PAYLOAD];
        while let Some(received) = self
            .net_reader
            .receive(&mut Bytes(&mut self.network_out), &mut buffer)
            .unwrap()
        {
            out.push((received, buffer[..received.length].to_vec()));
        }
        out
    }
}

fn endpoint(port: u16) -> Endpoint {
    let mut address = [0; 16];
    address[..4].copy_from_slice(&[192, 0, 2, 1]);
    Endpoint {
        address,
        v6: false,
        port,
    }
}

fn accepted(connection: u32) -> Message {
    Message::Accepted {
        connection,
        listener: 0,
        peer: endpoint(50_000),
        local: endpoint(80),
    }
}

#[test]
fn the_supervisor_hears_ready_and_pong() {
    let (_, mut child) = world();
    assert_eq!(child.life(), Life::Starting);
    assert_eq!(child.started(), Message::Ready);
    assert_eq!(child.life(), Life::Ready);
    assert_eq!(
        child.supervisor_said(&Message::Ping { nonce: 9 }),
        Some(Message::Pong { nonce: 9 })
    );
    assert_eq!(child.supervisor_said(&Message::Ready), None);
}

#[test]
fn a_cleartext_connection_is_opened_and_its_bytes_pass_both_ways() {
    let (mut world, mut child) = world();
    let _ = child.started();
    let out = child.network_control(&accepted(7));
    assert_eq!(
        out.control_to_application,
        [Message::Opened {
            connection: 7,
            listener: 0,
            peer: endpoint(50_000),
            tls: false,
            alpn: Alpn::None,
            sni: Name::EMPTY,
        }]
    );
    assert!(world.network_sends(7, Kind::Data, b"GET / HTTP/1.1\r\n"));
    assert!(world.application_sends(7, Kind::Data, b"HTTP/1.1 200 OK\r\n"));
    assert!(world.application_sends(7, Kind::End, b""));
    let _ = world.turn(&mut child);
    let up = world.at_application();
    assert_eq!(up.len(), 1);
    assert_eq!(up[0].0.connection, 7);
    assert_eq!(up[0].1, b"GET / HTTP/1.1\r\n");
    let down = world.at_network();
    assert_eq!(down.len(), 2);
    assert_eq!(down[0].1, b"HTTP/1.1 200 OK\r\n");
    assert_eq!(down[1].0.kind, Kind::End);
}

#[test]
fn control_messages_cross_the_child() {
    let (_, mut child) = world();
    let closed = Message::Closed {
        connection: 3,
        why: Why::Finished,
    };
    assert_eq!(
        child.network_control(&closed).control_to_application,
        [closed]
    );
    let close = Message::Close {
        connection: 3,
        graceful: true,
    };
    assert_eq!(
        child.application_control(&close).control_to_network,
        [close]
    );
    child.stop();
    assert_eq!(
        child.network_control(&accepted(4)).control_to_network,
        [Message::Close {
            connection: 4,
            graceful: false
        }]
    );
}

#[test]
fn a_full_ring_queues_within_its_bound_then_resets_the_connection() {
    let (mut world, mut child) = world();
    let chunk = vec![1_u8; 1000];
    let mut reset = false;
    // The application never reads: its ring fills, then the queue, then the
    // connection is reset rather than buffered further.
    for _ in 0..400 {
        while world.network_sends(5, Kind::Data, &chunk) {}
        let out = world.turn(&mut child);
        if out.control_to_network.contains(&Message::Close {
            connection: 5,
            graceful: false,
        }) {
            reset = true;
            break;
        }
    }
    assert!(reset);
    // Once the application reads, the reset is what reaches it last.
    let mut last = None;
    for _ in 0..1000 {
        let records = world.at_application();
        if let Some(record) = records.last() {
            last = Some(record.0.kind);
        }
        let _ = world.turn(&mut child);
        if records.is_empty() {
            break;
        }
    }
    assert_eq!(last, Some(Kind::Reset));
}

#[test]
fn a_corrupt_ring_gives_its_side_up() {
    let (mut world, mut child) = world();
    // The network side claims to have written more than a ring.
    world.network_in[16..24].copy_from_slice(&(CAPACITY as u64 * 2).to_le_bytes());
    let _ = world.turn(&mut child);
    assert_eq!(child.sides_dead(), (true, false));
}

#[test]
fn a_record_that_overtakes_its_announcement_waits_a_turn() {
    let (mut world, mut child) = world();
    assert!(world.network_sends(7, Kind::Data, b"early"));
    let rings = Rings {
        network_in: Bytes(&mut world.network_in),
        network_out: Bytes(&mut world.network_out),
        application_in: Bytes(&mut world.application_in),
        application_out: Bytes(&mut world.application_out),
    };
    child.look(&rings);
    // Between the look and the turn, as another process does.
    assert!(world.network_sends(8, Kind::Data, b"late"));
    world.turn(&mut child);
    let taken = |world: &mut World| -> Vec<u32> {
        let records = world.at_application();
        records.iter().map(|(got, _)| got.connection).collect()
    };
    assert_eq!(taken(&mut world), [7]);
    world.turn(&mut child);
    assert_eq!(taken(&mut world), [8]);
}
