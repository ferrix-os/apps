//! `fg-quic`, the HTTP/3 unit: QUIC and TLS on datagrams that `fg-net` carries
//! over their ring, with the signing key at the key holder. It serves the plan's
//! one static site, from a bundle of its own handed third (after the
//! configuration and the chain) or, without one, from `fg-files`. With a
//! `figures` link the plan's proxied route is `fg-status`'s, asked here
//! directly, since `fg-http` is not on this path; this unit's own facts go the
//! same way.
#![no_std]
#![no_main]
extern crate alloc;
use alloc::{boxed::Box, collections::BTreeMap, string::String, sync::Arc, vec, vec::Vec};
use core::{
    cell::Cell,
    net::{IpAddr, SocketAddr},
};
use ferrgate_bundle::Bundle;
use ferrgate_fgconf::plan::{Certificate, ServiceKind};
use ferrgate_files::{Fetch, Fetched, Files, quoted_etag, wire};
use ferrgate_heap as _;
use ferrgate_http::{Limiter, Logbook, Site};
use ferrgate_http1::{HttpDate, response::Policy};
use ferrgate_keyproto::KeyChannel;
use ferrgate_latest::What;
use ferrgate_pace::Pace;
use ferrgate_proto::{MOST, Message, Name, decode};
use ferrgate_provider_a::PROVIDER;
use ferrgate_quic_unit::{Admission, Connection, Listener};
use ferrgate_ring::{Endpoint, Kind, MOST_PAYLOAD, Memory, Writer, decode_datagram};
use ferrgate_tls_unit::identity::{KernelClock, Keys, RANDOM, chain, parsed};
use ferrgate_unit::{
    ASK_EVERY, ASK_MUTE, Bell, Unit, encode_log, join, newer, now, read, ring, wall_seconds,
};
use ferrix_rt::{
    Kernel,
    native::{
        Signals,
        channel::Channel,
        handle::{Deadline, Object as _},
    },
};
use rustls::pki_types::CertificateDer;
ferrix_rt::entry!(main);

// One outstanding fetch in this small fixture. A late reply cannot be
// confused with the next request, even on a different connection.
struct Remote {
    link: Channel<Kernel>,
    ticket: Cell<u64>,
}
impl Remote {
    fn ask(&self, request: &Fetch<'_>) -> Option<Fetched> {
        let id = self.ticket.get().checked_add(1)?;
        self.ticket.set(id);
        let payload = wire::fetch(
            request.segments,
            request.directory,
            request.hidden,
            request.if_none_match,
            request.accepts,
        )
        .ok()?;
        self.link.write(&wire::tagged(id, &payload).ok()?).ok()?;
        let mut bytes = vec![0; 65536];
        let mut reading: Option<wire::Reading> = None;
        let deadline = now().saturating_add(2_000_000_000);
        while now() < deadline {
            let _ = self.link.wait_one(
                Signals::READABLE | Signals::PEER_CLOSED,
                Deadline::At(deadline),
            );
            let (len, handle) = read(&self.link, &mut bytes).ok()??;
            if handle.is_some() {
                return None;
            }
            let (ticket, part) = wire::split(bytes.get(..len)?).ok()?;
            if ticket != id {
                continue;
            }
            if let Some(value) = reading.as_mut() {
                value.chunk(part).ok()?
            } else {
                reading = Some(wire::Reading::head(part).ok()?);
            }
            if reading.as_ref()?.whole() {
                return Some(reading?.done());
            }
        }
        None
    }
}

/// Where the site's files are.
enum Pages<'a> {
    Own(Bundle<'a>),
    Remote(&'a Remote),
}

/// The site, and the figures beside it.
struct Source<'a> {
    pages: Pages<'a>,
    /// The proxied route's first segment, and `fg-status`.
    figures: Option<&'a (String, Channel<Kernel>)>,
    asked: &'a Cell<u64>,
}

impl Files for Source<'_> {
    fn fetch(&self, request: &Fetch<'_>) -> Fetched {
        if let Some((prefix, link)) = self.figures
            && let [first, name] = request.segments
            && first == prefix
        {
            return self.figures(link, name).unwrap_or(Fetched::Unavailable);
        }
        match &self.pages {
            Pages::Own(bundle) => bundle.fetch(request),
            Pages::Remote(files) => files.ask(request).unwrap_or(Fetched::Unavailable),
        }
    }
}

