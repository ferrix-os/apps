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
use ferrgate_files::{Fetch, Fetched, Files, wire};
use ferrgate_heap as _;
use ferrgate_http::endpoint::Endpoint;
use ferrgate_http::{Proxy, Route, Site, Target};
use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{HttpDate, Options, RequestHead};
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Bell, Joined, Unit, join, now, read, ring};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The rings' capacity.
const RING: usize = 65_536;
/// The longest sleep with nothing to do: a peer's bell wakes it before.
const CEILING: u64 = 1_000_000_000;
/// The wait while answers wait for room in a peer's ring.
const FLUSH: u64 = 2_000_000;
/// How long a fetch may take before it is answered 503.
const FETCH_PATIENCE: u64 = 2_000_000_000;

/// `fg-files` over its channel.
struct Remote {
    link: Channel<Kernel>,
}

/// The next message on `link`, waiting at most to `deadline`.
fn next(link: &Channel<Kernel>, buffer: &mut [u8], deadline: u64) -> Option<usize> {
    loop {
        match read(link, buffer) {
            Ok(Some((length, _))) => return Some(length),
            Ok(None) => {}
            Err(_) => return None,
        }
        if now() >= deadline {
            return None;
        }
        let _ = link.wait_one(
            Signals::READABLE | Signals::PEER_CLOSED,
            Deadline::At(deadline),
        );
    }
}

impl Files for Remote {
    fn fetch(&self, fetch: &Fetch<'_>) -> Fetched {
        let Ok(request) = wire::fetch(
            fetch.segments,
            fetch.directory,
            fetch.hidden,
            fetch.if_none_match,
        ) else {
            return Fetched::NotFound;
        };
        if self.link.write(&request).is_err() {
            return Fetched::Unavailable;
        }
        let deadline = now().saturating_add(FETCH_PATIENCE);
        let mut buffer = vec![0_u8; 65_536];
        let Some(length) = next(&self.link, &mut buffer, deadline) else {
            return Fetched::Unavailable;
        };
        let Ok(mut reading) = wire::Reading::head(buffer.get(..length).unwrap_or(&[])) else {
            return Fetched::Unavailable;
        };
        while !reading.whole() {
            let Some(length) = next(&self.link, &mut buffer, deadline) else {
                return Fetched::Unavailable;
            };
            if reading.chunk(buffer.get(..length).unwrap_or(&[])).is_err() {
                return Fetched::Unavailable;
            }
        }
        reading.done()
    }
}

/// How long fg-http waits for fg-proxy's answer: the upstream's first-byte
/// timeout and a margin (fg-proxy answers 504 at its own deadline).
const PROXY_PATIENCE: u64 = 40_000_000_000;

/// `fg-proxy` over its channel.
struct RemoteProxy {
    link: Channel<Kernel>,
}

impl Proxy for RemoteProxy {
    fn forward(
        &self,
        head: &RequestHead,
        body: &[u8],
        peer: &ferrgate_proto::Endpoint,
        tls: bool,
        persist: Persist,
    ) -> Option<(Vec<u8>, bool)> {
        let request = ferrgate_proxy_unit::request(head, body, peer, tls, persist).ok()?;
        self.link.write(&request).ok()?;
        let deadline = now().saturating_add(PROXY_PATIENCE);
        let mut buffer = vec![0_u8; 65_536];
        let length = next(&self.link, &mut buffer, deadline)?;
        let mut reading =
            ferrgate_proxy_unit::Reading::head(buffer.get(..length).unwrap_or(&[])).ok()?;
        while !reading.whole() {
            let length = next(&self.link, &mut buffer, deadline)?;
            reading.chunk(buffer.get(..length).unwrap_or(&[])).ok()?;
        }
        Some((reading.bytes, reading.close_client))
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
    let remote = Remote { link: files };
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
    let site = Site {
        files: &remote,
        tls: false,
        policy: Policy::DEFAULT,
        hidden,
        routes: &routes,
        peer: None,
        sni: None,
        redirect: false,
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
    let Ok(mut bell) = Bell::new(peers.len()) else {
        ferrix_rt::notice!("fg-http: no bell");
        return 6;
    };
    let mut state = State {
        endpoint: Endpoint::new(Options::default()).with_redirects(redirects),
        peers,
        owners: BTreeMap::new(),
        buffer,
    };
    loop {
        let moved = match state.turn(&site) {
            Ok(moved) => moved,
            Err(why) => {
                ferrix_rt::notice!("fg-http: {why}");
                return 4;
            }
        };
        if !moved {
            // A full ring frees no bell: look again soon while answers wait.
            let ceiling = if state.peers.iter().any(|peer| !peer.waiting.is_empty()) {
                FLUSH
            } else {
                CEILING
            };
            let links: Vec<&Channel<Kernel>> = state.peers.iter().map(|peer| &peer.plain).collect();
            bell.wait(&links, now().saturating_add(ceiling));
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
}

impl State {
    /// One turn: answers whether anything moved.
    fn turn(&mut self, site: &Site<'_>) -> Result<bool, &'static str> {
        let mut moved = false;
        for at in 0..self.peers.len() {
            moved |= self.control(at)?;
            moved |= self.records(at, site);
            let flushed = self.flush(at)?;
            if flushed && let Some(peer) = self.peers.get(at) {
                ring(&peer.plain);
            }
            moved |= flushed;
        }
        Ok(moved)
    }

    /// Control from peer `at`: connections opened and closed.
    fn control(&mut self, at: usize) -> Result<bool, &'static str> {
        let Some(peer) = self.peers.get(at) else {
            return Ok(false);
        };
        let mut moved = false;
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
                send(&peer.plain, &answer.control);
            }
        }
        Ok(moved)
    }

    /// Records from peer `at`: plaintext, answered.
    fn records(&mut self, at: usize, site: &Site<'_>) -> bool {
        let Some(peer) = self.peers.get_mut(at) else {
            return false;
        };
        let mut moved = false;
        let date = HttpDate::NO_CLOCK;
        let mut incoming = peer.rings.incoming();
        while let Ok(Some(record)) = peer.rings.reader.receive(&mut incoming, &mut self.buffer) {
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
