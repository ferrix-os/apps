//! Native HTTP/3 endpoint for the private h3 service test. UDP belongs to
//! fg-net, the signing key to fg-keys and the sealed bundle to fg-files.
#![no_std]
#![no_main]
extern crate alloc;
use alloc::{boxed::Box, collections::BTreeMap, sync::Arc, vec, vec::Vec};
use core::{cell::Cell, net::SocketAddrV4};
use ferrgate_files::{Fetch, Fetched, Files, wire};
use ferrgate_heap as _;
use ferrgate_http::Site;
use ferrgate_http1::{HttpDate, response::Policy};
use ferrgate_proto::{MOST, Message, Name, decode};
use ferrgate_provider_a::PROVIDER;
use ferrgate_quic_unit::{Admission, Connection, Listener};
use ferrgate_ring::{Endpoint, Kind, MOST_PAYLOAD, decode_datagram};
use ferrgate_tls_unit::identity::{KernelClock, Keys, RANDOM, chain};
use ferrgate_unit::{Bell, Unit, join, now, read, ring, wall_seconds};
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
impl Files for Remote {
    fn fetch(&self, request: &Fetch<'_>) -> Fetched {
        self.ask(request).unwrap_or(Fetched::Unavailable)
    }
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

fn main(bootstrap: ferrix_rt::Bootstrap) -> i32 {
    if let Err(why) = run(bootstrap) {
        ferrix_rt::notice!("fg-quic: {why}");
    }
    1
}
fn run(bootstrap: ferrix_rt::Bootstrap) -> Result<(), &'static str> {
    let mut unit = Unit::start(bootstrap)?;
    let link = unit.end("quic").ok_or("no quic link")?;
    let keys = unit.end("keys").ok_or("no keys link")?;
    let files = Remote {
        link: unit.end("files").ok_or("no files link")?,
        ticket: Cell::new(0),
    };
    let plan = ferrgate_unit::quic_test_plan(&unit, "fg-quic").ok_or("no plan")?;
    let [udp] = plan.listeners.as_slice() else {
        return Err("one listener required");
    };
    let [route] = plan.routers.as_slice() else {
        return Err("one route required");
    };
    let [name] = route.rule.hosts.as_slice() else {
        return Err("one host required");
    };
    if udp.max_connections != 8
        || udp.max_connections_per_ip != 4
        || !udp.udp()
        || !route.rule.path_prefix.is_empty()
        || !route.rule.methods.is_empty()
        || !route.middlewares.is_empty()
        || plan.services.len() != 1
    {
        return Err("only a direct host is supported");
    }
    let (_, hidden) = ferrgate_unit::config::static_files(&plan).ok_or("no site")?;
    let sni = Name::new(name.as_bytes()).ok_or("bad site name")?;
    let cert = plan.certificates.first().ok_or("no certificate")?;
    let identity = ferrgate_tls::Site {
        names: cert.hosts.clone(),
        chain: chain(&unit)
            .ok_or("no chain")?
            .into_iter()
            .map(CertificateDer::from)
            .collect(),
        key: 1,
        versions: ferrgate_tls::Versions::HTTP1,
    };
    let provider = ferrgate_tlsglue::provider(&PROVIDER, &RANDOM);
    let mut tls = ferrgate_tls::server_config(
        provider,
        Arc::new(KernelClock),
        &identity,
        Arc::new(Keys(keys)),
    )
    .map_err(|_| "TLS setup")?;
    Arc::get_mut(&mut tls)
        .ok_or("shared config")?
        .alpn_protocols = vec![b"h3".to_vec()];
    let listener = Listener::new(tls, &RANDOM, &PROVIDER).map_err(|_| "QUIC setup")?;
    let site = Site {
        files: &files,
        tls: true,
        policy: Policy::DEFAULT,
        hidden,
        routes: &[],
        peer: None,
        sni: Some(sni),
        redirect: false,
        connection: 1,
    };
    let mut rings = join(&link, 65536)?;
    let mut bell = Bell::new(1)?;
    let mut msg = [0; MOST];
    let mut buffer: Box<[u8; MOST_PAYLOAD]> = vec![0; MOST_PAYLOAD]
        .into_boxed_slice()
        .try_into()
        .map_err(|_| "record buffer")?;
    let mut peers = Peers::default();
    ferrix_rt::notice!("fg-quic: test wire ready on UDP 443");
    loop {
        let at = now() / 1_000_000;
        peers.map.retain(|_, (expiry, _)| *expiry > at);
        while let Some((n, handle)) = read(&link, &mut msg)? {
            if handle.is_some() || !matches!(decode(msg.get(..n).unwrap_or(&[])), Ok(Message::Wake))
            {
                return Err("bad control");
            }
        }
        let mut incoming = rings.incoming();
        let mut outgoing = rings.outgoing();
        let mut moved = false;
        for _ in 0..32 {
            let Some(record) = rings
                .reader
                .receive(&mut incoming, &mut buffer)
                .map_err(|_| "ring read")?
            else {
                break;
            };
            moved = true;
            if record.kind != Kind::Datagram || record.connection != 0 {
                continue;
            }
            let (endpoint, body) = decode_datagram(buffer.get(..record.length).ok_or("oversize")?)
                .map_err(|_| "bad datagram")?;
            let Endpoint::V4 { address, port } = endpoint else {
                continue;
            };
            let peer = SocketAddrV4::new(address.into(), port);
            let frames = peers.handle(&listener, &site, peer, at, body);
            for frame in frames {
                if !rings
                    .writer
                    .send_datagram(&mut outgoing, 0, &endpoint, &frame)
                    .map_err(|_| "ring write")?
                {
                    break;
                }
            }
        }
        if moved {
            ring(&link)
        } else {
            bell.wait(&[&link], now().saturating_add(100_000_000))
        }
    }
}

#[derive(Default)]
struct Peers {
    map: BTreeMap<SocketAddrV4, (u64, Box<Connection>)>,
}
impl Peers {
    fn handle(
        &mut self,
        listener: &Listener,
        site: &Site<'_>,
        peer: SocketAddrV4,
        at: u64,
        body: &[u8],
    ) -> Vec<Vec<u8>> {
        let (expiry, mut conn) = if let Some(current) = self.map.remove(&peer) {
            current
        } else {
            if self.map.len() >= 8
                || self
                    .map
                    .keys()
                    .filter(|other| other.ip() == peer.ip())
                    .count()
                    >= 4
            {
                return Vec::new();
            }
            match listener.accept(peer, at, body) {
                Ok(Admission::Retry(packet)) => return vec![packet],
                Ok(Admission::Accepted(conn)) => (at.saturating_add(10000), conn),
                _ => return Vec::new(),
            }
        };
        let date = wall_seconds().map_or(HttpDate::NO_CLOCK, HttpDate::from_unix);
        match conn.receive(peer, body, site, date) {
            Ok(frames) => {
                self.map.insert(peer, (expiry, conn));
                frames
            }
            Err(error) => {
                ferrix_rt::notice!("fg-quic: connection ended {error:?}");
                Vec::new()
            }
        }
    }
}
