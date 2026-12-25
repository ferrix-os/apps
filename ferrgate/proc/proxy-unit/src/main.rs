//! `fg-proxy` (`docs/PROCESSES.md` §4.1): a unit of the service answering
//! `fg-http`'s requests for a proxied route (its `proxy` link) from the
//! plan's upstream, by d11t's `ferrgate-proxy`: the upstream request written
//! by ferrgate, the upstream's response read strictly, the client's made
//! from it, a 502 or 504 when the upstream fails or is slow. Its upstream
//! connections are `fg-net`'s (its `sock` link): it asks for each with
//! `Connect` and has no socket of its own.
//!
//! Its upstream and route are the plan's (the configuration handed to it).
//! A plan with no proxied route leaves it idle: it stays up and serves
//! nothing, since a unit's end restarts the whole service.
//!
//! Requests are concurrent: each is a job with its own exchange, and as
//! many run at once as the pool has connections ([`POOL`]); the rest wait
//! their turn. A connection the upstream answered reusably goes back to the
//! pool's idle set and the next request takes it; an idle one is closed
//! after [`IDLE_MS`].

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_heap as _;
use ferrgate_http1::{HttpDate, Limits};
use ferrgate_proto::{Endpoint, MOST, Message, decode, encode};
use ferrgate_proxy::exchange::{Exchange, Outcome, Timeouts};
use ferrgate_proxy::pool::{ConnectionId, Pool, Take};
use ferrgate_proxy::request::Upstream;
use ferrgate_proxy_unit::{
    CHUNK, MOST_REQUEST, Start, answer, chunk, read_cancel, read_request, start, upstream_request,
};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Bell, Joined, Unit, join, now, read, ring, wall_seconds};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;

ferrix_rt::entry!(main);

/// The sock link's rings' capacity.
const RING: usize = 65_536;
/// The most upstream connections at once: the pool's cap.
const POOL: usize = 2;
/// The most requests at once, running or waiting their turn.
const AT_ONCE: usize = 64;
/// An idle connection's life, in milliseconds.
const IDLE_MS: u64 = 30_000;
/// The longest sleep with nothing to do: a message on either link wakes it.
const CEILING: u64 = 1_000_000_000;
/// The longest sleep while requests run: their timeouts are checked so.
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
    let (upstream, route) = match start(ferrgate_unit::config::upstream(&config)) {
        Start::Serve { to, route } => (to, route),
        Start::Idle => {
            // No proxied route: stay up, serving nothing, so the service
            // stays up (a unit's end restarts the whole service).
            ferrix_rt::notice!(
                "fg-proxy start {}: the plan has no proxied route; idle",
                unit.generation
            );
            loop {
                ferrgate_unit::sleep(3_600_000_000_000);
            }
        }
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
    let Ok(mut bell) = Bell::new(2) else {
        ferrix_rt::notice!("fg-proxy: no bell");
        return 4;
    };
    ferrix_rt::notice!(
        "fg-proxy start {}: the plan's upstream {} through fg-net's sock link, at most {POOL} connections",
        unit.generation,
        route.host
    );
    let mut state = State {
        proxy,
        sock,
        rings,
        pool: Pool::new(POOL),
        upstream,
        route,
        record,
        jobs: BTreeMap::new(),
        waiting: VecDeque::new(),
        connections: BTreeMap::new(),
        served: 0,
    };
    loop {
        let moved = match state.turn() {
            Ok(moved) => moved,
            Err(why) => {
                ferrix_rt::notice!("fg-proxy: {why}");
                return 5;
            }
        };
        if !moved {
            let ceiling = if state.jobs.is_empty() { CEILING } else { TICK };
            bell.wait(&[&state.proxy, &state.sock], now().saturating_add(ceiling));
        }
    }
}

/// One request: its exchange, and where it stands.
struct Job {
    exchange: Exchange,
    /// The upstream request, until sent.
    request: Vec<u8>,
    /// The client's bytes so far.
    out: Vec<u8>,
    /// Its upstream connection, once it has one.
    connection: Option<ConnectionId>,
}

