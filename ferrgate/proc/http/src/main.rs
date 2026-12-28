//! `fg-http` (`docs/PROCESSES.md` §4.1): a unit of the service. Plaintext
//! comes from `fg-tls` on the rings of its `plain` link or from `fg-net` (a
//! cleartext listener) on its `clear` link, each connection announced by an
//! `Opened`; its requests are read strictly and answered, a static route's files fetched from
//! `fg-files` on the `files` link, a proxied route's answers from `fg-proxy`
//! on the `proxy` link; the answers go back on the rings. It holds no key,
//! no file and no socket.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_fgconf::plan::{MiddlewareKind, Plan, Router, ServiceKind};
use ferrgate_heap as _;
use ferrgate_http::endpoint::Endpoint;
use ferrgate_http::fetches::{Completion, Fetches};
use ferrgate_http::{Limiter, Logbook, Proxy, Route, Site, Target};
use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{HttpDate, Options, RequestHead};
use ferrgate_proto::{MOST, Message, StreamId, decode, encode};
use ferrgate_proxy_unit::{Reading, answer_id};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Bell, Joined, Unit, encode_log, join, now, read, ring, wall_seconds};
use ferrix_rt::Kernel;
use ferrix_rt::native::channel::Channel;

ferrix_rt::entry!(main);

/// The rings' capacity.
const RING: usize = 65_536;
/// The longest sleep with nothing to do: a peer's bell wakes it before.
const CEILING: u64 = 1_000_000_000;
/// `fg-proxy` over its channel: requests sent without waiting, answers
/// read each turn.
struct RemoteProxy {
    link: Channel<Kernel>,
}