impl Source<'_> {
    /// `fg-status`'s answer for `name`, awaited briefly: every connection
    /// waits with this one.
    fn figures(&self, link: &Channel<Kernel>, name: &str) -> Option<Fetched> {
        let mut answer = vec![0; 65536];
        // An answer that came too late for its asker is not this one's.
        while read(link, &mut answer).ok()?.is_some() {}
        let id = self.asked.get().wrapping_add(1);
        self.asked.set(id);
        let mut question = vec![b'?'];
        question.extend_from_slice(&id.to_le_bytes());
        question.extend_from_slice(name.as_bytes());
        link.write(&question).ok()?;
        let deadline = now().saturating_add(500_000_000);
        while now() < deadline {
            let _ = link.wait_one(
                Signals::READABLE | Signals::PEER_CLOSED,
                Deadline::At(deadline),
            );
            let Some((length, _)) = read(link, &mut answer).ok()? else {
                continue;
            };
            let (of, json) = answer.get(..length)?.split_first_chunk::<8>()?;
            if u64::from_le_bytes(*of) != id {
                continue;
            }
            if json.is_empty() {
                return Some(Fetched::NotFound);
            }
            let mut etag = [0; 16];
            etag.split_at_mut(8).0.copy_from_slice(&id.to_le_bytes());
            etag.split_at_mut(8).1.copy_from_slice(&now().to_le_bytes());
            return Some(Fetched::Found {
                encoding: ferrgate_files::Encoding::Plain,
                content_type: "application/json".into(),
                etag: quoted_etag(&etag),
                contents: json.to_vec(),
            });
        }
        None
    }
}

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    if let Err(why) = run(bootstrap) {
        ferrix_rt::notice!("fg-quic: {why}");
    }
    1
}