/// An upstream connection: the job it serves, if any, and whether fg-net
/// has opened it.
#[derive(Clone, Copy)]
struct Upstreamed {
    job: Option<u64>,
    open: bool,
}

/// The process's state.
struct State {
    proxy: Channel<Kernel>,
    sock: Channel<Kernel>,
    rings: Joined,
    pool: Pool,
    /// The plan's upstream.
    upstream: Endpoint,
    route: Upstream,
    record: Box<[u8; MOST_PAYLOAD]>,
    /// The requests, by fg-http's id.
    jobs: BTreeMap<u64, Job>,
    /// Jobs waiting for a connection, in order.
    waiting: VecDeque<u64>,
    /// The upstream connections, by the pool's id.
    connections: BTreeMap<u32, Upstreamed>,
    served: u64,
}

impl State {
    /// One turn: whether anything moved.
    fn turn(&mut self) -> Result<bool, &'static str> {
        let mut moved = self.requests()?;
        moved |= self.dispatch();
        moved |= self.control()?;
        moved |= self.records();
        moved |= self.ticks();
        for id in self.pool.expire(millis(), IDLE_MS) {
            self.end(id);
        }
        Ok(moved)
    }

    /// New requests from fg-http.
    fn requests(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut message = vec![0_u8; MOST_REQUEST];
        while let Some((length, _)) = read(&self.proxy, &mut message)? {
            moved = true;
            self.request(message.get(..length).unwrap_or(&[]));
        }
        Ok(moved)
    }

    /// Take a request: a job waiting for a connection, or its 502 now.
    fn request(&mut self, message: &[u8]) {
        if let Some(id) = read_cancel(message) {
            self.cancel(id);
            return;
        }
        let date = date_now();
        let Ok(request) = read_request(message) else {
            // Not a request: fg-http is wrong, and there is no id to answer.
            ferrix_rt::notice!("fg-proxy: a message that is not a request");
            return;
        };
        let mut exchange =
            Exchange::new(request.side, Limits::DEFAULT, Timeouts::DEFAULT, millis());
        let bytes = match upstream_request(&request, &self.route) {
            Ok(bytes) if self.jobs.len() < AT_ONCE => bytes,
            Ok(_) => {
                ferrix_rt::notice!("fg-proxy: past {AT_ONCE} requests at once");
                return self.fail(request.id, &mut exchange, &date);
            }
            Err(status) => {
                ferrix_rt::notice!("fg-proxy: the request did not read again: {}", status.0);
                return self.fail(request.id, &mut exchange, &date);
            }
        };
        self.jobs.insert(
            request.id,
            Job {
                exchange,
                request: bytes,
                out: Vec::new(),
                connection: None,
            },
        );
        self.waiting.push_back(request.id);
    }

    /// Drop job `id`, and the upstream connection it was on: what the upstream
    /// still sends there is nobody's.
    fn cancel(&mut self, id: u64) {
        self.waiting.retain(|waiting| *waiting != id);
        let Some(job) = self.jobs.remove(&id) else {
            return;
        };
        if let Some(connection) = job.connection {
            self.connections.remove(&connection.0);
            self.pool.closed(connection);
            self.end(connection);
        }
    }

    /// Answer job `id` 502 at once.
    fn fail(&mut self, id: u64, exchange: &mut Exchange, date: &HttpDate) {
        let mut out = Vec::new();
        let outcome = exchange.connect_failed(date, &mut out);
        reply(&self.proxy, id, &out, close_of(outcome));
    }

    /// Give waiting jobs connections: an idle one, a new one, or none
    /// past the cap.
    fn dispatch(&mut self) -> bool {
        let mut moved = false;
        while let Some(&id) = self.waiting.front() {
            let connection = match self.pool.take() {
                Take::Idle(connection) => {
                    self.connections.insert(
                        connection.0,
                        Upstreamed {
                            job: Some(id),
                            open: true,
                        },
                    );
                    connection
                }
                Take::Open(connection) => {
                    tell(
                        &self.sock,
                        &Message::Connect {
                            connection: connection.0,
                            to: self.upstream,
                        },
                    );
                    self.connections.insert(
                        connection.0,
                        Upstreamed {
                            job: Some(id),
                            open: false,
                        },
                    );
                    connection
                }
                Take::Full => break,
            };
            moved = true;
            self.waiting.pop_front();
            if let Some(job) = self.jobs.get_mut(&id) {
                job.connection = Some(connection);
            }
            if self
                .connections
                .get(&connection.0)
                .is_some_and(|up| up.open)
            {
                self.send(id);
            }
        }
        moved
    }

    /// Job `id`'s connection is open: its request goes up.
    fn send(&mut self, id: u64) {
        let Some(job) = self.jobs.get_mut(&id) else {
            return;
        };
        let Some(connection) = job.connection else {
            return;
        };
        job.exchange.connected();
        let request = core::mem::take(&mut job.request);
        let mut outgoing = self.rings.outgoing();
        for piece in request.chunks(MOST_PAYLOAD) {
            // The ring holds 64 KiB; a request is at most 64 KiB and the
            // ring is drained by fg-net as it goes, so a full ring is rare.
            let mut tries = 0_u32;
            while !self
                .rings
                .writer
                .send(&mut outgoing, connection.0, Kind::Data, piece)
                .unwrap_or(false)
                && tries < 5_000
            {
                ring(&self.sock);
                ferrgate_unit::sleep(1_000_000);
                tries = tries.saturating_add(1);
            }
        }
        ring(&self.sock);
        job.exchange.request_sent(millis());
    }

    /// fg-net's control: a connection opened or closed.
    fn control(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&self.sock, &mut message)? {
            moved = true;
            match decode(message.get(..length).unwrap_or(&[])) {
                Ok(Message::Connected { connection, .. }) => {
                    let job = self.connections.get_mut(&connection).and_then(|up| {
                        up.open = true;
                        up.job
                    });
                    if let Some(job) = job {
                        self.send(job);
                    }
                }
                Ok(Message::Closed { connection, .. }) => self.closed(connection),
                _ => {}
            }
        }
        Ok(moved)
    }

    /// Connection `connection` is gone: its job, if it had one not yet
    /// answered, is answered as the exchange says.
    fn closed(&mut self, connection: u32) {
        let Some(up) = self.connections.remove(&connection) else {
            return;
        };
        self.pool.closed(ConnectionId(connection));
        let Some(id) = up.job else {
            return;
        };
        let date = date_now();
        if let Some(job) = self.jobs.get_mut(&id) {
            let outcome = if up.open {
                job.exchange.upstream_closed(&date, &mut job.out)
            } else {
                job.exchange.connect_failed(&date, &mut job.out)
            };
            let outcome = if outcome == Outcome::Continue {
                job.exchange.connect_failed(&date, &mut job.out)
            } else {
                outcome
            };
            self.finish(id, outcome, false);
        }
    }

    /// The upstreams' bytes, each to its connection's job.
    fn records(&mut self) -> bool {
        let mut moved = false;
        let date = date_now();
        let mut incoming = self.rings.incoming();
        let pressed = self.rings.reader.pressed(&incoming).unwrap_or(false);
        let mut settled = Vec::new();
        while let Ok(Some(got)) = self.rings.reader.receive(&mut incoming, &mut self.record) {
            moved = true;
            let job = self.connections.get(&got.connection).and_then(|up| up.job);
            let Some(id) = job else {
                // An idle connection the upstream ended: it leaves the pool.
                if got.kind != Kind::Data {
                    settled.push((got.connection, None));
                }
                continue;
            };
            let Some(job) = self.jobs.get_mut(&id) else {
                continue;
            };
            let outcome = if got.kind == Kind::Data {
                let bytes = self.record.get(..got.length).unwrap_or(&[]);
                job.exchange.upstream(bytes, millis(), &date, &mut job.out)
            } else {
                job.exchange.upstream_closed(&date, &mut job.out)
            };
            if outcome != Outcome::Continue {
                settled.push((got.connection, Some((id, outcome))));
            }
        }
        // Room is free in a ring that was full: the writer's bell.
        if pressed && moved {
            ring(&self.sock);
        }
        for (connection, done) in settled {
            match done {
                Some((id, outcome)) => self.finish(id, outcome, true),
                None => {
                    self.connections.remove(&connection);
                    self.pool.closed(ConnectionId(connection));
                    self.end(ConnectionId(connection));
                }
            }
        }
        moved
    }

    /// The jobs' timeouts.
    fn ticks(&mut self) -> bool {
        let date = date_now();
        let now = millis();
        let mut late = Vec::new();
        for (&id, job) in &mut self.jobs {
            if job.connection.is_none() {
                continue;
            }
            let outcome = job.exchange.tick(now, &date, &mut job.out);
            if outcome != Outcome::Continue {
                late.push((id, outcome));
            }
        }
        let moved = !late.is_empty();
        for (id, outcome) in late {
            self.finish(id, outcome, true);
        }
        moved
    }

    /// Job `id` settled: its answer to fg-http, its connection back to the
    /// pool when the upstream left it reusable, else ended (`live`: the
    /// connection is still there to end).
    fn finish(&mut self, id: u64, outcome: Outcome, live: bool) {
        let Some(job) = self.jobs.remove(&id) else {
            return;
        };
        reply(&self.proxy, id, &job.out, close_of(outcome));
        if let Outcome::Failed { status, why, .. } = outcome {
            ferrix_rt::notice!("fg-proxy: answered {status}: {why:?}");
        } else {
            self.served = self.served.saturating_add(1);
            if self.served == 1 {
                ferrix_rt::notice!("fg-proxy: first upstream answer relayed");
            }
        }
        let Some(connection) = job.connection else {
            return;
        };
        let reusable = live && matches!(outcome, Outcome::Done { reusable: true, .. });
        if self.pool.give_back(connection, reusable, millis()) && reusable {
            if let Some(up) = self.connections.get_mut(&connection.0) {
                up.job = None;
            }
        } else if live {
            self.connections.remove(&connection.0);
            self.end(connection);
        }
    }

    /// End connection `id`: an end record, which fg-net closes it on.
    fn end(&mut self, id: ConnectionId) {
        self.connections.remove(&id.0);
        let mut outgoing = self.rings.outgoing();
        let _ = self.rings.writer.send(&mut outgoing, id.0, Kind::End, &[]);
        ring(&self.sock);
    }
}