impl Proxy for RemoteProxy {
    fn send(
        &self,
        id: StreamId,
        head: &RequestHead,
        body: &[u8],
        peer: &ferrgate_proto::Endpoint,
        tls: bool,
        persist: Persist,
    ) -> bool {
        ferrgate_proxy_unit::request(id.to_wire(), head, body, peer, tls, persist)
            .is_ok_and(|request| self.link.write(&request).is_ok())
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    let mut unit = match Unit::start(bootstrap) {
        Ok(unit) => unit,
        Err(why) => {
            ferrix_rt::notice!("fg-http: {why}");
            return 1;
        }
    };
    let Some(config) = ferrgate_unit::plan(&unit, "fg-http") else {
        return 7;
    };
    let Some(files) = unit.end("files") else {
        ferrix_rt::notice!("fg-http: no `files` link");
        return 2;
    };
    // fg-tls's `plain` link for the TLS listeners, fg-net's `clear` link for
    // the cleartext ones. Connection ids are fg-net's on both.
    let mut peers = Vec::new();
    for plain in [unit.end("plain"), unit.end("clear")].into_iter().flatten() {
        match join(&plain, RING) {
            Ok(rings) => peers.push(Peer {
                plain,
                rings,
                waiting: VecDeque::new(),
            }),
            Err(why) => {
                ferrix_rt::notice!("fg-http: rings: {why}");
                return 3;
            }
        }
    }
    if peers.is_empty() {
        ferrix_rt::notice!("fg-http: no `plain` or `clear` link");
        return 2;
    }
    let remote = Fetches::default();
    let hidden = ferrgate_unit::config::static_files(&config).is_some_and(|(_, hidden)| hidden);
    // The proxied route, when the plan has one: fg-proxy on its link.
    let proxy = match (
        ferrgate_unit::config::proxied_prefix(&config),
        unit.end("proxy"),
    ) {
        (Some(_), Some(link)) => Some(RemoteProxy { link }),
        (Some(_), None) => {
            ferrix_rt::notice!("fg-http: the plan has a proxied route, and no `proxy` link");
            return 2;
        }
        (None, _) => None,
    };
    let headers: Vec<Vec<(String, String)>> = config
        .routers
        .iter()
        .map(|router| {
            router
                .middlewares
                .iter()
                .filter_map(|&at| match &config.middlewares.get(at)?.kind {
                    MiddlewareKind::Headers { set } => Some(set.clone()),
                    MiddlewareKind::StripPrefix { .. } => None,
                })
                .flatten()
                .collect()
        })
        .collect();
    let routes: Vec<Route<'_>> = config
        .routers
        .iter()
        .zip(&headers)
        .filter_map(|(router, headers)| route(&config, router, headers, proxy.as_ref()))
        .collect();
    let limiter = config
        .limits
        .requests
        .map(|rate| Limiter::new(rate, || now() / 1_000_000));
    let log = config
        .access_log
        .then(|| Logbook::new("tcp", None, wall_seconds));
    let site = Site {
        files: &remote,
        tls: false,
        policy: Policy::DEFAULT,
        hidden,
        routes: &routes,
        peer: None,
        sni: None,
        redirect: false,
        limiter: limiter.as_ref(),
        log: log.as_ref(),
        connection: 0,
    };
    ferrix_rt::notice!(
        "fg-http start {}: {} link(s) joined; the plan's {} router(s){}",
        unit.generation,
        peers.len(),
        routes.len(),
        if proxy.is_some() {
            ", its proxied route to fg-proxy"
        } else {
            ""
        }
    );
    let Ok(buffer): Result<Box<[u8; MOST_PAYLOAD]>, _> =
        vec![0_u8; MOST_PAYLOAD].into_boxed_slice().try_into()
    else {
        return 6;
    };
    let redirects = config
        .listeners
        .iter()
        .map(|listener| listener.redirect_to_https)
        .collect();
    // Its plain links, and fg-proxy's.
    let Ok(mut bell) = Bell::new(peers.len().saturating_add(2)) else {
        ferrix_rt::notice!("fg-http: no bell");
        return 6;
    };
    let mut state = State {
        endpoint: Endpoint::new(Options::default())
            .with_redirects(redirects)
            .with_h2(
                config
                    .listeners
                    .iter()
                    .map(|l| l.tls && l.protocols.h2)
                    .collect(),
                config.limits.h2_concurrent_streams,
                config.limits.h2_connection_window,
            ),
        peers,
        owners: BTreeMap::new(),
        buffer,
        readings: BTreeMap::new(),
        message: vec![0_u8; 65_536],
    };
    let mut facts = unit.facts();
    let mut log_at = 0_u64;
    loop {
        let moved = match state.turn(&site, proxy.as_ref(), &files, &remote) {
            Ok(moved) => moved,
            Err(why) => {
                ferrix_rt::notice!("fg-http: {why}");
                return 4;
            }
        };
        let mut own = state.endpoint.replies().to_vec();
        own.push(limiter.as_ref().map_or(0, Limiter::refused));
        own.push(log.as_ref().map_or(0, Logbook::lost));
        facts.tell(&own);
        if let (Some(log), Some(link)) = (&log, facts.link())
            && now() >= log_at
        {
            log_at = now().saturating_add(1_000_000_000);
            log.flush(|lines| link.write(&encode_log(lines)).is_ok());
        }
        if !moved {
            // A peer that frees room in a full ring rings this bell too.
            let ceiling = CEILING;
            let mut links: Vec<&Channel<Kernel>> =
                state.peers.iter().map(|peer| &peer.plain).collect();
            links.extend(proxy.as_ref().map(|proxy| &proxy.link));
            links.push(&files);
            bell.wait(&links, remote.deadline(now().saturating_add(ceiling)));
        }
    }
}

/// A router of the plan as fg-http follows it; `None` for one whose service
/// is not there.
fn route<'a>(
    config: &'a Plan,
    router: &'a Router,
    headers: &'a [(String, String)],
    proxy: Option<&'a RemoteProxy>,
) -> Option<Route<'a>> {
    let target = match &config.services.get(router.service)?.kind {
        ServiceKind::Static { .. } => Target::Files,
        ServiceKind::Proxy { .. } => Target::Proxy(proxy? as &dyn Proxy),
        ServiceKind::Redirect { to, permanent } => Target::Redirect {
            to,
            permanent: *permanent,
        },
    };
    let strip = router
        .middlewares
        .iter()
        .find_map(|&at| match &config.middlewares.get(at)?.kind {
            MiddlewareKind::StripPrefix { prefix } => Some(prefix.as_slice()),
            MiddlewareKind::Headers { .. } => None,
        })
        .unwrap_or(&[]);
    Some(Route {
        hosts: &router.rule.hosts,
        prefix: &router.rule.path_prefix,
        strip,
        headers,
        target,
    })
}

/// A process fg-http reads plaintext from: fg-tls, or fg-net for a
/// cleartext listener.
struct Peer {
    plain: Channel<Kernel>,
    rings: Joined,
    /// Answers waiting for room in its ring.
    waiting: VecDeque<(u32, Kind, Vec<u8>)>,
}