fn run(bootstrap: ferrix_rt::Bootstrap) -> Result<(), &'static str> {
    let mut unit = Unit::start(bootstrap)?;
    let link = unit.end("quic").ok_or("no quic link")?;
    let keys = ["keys", "keys-quic"]
        .into_iter()
        .find_map(|name| unit.end(name))
        .ok_or("no keys link")?;
    // Without a bundle of its own this is the service test, on its wire.
    let plan = if unit.handed.len() > 2 {
        ferrgate_unit::plan(&unit, "fg-quic")
    } else {
        ferrgate_unit::quic_test_plan(&unit, "fg-quic")
    }
    .ok_or("no plan")?;
    // fg-net names each datagram's listener by its place in the plan.
    let mut listeners = (0_u32..)
        .zip(&plan.listeners)
        .filter(|(_, listener)| listener.udp());
    let (Some((place, udp)), None) = (listeners.next(), listeners.next()) else {
        return Err("one h3 listener required");
    };
    let (digest, hidden) = ferrgate_unit::config::static_files(&plan).ok_or("no site")?;
    let mut sites = plan.routers.iter().filter(|router| {
        plan.services
            .get(router.service)
            .is_some_and(|service| matches!(service.kind, ServiceKind::Static { .. }))
    });
    let (Some(route), None) = (sites.next(), sites.next()) else {
        return Err("one static route required");
    };
    let [name] = route.rule.hosts.as_slice() else {
        return Err("one host required");
    };
    if !route.rule.path_prefix.is_empty() || !route.rule.methods.is_empty() {
        return Err("only a whole host is supported");
    }
    let sni = Name::new(name.as_bytes()).ok_or("bad site name")?;
    let remote = unit.end("files").map(|link| Remote {
        link,
        ticket: Cell::new(0),
    });
    let handed = match &remote {
        Some(_) => &[],
        None => ferrgate_unit::handed_bundle(&unit, 2, "fg-quic").ok_or("no bundle")?,
    };
    let figures = ferrgate_unit::config::proxied_prefix(&plan)
        .map(String::from)
        .zip(unit.end("figures"));
    let asked = Cell::new(0);
    let cert = plan.certificates.first().ok_or("no certificate")?;
    let keys = Arc::new(Keys(keys));
    let mut listener = listen(cert, chain(&unit).ok_or("no chain")?, &keys)?;
    let limiter = plan
        .limits
        .requests
        .map(|rate| Limiter::new(rate, || now() / 1_000_000));
    let log = plan.access_log.then(|| {
        let figures = figures.as_ref().map(|(prefix, _)| prefix.clone());
        Logbook::new("h3", figures, wall_seconds)
    });
    let mut log_at = 0_u64;
    let mut rings = join(&link, 65536)?;
    let mut bell = Bell::new(1)?;
    let mut msg = [0; MOST];
    let mut buffer: Box<[u8; MOST_PAYLOAD]> = vec![0; MOST_PAYLOAD]
        .into_boxed_slice()
        .try_into()
        .map_err(|_| "record buffer")?;
    let mut peers = Peers {
        map: BTreeMap::new(),
        most: usize::try_from(udp.max_connections).unwrap_or(usize::MAX),
        most_per_address: usize::try_from(udp.max_connections_per_ip).unwrap_or(usize::MAX),
        pace: plan.limits.handshakes.map(|rate| Pace::new(rate, PACED)),
        counts: [0; 9],
    };
    let mut facts = unit.facts();
    ferrix_rt::notice!("fg-quic start {}: HTTP/3 on UDP 443", unit.generation);
    let mut watch = Watch {
        keys: &keys,
        certificate: cert,
        own_site: remote.is_none(),
        chained: 0,
        sited: 0,
        ask_at: 0,
    };
    let mut fresh: Option<Vec<u8>> = None;
    'site: loop {
        let held = fresh.take();
        let pages = match (&remote, &held) {
            (Some(remote), _) => Pages::Remote(remote),
            (None, Some(held)) => Pages::Own(
                Bundle::open(held, &ferrix_sha256::digest(held))
                    .map_err(|_| "the site is no bundle")?,
            ),
            (None, None) => Pages::Own(
                Bundle::open(handed, &digest).map_err(|_| "the bundle is not the plan's")?,
            ),
        };
        let source = Source {
            pages,
            figures: figures.as_ref(),
            asked: &asked,
        };
        let site = Site {
            files: &source,
            tls: true,
            policy: Policy::DEFAULT,
            hidden,
            routes: &[],
            peer: None,
            sni: Some(sni),
            redirect: false,
            limiter: limiter.as_ref(),
            log: log.as_ref(),
            connection: 1,
        };
        loop {
            if watch.due() {
                if let Some(renewed) = watch.chain() {
                    listener = renewed;
                }
                fresh = watch.site();
                if fresh.is_some() {
                    continue 'site;
                }
            }
            let at = now() / 1_000_000;
            while let Some((n, handle)) = read(&link, &mut msg)? {
                if handle.is_some()
                    || !matches!(decode(msg.get(..n).unwrap_or(&[])), Ok(Message::Wake))
                {
                    return Err("bad control");
                }
            }
            let mut incoming = rings.incoming();
            let mut outgoing = rings.outgoing();
            let mut moved = false;
            let mut send = |peer: &SocketAddr, frames| {
                send(&mut rings.writer, &mut outgoing, place, peer, frames)
            };
            for (peer, frames) in peers.tick(at) {
                moved = true;
                send(&peer, frames)?;
            }
            for _ in 0..32 {
                let Some(record) = rings
                    .reader
                    .receive(&mut incoming, &mut buffer)
                    .map_err(|_| "ring read")?
                else {
                    break;
                };
                moved = true;
                if record.kind != Kind::Datagram || record.connection != place {
                    continue;
                }
                let (endpoint, body) =
                    decode_datagram(buffer.get(..record.length).ok_or("oversize")?)
                        .map_err(|_| "bad datagram")?;
                let peer: SocketAddr = match endpoint {
                    Endpoint::V4 { address, port } => (address, port).into(),
                    Endpoint::V6 { address, port } => (address, port).into(),
                };
                let frames = peers.handle(&listener, &site, peer, now() / 1_000_000, body);
                send(&peer, frames)?;
            }
            if let Some((_, figures)) = source.figures
                && let Some(message) = facts.message(&peers.facts(
                    limiter.as_ref().map_or(0, Limiter::refused),
                    log.as_ref().map_or(0, Logbook::lost),
                ))
            {
                let _ = figures.write(&message);
            }
            if let (Some(log), Some((_, figures))) = (&log, source.figures)
                && now() >= log_at
            {
                log_at = now().saturating_add(1_000_000_000);
                log.flush(|lines| figures.write(&encode_log(lines)).is_ok());
            }
            if moved {
                ring(&link);
            } else {
                let until = peers
                    .due()
                    .map_or(u64::MAX, |due| due.saturating_mul(1_000_000))
                    .max(now().saturating_add(1_000_000));
                bell.wait(&[&link], until.min(now().saturating_add(1_000_000_000)));
            }
        }
    }
}

/// Send `frames` to `peer` from the listener at `place`.
fn send<M: Memory>(
    writer: &mut Writer,
    outgoing: &mut M,
    place: u32,
    peer: &SocketAddr,
    frames: Vec<Vec<u8>>,
) -> Result<(), &'static str> {
    let port = peer.port();
    let endpoint = match peer.ip() {
        IpAddr::V4(address) => Endpoint::V4 {
            address: address.octets(),
            port,
        },
        IpAddr::V6(address) => Endpoint::V6 {
            address: address.octets(),
            port,
        },
    };
    for frame in frames {
        // A full ring drops the datagram, as a wire does; what it held goes
        // again.
        let sent = writer
            .send_datagram(outgoing, place, &endpoint, &frame)
            .map_err(|_| "ring write")?;
        if !sent {
            break;
        }
    }
    Ok(())
}

