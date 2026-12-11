//! `fg-http` (`docs/PROCESSES.md` §4.1): a unit of the service. Plaintext
//! comes from `fg-net` (a cleartext listener) or `fg-tls` on the rings of
//! its `plain` link, each connection announced by an `Opened`; its requests
//! are read strictly and answered, a static route's files fetched from
//! `fg-files` on the `files` link, a proxied route's answers from `fg-proxy`
//! on the `proxy` link; the answers go back on the rings. It holds no key,
//! no file and no socket.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use ferrgate_files::{Fetch, Fetched, Files, wire};
use ferrgate_heap as _;
use ferrgate_http::endpoint::Endpoint;
use ferrgate_http::{Proxy, Route, Site};
use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{HttpDate, Options, RequestHead};
use ferrgate_proto::{MOST, Message, decode, encode};
use ferrgate_ring::{Kind, MOST_PAYLOAD};
use ferrgate_unit::{Joined, Unit, join, now, read};
use ferrix_rt::Kernel;
use ferrix_rt::native::Signals;
use ferrix_rt::native::channel::Channel;
use ferrix_rt::native::handle::{Deadline, Object as _};

ferrix_rt::entry!(main);

/// The rings' capacity.
const RING: usize = 65_536;
/// How long fg-http waits on its link when nothing moved: rings carry no
/// doorbell yet, so this is their latency at worst.
const IDLE: u64 = 10_000_000;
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
        peer: &ferrgate_proto::Endpoint,
        tls: bool,
        persist: Persist,
    ) -> Option<(Vec<u8>, bool)> {
        let request = ferrgate_proxy_unit::request(head, peer, tls, persist).ok()?;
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
    let (Some(plain), Some(files)) = (unit.end("plain"), unit.end("files")) else {
        ferrix_rt::notice!("fg-http: no `plain` or `files` link");
        return 2;
    };
    let rings = match join(&plain, RING) {
        Ok(rings) => rings,
        Err(why) => {
            ferrix_rt::notice!("fg-http: rings: {why}");
            return 3;
        }
    };
    let remote = Remote { link: files };
    let hidden = ferrgate_unit::config::static_files(&config).is_some_and(|(_, hidden)| hidden);
    // The proxied route, when the plan has one: fg-proxy on its link.
    let prefix = ferrgate_unit::config::proxied_prefix(&config);
    let proxy = match (prefix, unit.end("proxy")) {
        (Some(_), Some(link)) => Some(RemoteProxy { link }),
        (Some(_), None) => {
            ferrix_rt::notice!("fg-http: the plan has a proxied route, and no `proxy` link");
            return 2;
        }
        (None, _) => None,
    };
    let site = Site {
        files: &remote,
        tls: false,
        policy: Policy::DEFAULT,
        hidden,
        proxy: prefix.zip(proxy.as_ref()).map(|(prefix, proxy)| Route {
            prefix,
            proxy: proxy as &dyn Proxy,
        }),
        peer: None,
    };
    ferrix_rt::notice!(
        "fg-http start {}: rings joined{}",
        unit.generation,
        if proxy.is_some() {
            "; the plan's proxied route goes to fg-proxy"
        } else {
            ""
        }
    );
    let Ok(buffer): Result<Box<[u8; MOST_PAYLOAD]>, _> =
        vec![0_u8; MOST_PAYLOAD].into_boxed_slice().try_into()
    else {
        return 6;
    };
    let mut state = State {
        endpoint: Endpoint::new(Options::default()),
        rings,
        plain,
        waiting: VecDeque::new(),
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
            let _ = state
                .plain
                .wait_one(Signals::READABLE, Deadline::At(now().saturating_add(IDLE)));
        }
    }
}

/// What fg-http holds while it runs.
struct State {
    endpoint: Endpoint,
    rings: Joined,
    plain: Channel<Kernel>,
    /// Answers waiting for room in fg-net's ring.
    waiting: VecDeque<(u32, Kind, Vec<u8>)>,
    buffer: Box<[u8; MOST_PAYLOAD]>,
}

impl State {
    /// One turn: answers whether anything moved.
    fn turn(&mut self, site: &Site<'_>) -> Result<bool, &'static str> {
        let mut moved = self.control()?;
        moved |= self.records(site);
        moved |= self.flush()?;
        Ok(moved)
    }

    /// Control from fg-net: connections opened and closed.
    fn control(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut message = [0_u8; MOST];
        while let Some((length, _)) = read(&self.plain, &mut message)? {
            moved = true;
            if let Ok(control) = decode(message.get(..length).unwrap_or(&[])) {
                let answer = self.endpoint.control(&control);
                send(&self.plain, &answer.control);
            }
        }
        Ok(moved)
    }

    /// Records from fg-net: plaintext, answered.
    fn records(&mut self, site: &Site<'_>) -> bool {
        let mut moved = false;
        let date = HttpDate::NO_CLOCK;
        let mut incoming = self.rings.incoming();
        while let Ok(Some(record)) = self.rings.reader.receive(&mut incoming, &mut self.buffer) {
            moved = true;
            let payload = self.buffer.get(..record.length).unwrap_or(&[]);
            let answer = self
                .endpoint
                .record(record.connection, record.kind, payload, site, &date);
            self.waiting.extend(answer.records);
            send(&self.plain, &answer.control);
        }
        moved
    }

    /// Answers into fg-net's ring, as it has room.
    fn flush(&mut self) -> Result<bool, &'static str> {
        let mut moved = false;
        let mut outgoing = self.rings.outgoing();
        while let Some((connection, kind, payload)) = self.waiting.front() {
            if !self
                .rings
                .writer
                .send(&mut outgoing, *connection, *kind, payload)
                .map_err(|_| "fg-net's ring is corrupt")?
            {
                break;
            }
            moved = true;
            self.waiting.pop_front();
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