/// What fg-http holds while it runs.
struct State {
    endpoint: Endpoint,
    peers: Vec<Peer>,
    /// Which peer each open connection is on.
    owners: BTreeMap<u32, usize>,
    buffer: Box<[u8; MOST_PAYLOAD]>,
    /// fg-proxy's answers being read, by request id.
    readings: BTreeMap<u64, Reading>,
    message: Vec<u8>,
}

impl State {
    /// One turn: answers whether anything moved.
    fn turn(
        &mut self,
        site: &Site<'_>,
        proxy: Option<&RemoteProxy>,
        files: &Channel<Kernel>,
        remote: &Fetches,
    ) -> Result<bool, &'static str> {
        let tick = self
            .endpoint
            .tick(now().checked_div(1_000_000).unwrap_or(0));
        for record in tick.records {
            if let Some(peer) = self
                .owners
                .get(&record.0)
                .and_then(|at| self.peers.get_mut(*at))
            {
                peer.waiting.push_back(record);
            }
        }
        for message in tick.control {
            if let Message::Close { connection, .. } = message
                && let Some(peer) = self
                    .owners
                    .get(&connection)
                    .and_then(|at| self.peers.get(*at))
            {
                send(&peer.plain, &[message]);
            }
        }
        let mut moved = match proxy {
            Some(proxy) => self.answers(proxy, site)?,
            None => false,
        };
        moved |= self.file_answers(site, files, remote)?;
        let gone = self.endpoint.take_gone();
        if let Some(proxy) = proxy {
            for id in gone {
                let _ = proxy.link.write(&ferrgate_proxy_unit::cancel(id.to_wire()));
            }
        }
        for at in 0..self.peers.len() {
            // What is in the ring before its control is read has been announced
            // by it; a later record waits for the next turn.
            let written = self
                .peers
                .get(at)
                .and_then(|peer| peer.rings.reader.written(&peer.rings.incoming()).ok())
                .unwrap_or(u64::MAX);
            moved |= self.control(at)?;
            moved |= self.records(at, site, written);
            let flushed = self.flush(at)?;
            if flushed && let Some(peer) = self.peers.get(at) {
                ring(&peer.plain);
            }
            moved |= flushed;
        }
        Ok(moved)
    }

    /// Never wait for a file while other streams have work to do.
    fn file_answers(
        &mut self,
        site: &Site<'_>,
        files: &Channel<Kernel>,
        remote: &Fetches,
    ) -> Result<bool, &'static str> {
        let mut moved = false;
        if let Some(done) = remote.poll(
            now(),
            |id, ticket| self.endpoint.waiting_file(id, ticket),
            |request| files.write(request).is_ok(),
        ) {
            self.file_ready(site, done);
            return Ok(true);
        }
        for _ in 0..16 {
            let Some((length, _)) = read(files, &mut self.message)? else {
                break;
            };
            moved = true;
            if let Some(done) = remote.receive(self.message.get(..length).unwrap_or_default()) {
                self.file_ready(site, done);
                break;
            }
        }
        Ok(moved)
    }

    fn file_ready(&mut self, site: &Site<'_>, done: Completion) {
        let answer = self
            .endpoint
            .fetched(done.id, done.ticket, done.file, site, &date_now());
        if let Some(peer) = self
            .owners
            .get(&done.id.connection)
            .and_then(|at| self.peers.get_mut(*at))
        {
            peer.waiting.extend(answer.records);
            send(&peer.plain, &answer.control);
        }
    }

    /// fg-proxy's answers: each, once whole, written on its connection.
    fn answers(&mut self, proxy: &RemoteProxy, site: &Site<'_>) -> Result<bool, &'static str> {
        let mut moved = false;
        while let Some((length, _)) = read(&proxy.link, &mut self.message)? {
            moved = true;
            let message = core::mem::take(&mut self.message);
            let whole = self.take(message.get(..length).unwrap_or(&[]));
            self.message = message;
            if let Some((id, reading)) = whole {
                self.deliver(id, &reading, site);
            }
        }
        Ok(moved)
    }

    /// One answer message read: its answer, once whole.
    fn take(&mut self, message: &[u8]) -> Option<(u64, Reading)> {
        let id = answer_id(message)?;
        let whole = match self.readings.get_mut(&id) {
            Some(reading) => reading.chunk(message).is_ok().then(|| reading.whole()),
            None => Reading::head(message).ok().map(|reading| {
                let whole = reading.whole();
                self.readings.insert(id, reading);
                whole
            }),
        };
        match whole {
            Some(true) => self.readings.remove(&id).map(|reading| (id, reading)),
            Some(false) => None,
            None => {
                self.readings.remove(&id);
                None
            }
        }
    }

    /// A whole answer to request `id`, written to its connection's peer's
    /// ring.
    fn deliver(&mut self, id: u64, reading: &Reading, site: &Site<'_>) {
        let id = StreamId::from_wire(id);
        let answer =
            self.endpoint
                .answered(id, &reading.bytes, reading.close_client, site, &date_now());
        if let Some(peer) = self
            .owners
            .get(&id.connection)
            .copied()
            .and_then(|at| self.peers.get_mut(at))
        {
            peer.waiting.extend(answer.records);
            send(&peer.plain, &answer.control);
        }
    }

    /// Control from peer `at`: connections opened and closed.
    fn control(&mut self, at: usize) -> Result<bool, &'static str> {
        let Some(peer) = self.peers.get(at) else {
            return Ok(false);
        };
        let mut moved = false;
        let mut records = Vec::new();
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&peer.plain, &mut message)? {
            moved = true;
            if let Ok(control) = decode(message.get(..length).unwrap_or(&[])) {
                match control {
                    Message::Opened { connection, .. } => {
                        self.owners.insert(connection, at);
                    }
                    Message::Closed { connection, .. } => {
                        self.owners.remove(&connection);
                    }
                    _ => {}
                }
                let answer = self.endpoint.control(&control);
                for (connection, why) in &answer.refused {
                    ferrix_rt::notice!("fg-http: connection {connection} closed: {why}");
                }
                records.extend(answer.records);
                send(&peer.plain, &answer.control);
            }
        }
        if let Some(peer) = self.peers.get_mut(at) {
            peer.waiting.extend(records);
        }
        Ok(moved)
    }

    /// Records from peer `at`: plaintext, answered.
    fn records(&mut self, at: usize, site: &Site<'_>, written: u64) -> bool {
        let Some(peer) = self.peers.get_mut(at) else {
            return false;
        };
        let mut moved = false;
        let date = date_now();
        self.endpoint
            .set_time(now().checked_div(1_000_000).unwrap_or(0));
        let mut incoming = peer.rings.incoming();
        let pressed = peer.rings.reader.pressed(&incoming).unwrap_or(false);
        // Let the outgoing ring drain before accepting a further burst
        // of requests that would all need their responses buffered.
        while peer.waiting.len() < 64
            && let Ok(Some(record)) =
                peer.rings
                    .reader
                    .receive_until(&mut incoming, &mut self.buffer, written)
        {
            moved = true;
            // A record for a connection another peer opened is not this
            // peer's to send.
            if self.owners.get(&record.connection) != Some(&at) {
                continue;
            }
            let payload = self.buffer.get(..record.length).unwrap_or(&[]);
            let answer = self
                .endpoint
                .record(record.connection, record.kind, payload, site, &date);
            peer.waiting.extend(answer.records);
            send(&peer.plain, &answer.control);
        }
        // Room is free in a ring that was full: the writer's bell.
        if pressed && moved {
            ring(&peer.plain);
        }
        moved
    }

    /// Answers into peer `at`'s ring, as it has room.
    fn flush(&mut self, at: usize) -> Result<bool, &'static str> {
        let Some(peer) = self.peers.get_mut(at) else {
            return Ok(false);
        };
        let mut moved = false;
        let mut outgoing = peer.rings.outgoing();
        while let Some((connection, kind, payload)) = peer.waiting.front() {
            if !peer
                .rings
                .writer
                .send(&mut outgoing, *connection, *kind, payload)
                .map_err(|_| "a peer's ring is corrupt")?
            {
                break;
            }
            moved = true;
            peer.waiting.pop_front();
        }
        Ok(moved)
    }
}

/// Send control messages on `link`.
fn send(link: &Channel<Kernel>, messages: &[Message]) {
    let mut bytes = [0_u8; MOST];
    for message in messages {
        if let Ok(length) = encode(message, &mut bytes) {
            let _ = link.write(bytes.get(..length).unwrap_or(&[]));
        }
    }
}

/// The `Date` to send now: the wall clock when the kernel answers it, else
/// none (RFC 9110 §6.6.1: no clock, no `Date`). The customer counts the
/// kernel's RTC-from-boot clock as reasonably accurate (Ferrix's
/// docs/backlog/DECISIONS.md, 2026-12-12).
fn date_now() -> HttpDate {
    wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix)
}