/// A newer chain or site than the image's, asked for now and then.
struct Watch<'a> {
    keys: &'a Arc<Keys>,
    certificate: &'a Certificate,
    /// The site is a bundle of this unit's own.
    own_site: bool,
    /// The versions in use: 0 is the image's.
    chained: u64,
    sited: u64,
    ask_at: u64,
}

impl Watch<'_> {
    /// Whether it is time to ask, once each time.
    fn due(&mut self) -> bool {
        let due = now() >= self.ask_at;
        if due {
            self.ask_at = now().saturating_add(ASK_EVERY);
        }
        due
    }

    /// Ask; a holder that knows nothing of it is left alone for long.
    fn ask(&mut self, what: What, have: u64) -> Option<(u64, Vec<u8>)> {
        let asked = newer(&self.keys.0, what, have);
        if asked.is_err() {
            self.ask_at = now().saturating_add(ASK_MUTE);
        }
        asked.ok()?
    }

    /// A listener with a newer chain, if there is one and it is good.
    fn chain(&mut self) -> Option<Listener> {
        let (version, text) = self.ask(What::Chain, self.chained)?;
        self.chained = version;
        let renewed = parsed(&text)
            .ok_or("no certificate in it")
            .and_then(|chain| listen(self.certificate, chain, self.keys));
        match &renewed {
            Ok(_) => ferrix_rt::notice!("fg-quic: serves the chain of {version}"),
            Err(why) => ferrix_rt::notice!("fg-quic: the chain of {version} refused: {why}"),
        }
        renewed.ok()
    }

    /// A newer site's bundle, if there is one and it is one.
    fn site(&mut self) -> Option<Vec<u8>> {
        // Mute a moment ago for the chain: not asked for the site either.
        if !self.own_site || self.ask_at > now().saturating_add(ASK_EVERY) {
            return None;
        }
        let (version, bytes) = self.ask(What::Site, self.sited)?;
        self.sited = version;
        if Bundle::open(&bytes, &ferrix_sha256::digest(&bytes)).is_err() {
            ferrix_rt::notice!("fg-quic: the site of {version} is no bundle");
            return None;
        }
        ferrix_rt::notice!("fg-quic: serves the site of {version}");
        Some(bytes)
    }
}

/// QUIC's listener with `chain`.
fn listen(
    certificate: &Certificate,
    chain: Vec<Vec<u8>>,
    keys: &Arc<Keys>,
) -> Result<Listener, &'static str> {
    let identity = ferrgate_tls::Site {
        names: certificate.hosts.clone(),
        chain: chain.into_iter().map(CertificateDer::from).collect(),
        key: 1,
        versions: ferrgate_tls::Versions::HTTP1,
    };
    let provider = ferrgate_tlsglue::provider(&PROVIDER, &RANDOM);
    let keys: Arc<dyn KeyChannel> = Arc::<Keys>::clone(keys);
    let mut tls = ferrgate_tls::server_config(provider, Arc::new(KernelClock), &identity, keys)
        .map_err(|_| "TLS setup")?;
    Arc::get_mut(&mut tls)
        .ok_or("shared config")?
        .alpn_protocols = vec![b"h3".to_vec()];
    Listener::new(tls, &RANDOM, &PROVIDER).map_err(|_| "QUIC setup")
}

/// How long a connection may be silent, as its transport parameters say,
/// milliseconds.
const IDLE: u64 = 30_000;
/// The most addresses whose connections are paced apart.
const PACED: usize = 4_096;

/// `peer` as the other protocols name a client.
fn endpoint(peer: SocketAddr) -> ferrgate_proto::Endpoint {
    let address = match peer.ip() {
        IpAddr::V4(address) => {
            let mut whole = [0; 16];
            whole
                .iter_mut()
                .zip(address.octets())
                .for_each(|(to, from)| *to = from);
            whole
        }
        IpAddr::V6(address) => address.octets(),
    };
    ferrgate_proto::Endpoint {
        address,
        v6: peer.is_ipv6(),
        port: peer.port(),
    }
}

/// Whether two peers count as one client: an IPv6 client is its /64, since the
/// rest of its address is its own to choose.
fn one_client(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V6(a), IpAddr::V6(b)) => a.to_bits() >> 64 == b.to_bits() >> 64,
        _ => a == b,
    }
}

