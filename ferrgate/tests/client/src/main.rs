//! A test image of a client (never in a deployment): a unit of the test
//! service, holding the `from` end of fg-net's `wire` link in netd's place.
//! It runs its own Ferrix TCP/IP stack at 10.0.2.2, asks 10.0.2.15:80 for
//! `/` once a second, and says what came back, so a request is seen served
//! end to end by fg-net, fg-http and fg-files, each a process of its own.
//! It never ends: a unit's end ends the whole service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_unit::{Unit, now, read, sleep};
use ferrix_net::iface::Address;
use ferrix_net::route::Origin;
use ferrix_net::{
    Config, Endpoint, Family, Interface, IpAddress, IpCidr, Ipv4, Route, SocketId, Stack,
};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The client's MAC.
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x00, 0x00, 0x02];
/// The client's address.
const CLIENT: [u8; 4] = [10, 0, 2, 2];
/// ferrgate's.
const SERVER: [u8; 4] = [10, 0, 2, 15];
/// How many times it asks.
const ASKS: u32 = 120;

/// Milliseconds on the monotonic clock.
fn millis() -> u64 {
    now().checked_div(1_000_000).unwrap_or(0)
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-client: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("wire") else {
        ferrix_rt::notice!("fg-test-client: no `wire` link");
        return 2;
    };
    let (mut stack, link) = stack();
    ferrix_rt::notice!(
        "fg-test-client start {}: at 10.0.2.2 on fg-net's wire",
        unit.generation
    );
    for ask in 0..ASKS {
        let answer = get(&mut stack, link, &wire);
        let verdict = ferrgate_test_client::verdict(&answer);
        let (status, marked) = (verdict.status, verdict.marked);
        if verdict.served() {
            ferrix_rt::notice!(
                "fg-test-client: GET / answered {status} through fg-net, fg-http and fg-files, {} bytes, the bundle's page (ask {ask})",
                answer.len()
            );
        } else {
            ferrix_rt::notice!(
                "fg-test-client: GET / answered `{status}`, {} bytes, the page {} (ask {ask})",
                answer.len(),
                if marked { "found" } else { "not found" }
            );
        }
        sleep(1_000_000_000);
    }
    // A unit's end ends the service: stay, quietly.
    loop {
        sleep(60_000_000_000);
    }
}

/// The client's stack: one interface on the wire, its address, a route.
fn stack() -> (Stack, u32) {
    let mut stack = Stack::new(Config::default());
    stack.seed(now());
    let link = stack.add_interface(Interface::ethernet(0, b"eth0", MAC, 1500));
    let _ = stack.set_up(link, true);
    let _ = stack.add_address(
        link,
        Address {
            cidr: IpCidr::new(IpAddress::V4(Ipv4::new(CLIENT)), 24),
            peer: None,
        },
    );
    stack.routes_mut().add(Route {
        destination: IpCidr::new(IpAddress::V4(Ipv4::UNSPECIFIED), 0),
        gateway: None,
        interface: link,
        metric: 100,
        origin: Origin::Static,
    });
    (stack, link)
}

/// Move frames between the stack and the wire, and the stack's timers.
fn pump(stack: &mut Stack, link: u32, wire: &Channel<Kernel>, frame: &mut [u8]) {
    let at = millis();
    while let Some(out) = stack.poll_transmit(at) {
        let _ = wire.write(&out.frame);
    }
    while let Ok(Some((length, _))) = read(wire, frame) {
        stack.receive(link, frame.get(..length).unwrap_or(&[]), at);
    }
    if stack.poll_at().is_some_and(|due| due <= at) {
        stack.on_timer(at);
    }
}

/// One `GET /` with `Connection: close`: what came back, within 5 s.
fn get(stack: &mut Stack, link: u32, wire: &Channel<Kernel>) -> Vec<u8> {
    let request: &[u8] = b"GET / HTTP/1.1\r\nHost: 10.0.2.15\r\nConnection: close\r\n\r\n";
    let socket: SocketId = stack.open_tcp(Family::V4);
    let server = Endpoint::new(IpAddress::V4(Ipv4::new(SERVER)), 80);
    let _ = stack.connect(socket, server, millis());
    let mut frame = vec![0_u8; 2048];
    let mut chunk = vec![0_u8; 4096];
    let mut answer = Vec::new();
    let mut sent = 0;
    let deadline = now().saturating_add(5_000_000_000);
    while now() < deadline {
        pump(stack, link, wire, &mut frame);
        if sent < request.len()
            && let Ok(taken) =
                stack.send(socket, request.get(sent..).unwrap_or(&[]), None, millis())
        {
            sent = sent.saturating_add(taken);
        }
        match stack.recv(socket, &mut chunk, false) {
            Ok(received) if received.bytes > 0 => {
                answer.extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[]));
                continue;
            }
            Ok(_) if sent == request.len() => break,
            _ => {}
        }
        let _ = wire.wait_one(
            Signals::READABLE,
            Deadline::At(now().saturating_add(1_000_000)),
        );
    }
    stack.close(socket);
    for _ in 0..20 {
        pump(stack, link, wire, &mut frame);
    }
    answer
}
