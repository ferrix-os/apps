//! A test image of an upstream (never in a deployment): a unit of the test
//! service on fg-net's `uplink` wire, with its own Ferrix TCP/IP stack at
//! 10.0.3.2, answering HTTP/1.1 on port 8080, its connections kept alive.
//! Its answer names the request line, the forwarding fields and the body's
//! length it was given, the connection's number and requests, and how many
//! connections are open; `/slow` answers after 1.5 s, `/big` with 200000
//! bytes, and carries a `Server` and
//! an `X-Powered-By` that ferrgate must drop, so the client can see what
//! went up and what came back. It never ends: a unit's end ends the whole
//! service.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_unit::{Unit, now, read};
use ferrix_net::iface::Address;
use ferrix_net::{Config, Endpoint, Family, Interface, IpAddress, IpCidr, Ipv4, SocketId, Stack};
use ferrix_rt::native::Signals;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The upstream's MAC.
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x00, 0x01, 0x02];
/// Its address.
const ADDRESS: [u8; 4] = [10, 0, 3, 2];
/// Its port.
const PORT: u16 = 8080;

/// Milliseconds on the monotonic clock.
fn millis() -> u64 {
    now().checked_div(1_000_000).unwrap_or(0)
}

/// A connection: what it sent, and whether it was answered.
struct Asked {
    socket: SocketId,
    /// The connection's number, from 1, in the order accepted.
    number: u32,
    /// Bytes read, not yet a whole request.
    request: Vec<u8>,
    /// Requests answered on it.
    served: u32,
    /// An answer held until its time (the slow path).
    held: Option<(u64, Vec<u8>)>,
    /// Bytes of answers not yet taken by the stack.
    out: Vec<u8>,
    /// Close once `out` is sent: the client asked, or ended.
    closing: bool,
    gone: bool,
}

/// How long the slow path holds its answer, in milliseconds.
const SLOW: u64 = 1_500;
/// The big path's body, in bytes.
const BIG: usize = 200_000;

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-test-upstream: {why}");
            return 1;
        }
    };
    let Some(wire) = unit.end("uplink") else {
        ferrix_rt::notice!("fg-test-upstream: no `uplink` link");
        return 2;
    };
    let mut stack = Stack::new(Config::default());
    stack.seed(now());
    let link = stack.add_interface(Interface::ethernet(0, b"eth0", MAC, 1500));
    let _ = stack.set_up(link, true);
    let address = IpAddress::V4(Ipv4::new(ADDRESS));
    let _ = stack.add_address(
        link,
        Address {
            cidr: IpCidr::new(address, 24),
            peer: None,
        },
    );
    let listening = stack.open_tcp(Family::V4);
    if stack
        .bind(listening, Endpoint::new(address, PORT))
        .and_then(|()| stack.listen(listening, 8))
        .is_err()
    {
        ferrix_rt::notice!("fg-test-upstream: port 8080 refused");
        return 3;
    }
    ferrix_rt::notice!(
        "fg-test-upstream start {}: at 10.0.3.2:8080 on fg-net's uplink",
        unit.generation
    );
    let mut frame = vec![0_u8; 2048];
    let mut chunk = vec![0_u8; 4096];
    let mut asked: Vec<Asked> = Vec::new();
    let mut accepted: u32 = 0;
    loop {
        let at = millis();
        while let Ok(Some((length, _))) = read(&wire, &mut frame) {
            stack.receive(link, frame.get(..length).unwrap_or(&[]), at);
        }
        while let Ok(socket) = stack.accept(listening) {
            accepted = accepted.saturating_add(1);
            asked.push(Asked {
                socket,
                number: accepted,
                request: Vec::new(),
                served: 0,
                held: None,
                out: Vec::new(),
                closing: false,
                gone: false,
            });
        }
        let open = u32::try_from(asked.len()).unwrap_or(u32::MAX);
        for one in &mut asked {
            serve(&mut stack, one, &mut chunk, at, open);
        }
        asked.retain(|one| !one.gone);
        while let Some(out) = stack.poll_transmit(at) {
            let _ = wire.write(&out.frame);
        }
        if stack.poll_at().is_some_and(|due| due <= at) {
            stack.on_timer(at);
        }
        let _ = wire.wait_one(
            Signals::READABLE,
            Deadline::At(now().saturating_add(2_000_000)),
        );
    }
}

/// Read what `one` sent; answer each whole request (the slow path at its
/// time); send what is pending; close when asked to or when the client has.
fn serve(stack: &mut Stack, one: &mut Asked, chunk: &mut [u8], at: u64, open: u32) {
    loop {
        match stack.recv(one.socket, chunk, false) {
            Ok(received) if received.bytes > 0 => one
                .request
                .extend_from_slice(chunk.get(..received.bytes).unwrap_or(&[])),
            Ok(_) => {
                one.closing = true;
                break;
            }
            Err(_) => break,
        }
    }
    if let Some((due, answer)) = one.held.take() {
        if at < due {
            one.held = Some((due, answer));
        } else {
            one.out.extend_from_slice(&answer);
        }
    }
    if one.held.is_none() {
        answer(one, at, open);
    }
    if !one.out.is_empty()
        && let Ok(taken) = stack.send(one.socket, &one.out, None, at)
    {
        let _ = one.out.drain(..taken.min(one.out.len()));
    }
    if one.closing && one.out.is_empty() && one.held.is_none() {
        stack.close(one.socket);
        one.gone = true;
    }
}

/// The next whole request in `one`'s bytes, answered: what it was asked,
/// the forwarding fields, the body's length, the connection's number and
/// its requests, and how many connections are open; the slow path held
/// [`SLOW`] ms, the big path [`BIG`] bytes.
fn answer(one: &mut Asked, at: u64, open: u32) {
    let Some(head_end) = one
        .request
        .windows(4)
        .position(|four| four == b"\r\n\r\n")
        .map(|at| at.saturating_add(4))
    else {
        return;
    };
    let text = String::from_utf8_lossy(one.request.get(..head_end).unwrap_or(&[])).into_owned();
    let length: usize = field(&text, "content-length").parse().unwrap_or(0);
    let received = one.request.len().saturating_sub(head_end);
    if received < length {
        return;
    }
    let _ = one.request.drain(..head_end.saturating_add(length));
    one.served = one.served.saturating_add(1);
    one.closing |= field(&text, "connection").eq_ignore_ascii_case("close");
    let line = text.lines().next().unwrap_or("");
    let path = line.split(' ').nth(1).unwrap_or("");
    let body = if path == "/big" {
        "z".repeat(BIG)
    } else {
        format!(
            "upstream answered: {line}; x-forwarded-for {}; x-forwarded-proto {}; body {length} bytes; conn {} req {} open {open}\n",
            field(&text, "x-forwarded-for"),
            field(&text, "x-forwarded-proto"),
            one.number,
            one.served
        )
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nServer: test-upstream\r\nX-Powered-By: test\r\n\r\n{body}",
        body.len()
    );
    if path == "/slow" {
        one.held = Some((at.saturating_add(SLOW), response.into_bytes()));
    } else {
        one.out.extend_from_slice(response.as_bytes());
    }
}

/// A field's value in a request's text, lower-case name; `-` when absent.
fn field<'a>(text: &'a str, name: &str) -> &'a str {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map_or("-", |(_, value)| value.trim())
}