/// Whether fg-http closes its client after an outcome.
const fn close_of(outcome: Outcome) -> bool {
    match outcome {
        Outcome::Done { close_client, .. } | Outcome::Failed { close_client, .. } => close_client,
        Outcome::Continue => true,
    }
}

/// The answer to request `id`: its head, then its chunks, together.
fn reply(proxy: &Channel<Kernel>, id: u64, response: &[u8], close_client: bool) {
    let length = u32::try_from(response.len()).unwrap_or(u32::MAX);
    let _ = proxy.write(&answer(id, close_client, length));
    for piece in response.chunks(CHUNK) {
        let _ = proxy.write(&chunk(id, piece));
    }
}

/// Send a control message to fg-net.
fn tell(link: &Channel<Kernel>, message: &Message) {
    let mut bytes = [0_u8; MOST];
    if let Ok(length) = encode(message, &mut bytes) {
        let _ = link.write(bytes.get(..length).unwrap_or(&[]));
    }
}

/// The `Date` to send now: the wall clock when the kernel answers it, else
/// none (RFC 9110 §6.6.1: no clock, no `Date`). The customer counts the
/// kernel's RTC-from-boot clock as reasonably accurate (Ferrix's
/// docs/backlog/DECISIONS.md, 2026-12-12).
fn date_now() -> HttpDate {
    wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix)
}
