//! `fg-proxy` (`docs/PROCESSES.md` §4.1): a unit of the service answering
//! `fg-http`'s requests for a proxied route (its `proxy` link) from the
//! plan's upstream, by d11t's `ferrgate-proxy`: the upstream request written
//! by ferrgate, the upstream's response read strictly, the client's made
//! from it, a 502 or 504 when the upstream fails or is slow. Its upstream
//! connections are `fg-net`'s (its `sock` link): it asks for each with
//! `Connect` and has no socket of its own.
//!
//! Its upstream and route are the plan's (the configuration handed to it).
//!
//! One request at a time, as `fg-http` asks (it waits for each answer), and
//! one upstream connection for each, closed after it: the pool's reuse
//! comes with the request channel's concurrency.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_http1::{HttpDate, Limits};
use ferrgate_proto::{Endpoint, MOST, Message, decode, encode};
use ferrgate_proxy::exchange::{Exchange, Outcome, Timeouts};
use ferrgate_proxy::pool::{ConnectionId, Pool, Take};
use ferrgate_proxy::request::Upstream;
use ferrgate_proxy_unit::{CHUNK, MOST_REQUEST, answer, chunk, read_request, upstream_request};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Joined, Unit, join, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The sock link's rings' capacity.
const RING: usize = 65_536;
/// The most upstream connections at once.
const POOL: usize = 4;
/// The longest sleep with nothing to do: fg-http's request or fg-net's bell
/// (a message on the link) wakes it before.
const CEILING: u64 = 1_000_000_000;
/// The longest sleep while an upstream answer is awaited: its timeouts are
/// checked this often.
const TICK: u64 = 100_000_000;

/// Milliseconds on the monotonic clock.
fn millis() -> u64 {
    now().checked_div(1_000_000).unwrap_or(0)
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-proxy: {why}");
            return 1;
        }
    };
    let Some(config) = ferrgate_unit::plan(&unit, "fg-proxy") else {
        return 6;
    };
    let Some(([a, b, c, d], port, pass_host)) = ferrgate_unit::config::upstream(&config) else {
        ferrix_rt::notice!("fg-proxy: the plan has no proxy service");
        return 6;
    };
    let upstream = Endpoint {
        address: [a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        v6: false,
        port,
    };
    let (Some(proxy), Some(sock)) = (unit.end("proxy"), unit.end("sock")) else {
        ferrix_rt::notice!("fg-proxy: no `proxy` or `sock` link");
        return 2;
    };
    let rings = match join(&sock, RING) {
        Ok(rings) => rings,
        Err(why) => {
            ferrix_rt::notice!("fg-proxy: rings: {why}");
            return 3;
        }
    };
    let Ok(record): Result<Box<[u8; MOST_PAYLOAD]>, _> =
        vec![0_u8; MOST_PAYLOAD].into_boxed_slice().try_into()
    else {
        return 4;
    };
    ferrix_rt::notice!(
        "fg-proxy start {}: the plan's upstream {a}.{b}.{c}.{d}:{port} through fg-net's sock link",
        unit.generation
    );
    let mut state = State {
        sock,
        rings,
        pool: Pool::new(POOL),
        upstream,
        route: Upstream {
            host: alloc::format!("{a}.{b}.{c}.{d}:{port}"),
            pass_host,
        },
        record,
        served: 0,
    };
    let mut message = vec![0_u8; MOST_REQUEST];
    loop {
        match read(&proxy, &mut message) {
            Ok(Some((length, _))) => {
                let (response, close_client) = state.forward(message.get(..length).unwrap_or(&[]));
                reply(&proxy, &response, close_client);
            }
            Ok(None) => {
                state.drain();
                let _ = proxy.wait_one(
                    Signals::READABLE | Signals::PEER_CLOSED,
                    Deadline::At(now().saturating_add(CEILING)),
                );
            }
            Err(why) => {
                ferrix_rt::notice!("fg-proxy: {why}");
                return 5;
            }
        }
    }
}

/// The answer to fg-http: its head, then its chunks.
fn reply(proxy: &Channel<Kernel>, response: &[u8], close_client: bool) {
    let length = u32::try_from(response.len()).unwrap_or(u32::MAX);
    let _ = proxy.write(&answer(close_client, length));
    for piece in response.chunks(CHUNK) {
        let _ = proxy.write(&chunk(piece));
    }
}

/// The process's state.
struct State {
    sock: Channel<Kernel>,
    rings: Joined,
    pool: Pool,
    /// The plan's upstream.
    upstream: Endpoint,
    route: Upstream,
    record: Box<[u8; MOST_PAYLOAD]>,
    served: u64,
}