struct Peers {
    map: BTreeMap<SocketAddr, (u64, Box<Connection>)>,
    most: usize,
    most_per_address: usize,
    /// Datagrams in and out, connections made, replies below 400 and from it,
    /// packets sent again, connections that ended in an error, and new ones
    /// that found no place or came too often.
    counts: [u64; 9],
    /// How often each address may begin a connection, if limited.
    pace: Option<Pace>,
}

impl Peers {
    fn count(&mut self, which: usize, more: u64) {
        if let Some(count) = self.counts.get_mut(which) {
            *count = count.saturating_add(more);
        }
    }

    /// `requests` is how many the limiter refused.
    fn facts(&self, requests: u64, lost: u64) -> Vec<u64> {
        let mut facts = vec![u64::try_from(self.map.len()).unwrap_or(0)];
        facts.extend_from_slice(&self.counts);
        facts.push(requests);
        facts.push(lost);
        facts
    }

    /// When a connection next has something to do.
    fn due(&self) -> Option<u64> {
        self.map
            .values()
            .map(|(expiry, conn)| conn.due().map_or(*expiry, |due| due.min(*expiry)))
            .min()
    }

    /// The datagrams to send at `at`; the silent and the gone let go.
    fn tick(&mut self, at: u64) -> Vec<(SocketAddr, Vec<Vec<u8>>)> {
        let mut again = Vec::new();
        let (mut lost, mut repeated) = (0, 0);
        self.map.retain(|peer, (expiry, conn)| {
            if *expiry <= at {
                return false;
            }
            if conn.due().is_none_or(|due| due > at) {
                return true;
            }
            let before = conn.repeated();
            match conn.tick(at) {
                Ok(frames) => {
                    repeated += conn.repeated().saturating_sub(before);
                    again.push((*peer, frames));
                    true
                }
                Err(_) => {
                    lost += 1;
                    false
                }
            }
        });
        self.count(5, repeated);
        self.count(6, lost);
        for (_, frames) in &again {
            self.count(1, u64::try_from(frames.len()).unwrap_or(0));
        }
        again
    }

    fn handle(
        &mut self,
        listener: &Listener,
        site: &Site<'_>,
        peer: SocketAddr,
        at: u64,
        body: &[u8],
    ) -> Vec<Vec<u8>> {
        self.count(0, 1);
        let (expiry, mut conn) = if let Some(current) = self.map.remove(&peer) {
            current
        } else {
            let from = self
                .map
                .keys()
                .filter(|other| one_client(other.ip(), peer.ip()));
            if self.map.len() >= self.most || from.count() >= self.most_per_address {
                self.count(7, 1);
                return Vec::new();
            }
            match listener.accept(peer, at, body) {
                Ok(Admission::Retry(packet)) => {
                    self.count(1, 1);
                    return vec![packet];
                }
                Ok(Admission::Accepted(conn)) => {
                    // Its address is proven by now, and nothing was signed.
                    let from = endpoint(peer);
                    if let Some(pace) = &mut self.pace
                        && !pace.allows(from.address, from.v6, at)
                    {
                        self.count(8, 1);
                        return Vec::new();
                    }
                    self.count(2, 1);
                    (at.saturating_add(IDLE), conn)
                }
                _ => return Vec::new(),
            }
        };
        let site = &Site {
            peer: Some(endpoint(peer)),
            ..*site
        };
        let date = wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix);
        let (replies, failed) = (conn.replies(), conn.failed_replies());
        let repeated = conn.repeated();
        let result = conn.receive(peer, &|| now() / 1_000_000, body, site, date);
        self.count(5, conn.repeated().saturating_sub(repeated));
        let bad = conn.failed_replies().saturating_sub(failed);
        let all = u64::try_from(conn.replies().saturating_sub(replies)).unwrap_or(0);
        self.count(3, all.saturating_sub(bad));
        self.count(4, bad);
        match result {
            Ok(frames) => {
                self.count(1, u64::try_from(frames.len()).unwrap_or(0));
                // Only a packet that said something new keeps it.
                let expiry = if frames.is_empty() {
                    expiry
                } else {
                    at.saturating_add(IDLE)
                };
                self.map.insert(peer, (expiry, conn));
                frames
            }
            Err(ferrgate_quic_unit::Error::Closed) => Vec::new(),
            Err(error) => {
                let farewell: Vec<Vec<u8>> = conn.farewell().into_iter().collect();
                self.count(6, 1);
                if self
                    .counts
                    .get(6)
                    .is_some_and(|count| count.is_power_of_two())
                {
                    ferrix_rt::notice!("fg-quic: connection ended {error:?}");
                }
                farewell
            }
        }
    }
}