impl State {
    /// One request's answer, and whether fg-http closes its client after.
    fn forward(&mut self, message: &[u8]) -> (Vec<u8>, bool) {
        let date = HttpDate::NO_CLOCK;
        let mut out = Vec::new();
        let Ok(request) = read_request(message) else {
            // Not a request: fg-http is wrong, and its client gets a 502.
            let mut exchange = Exchange::new(
                ferrgate_proxy::exchange::ClientSide {
                    tls: true,
                    http10: false,
                    head_request: false,
                    persist: ferrgate_http1::response::Persist::Close,
                    policy: ferrgate_http1::response::Policy::DEFAULT,
                },
                Limits::DEFAULT,
                Timeouts::DEFAULT,
                millis(),
            );
            let _ = exchange.connect_failed(&date, &mut out);
            return (out, true);
        };
        let mut exchange =
            Exchange::new(request.side, Limits::DEFAULT, Timeouts::DEFAULT, millis());
        let bytes = match upstream_request(&request, &self.route) {
            Ok(bytes) => bytes,
            Err(status) => {
                ferrix_rt::notice!("fg-proxy: the request did not read again: {}", status.0);
                return finished(exchange.connect_failed(&date, &mut out), out);
            }
        };
        let Take::Open(id) = self.pool.take() else {
            ferrix_rt::notice!("fg-proxy: no upstream connection free");
            return finished(exchange.connect_failed(&date, &mut out), out);
        };
        if let Err(why) = self.open(id) {
            ferrix_rt::notice!("fg-proxy: no upstream connection: {why}");
            self.pool.closed(id);
            return finished(exchange.connect_failed(&date, &mut out), out);
        }
        exchange.connected();
        if !self.send(id, &bytes) {
            ferrix_rt::notice!("fg-proxy: the request did not fit the ring");
            self.end(id);
            return finished(exchange.connect_failed(&date, &mut out), out);
        }
        ring(&self.sock);
        exchange.request_sent(millis());
        let outcome = self.answer(id, &mut exchange, &date, &mut out);
        self.end(id);
        if let Outcome::Failed { status, why, .. } = outcome {
            ferrix_rt::notice!("fg-proxy: answered {status}: {why:?}");
        }
        if matches!(outcome, Outcome::Done { .. }) {
            self.served = self.served.saturating_add(1);
            if self.served == 1 {
                ferrix_rt::notice!("fg-proxy: first upstream answer relayed");
            }
        }
        finished(outcome, out)
    }

    /// Ask fg-net for connection `id` to the upstream: established within
    /// the connect timeout, or why not.
    fn open(&mut self, id: ConnectionId) -> Result<(), &'static str> {
        tell(
            &self.sock,
            &Message::Connect {
                connection: id.0,
                to: self.upstream,
            },
        );
        let deadline = now().saturating_add(Timeouts::DEFAULT.connect.saturating_mul(1_000_000));
        let mut message = [0_u8; MOST];
        while now() < deadline {
            match read(&self.sock, &mut message) {
                Ok(Some((length, _))) => match decode(message.get(..length).unwrap_or(&[])) {
                    Ok(Message::Connected { connection, .. }) if connection == id.0 => {
                        return Ok(());
                    }
                    Ok(Message::Closed { connection, .. }) if connection == id.0 => {
                        return Err("fg-net closed it");
                    }
                    _ => {}
                },
                Ok(None) => {
                    let _ = self
                        .sock
                        .wait_one(Signals::READABLE, Deadline::At(now().saturating_add(TICK)));
                }
                Err(_) => return Err("the sock link failed"),
            }
        }
        Err("no answer within the connect timeout")
    }

    /// The upstream request on the rings; whether it all went.
    fn send(&mut self, id: ConnectionId, bytes: &[u8]) -> bool {
        let deadline = now().saturating_add(5_000_000_000);
        for piece in bytes.chunks(MOST_PAYLOAD) {
            loop {
                let mut outgoing = self.rings.outgoing();
                if self
                    .rings
                    .writer
                    .send(&mut outgoing, id.0, Kind::Data, piece)
                    .is_ok_and(|sent| sent)
                {
                    break;
                }
                if now() >= deadline {
                    return false;
                }
                ferrgate_unit::sleep(1_000_000);
            }
        }
        true
    }

    /// Feed the upstream's bytes to the exchange until it settles.
    fn answer(
        &mut self,
        id: ConnectionId,
        exchange: &mut Exchange,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Outcome {
        loop {
            let mut incoming = self.rings.incoming();
            let mut moved = false;
            while let Ok(Some(got)) = self.rings.reader.receive(&mut incoming, &mut self.record) {
                moved = true;
                if got.connection != id.0 {
                    continue;
                }
                let outcome = if got.kind == Kind::Data {
                    let bytes = self.record.get(..got.length).unwrap_or(&[]);
                    exchange.upstream(bytes, millis(), date, out)
                } else {
                    exchange.upstream_closed(date, out)
                };
                if outcome != Outcome::Continue {
                    return outcome;
                }
            }
            let outcome = exchange.tick(millis(), date, out);
            if outcome != Outcome::Continue {
                return outcome;
            }
            if !moved {
                let _ = self
                    .sock
                    .wait_one(Signals::READABLE, Deadline::At(now().saturating_add(TICK)));
                self.drain_control();
            }
        }
    }

    /// Close connection `id`: an end record, and its place in the pool.
    fn end(&mut self, id: ConnectionId) {
        let mut outgoing = self.rings.outgoing();
        let _ = self.rings.writer.send(&mut outgoing, id.0, Kind::End, &[]);
        ring(&self.sock);
        let _ = self.pool.give_back(id, false, millis());
    }

    /// Between requests: records and control for connections already
    /// ended are dropped.
    fn drain(&mut self) {
        let mut incoming = self.rings.incoming();
        while let Ok(Some(_)) = self.rings.reader.receive(&mut incoming, &mut self.record) {}
        self.drain_control();
    }

    /// fg-net's control messages that need no answer.
    fn drain_control(&mut self) {
        let mut message = [0_u8; MOST];
        while let Ok(Some(_)) = read(&self.sock, &mut message) {}
    }
}

/// The client's bytes and whether fg-http closes it after.
fn finished(outcome: Outcome, out: Vec<u8>) -> (Vec<u8>, bool) {
    let close = match outcome {
        Outcome::Done { close_client, .. } | Outcome::Failed { close_client, .. } => close_client,
        Outcome::Continue => true,
    };
    (out, close)
}

/// Send a control message to fg-net.
fn tell(link: &Channel<Kernel>, message: &Message) {
    let mut bytes = [0_u8; MOST];
    if let Ok(length) = encode(message, &mut bytes) {
        let _ = link.write(bytes.get(..length).unwrap_or(&[]));
    }
}
