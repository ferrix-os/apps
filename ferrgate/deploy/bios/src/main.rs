//! A small, read-only Ferrgate site on a dedicated Ferrix Ethernet channel.
#![no_std]
#![no_main]
#![forbid(unsafe_code)]
extern crate alloc;
mod clock;
mod counters;
mod h3;
mod logging;
mod metrics;
mod uplink;
mod wire;
use alloc::{collections::BTreeMap, format, vec, vec::Vec};
use ferrgate_bundle::Bundle;
use ferrgate_heap as _;
use ferrgate_http::{After, Connection, Site};
use ferrgate_http1::{HttpDate, Options, response::Policy};
use ferrgate_net::{Lease, Listener, Net, Plan, Read};
use ferrix_native_abi::{handle::Handle, signals::Signals};
use ferrix_rt::native::{
    channel::{Channel, ReadError},
    error::Error,
    handle::{Deadline, Object, OwnedHandle},
    lift_calls,
};
use ferrix_rt::{Bootstrap, Kernel};

ferrix_rt::entry!(main);

type Wire = Channel<Kernel>;
use alloc::{string::String, sync::Arc};
use ferrgate_crypto::Random as _;
use ferrgate_keyproto::KeyChannel;
use ferrgate_tls::conn::TlsConnection;
use ferrgate_tls_unit::identity::{KernelClock, Keys, RANDOM};
fn configure(keys: Arc<dyn KeyChannel>) -> Result<Arc<rustls::ServerConfig>, i32> {
    let pem = include_str!(concat!(env!("OUT_DIR"), "/chain.pem"));
    let site = ferrgate_tls::Site {
        names: vec!["live.ferrix-os.org".into()],
        chain: ferrgate_tls_unit::certificates(pem)
            .into_iter()
            .map(rustls::pki_types::CertificateDer::from)
            .collect(),
        key: 1,
        versions: ferrgate_tls::Versions {
            http1: true,
            h2: true,
        },
    };
    let provider = ferrgate_tlsglue::provider(&ferrgate_provider_a::PROVIDER, &RANDOM);
    ferrgate_tls::server_config(provider, Arc::new(KernelClock), &site, keys).map_err(|_| 28)
}
fn hex(bytes: &[u8]) -> String {
    use core::fmt::Write;
    let mut text = String::new();
    for b in bytes {
        let _ = write!(text, "{b:02x}");
    }
    text
}

static CLOCK: clock::Clock = clock::Clock::new();
fn now() -> u64 {
    CLOCK.now()
}
fn idle(link: &Wire, ns: u64) {
    let _ = link.wait_one(Signals::READABLE, Deadline::At(now().saturating_add(ns)));
}

fn main(boot: Bootstrap) -> i32 {
    match boot.and_then(|link| run(link).err()) {
        Some(error) => error,
        None => 1,
    }
}

fn run(link: Wire) -> Result<(), i32> {
    let mut secret = [0; 8];
    let mut handles = [Handle::INVALID];
    let msg = link.read(&mut secret, &mut handles).map_err(|_| 11)?;
    if msg.handles != 1 || msg.bytes != 8 {
        return Err(12);
    }
    let report = Wire::from_owned(OwnedHandle::from_raw(Kernel, handles[0]));
    report.write(b"Ferrgate starting").map_err(|_| 13)?;
    let mut tag = [0; 8];
    let m = link.read(&mut tag, &mut handles).map_err(|_| 23)?;
    if m.handles != 1 || m.bytes != 8 || tag != *b"FX-KEYS1" {
        return Err(24);
    }
    let keys: Arc<dyn KeyChannel> = Arc::new(Keys(Wire::from_owned(OwnedHandle::from_raw(
        Kernel, handles[0],
    ))));
    let mut log = logging::Log::new();
    let mut live = uplink::Pump::default();
    ferrgate_provider_a::self_test(&ferrgate_provider_a::PROVIDER).map_err(|_| 25)?;
    let raw = keys.call(&[0]).map_err(|_| 26)?;
    let active = raw.as_slice() == [1];
    if !active && raw.len() != 32 {
        return Err(27);
    }
    let fingerprint = hex(&ferrix_sha256::digest(&raw)[..16]);
    let activation = metrics::Activation {
        keys,
        ready: core::cell::Cell::new(active),
        public: hex(&raw),
    };
    let mut config = None;
    let mut quic: Option<h3::H3> = None;
    idle(&link, 5_000_000_000);
    let mut wire = wire::Link::new(link);
    let mut mac = [0; 6];
    if wire.channel.read(&mut mac, &mut []).map_err(|_| 14)?.bytes != 6 {
        return Err(15);
    }
    let plan = Plan {
        mac,
        mtu: 1500,
        steered: vec![80, 443],
        steered_udp: vec![443],
        listeners: vec![
            Listener {
                port: 80,
                udp: false,
                max_connections: 16,
                max_per_address: 6,
                backlog: 16,
                idle: 10_000,
            },
            Listener {
                port: 443,
                udp: false,
                max_connections: 16,
                max_per_address: 8,
                backlog: 12,
                idle: 10_000,
            },
            Listener {
                port: 443,
                udp: true,
                max_connections: 8,
                max_per_address: 4,
                backlog: 8,
                idle: 30000,
            },
        ],
        upstreams: uplink::DEST.into_iter().collect(),
        outbound: None,
    };
    // The eight bytes of the start are too few for a key: more, from the same
    // kernel, for what a stranger must not foretell.
    let mut network = [0; 32];
    RANDOM.fill(&mut network).map_err(|_| 16)?;
    let mut net = Net::new(plan, &network).map_err(|_| 16)?;
    let lease = include!(concat!(env!("OUT_DIR"), "/address.rs"));
    net.lease(lease);
    let files = Bundle::open(
        include_bytes!(concat!(env!("OUT_DIR"), "/site.fgb")),
        include_bytes!(concat!(env!("OUT_DIR"), "/site.sha")),
    )
    .map_err(|_| 17)?;
    let mut public = metrics::Public {
        bundle: files,
        counters: Default::default(),
        challenge: Default::default(),
        activation,
        samples: Default::default(),
    };
    if active {
        config = Some(configure(Arc::clone(&public.activation.keys))?);
        quic = Some(h3::H3::new(configure(Arc::clone(
            &public.activation.keys,
        ))?)?);
        let _ = report.write(b"TLS-RESUMED live.ferrix-os.org:443");
    }
    let [a, b, c, d] = lease.address;
    let banner = format!("FERRGATE-READY http://{a}.{b}.{c}.{d}/");
    report.write(banner.as_bytes()).map_err(|_| 18)?;
    let waiting = format!("TLS key fingerprint {fingerprint}");
    if !active {
        report.write(waiting.as_bytes()).map_err(|_| 29)?;
    }
    let mut next = now() / 1_000_000 + 8_000;
    let mut clients = BTreeMap::new();
    let mut packets = ferrix_netring::batch::Batch::default();
    let mut served = 0u64;
    let mut failed = 0u64;
    let mut detail = [0u64; 4];
    let mut sweep = 0;
    use ferrgate_http::{Route, Target};
    let domain = [String::from("live.ferrix-os.org")];
    let direct = [format!("{a}.{b}.{c}.{d}")];
    let files = Route {
        hosts: &domain,
        prefix: &[],
        strip: &[],
        headers: &[],
        target: Target::Files,
    };
    let allowed = [
        [".well-known".into()],
        ["acme-ticket".into()],
        ["health.txt".into()],
    ];
    let routes = [
        Route {
            prefix: &allowed[0],
            ..files
        },
        Route {
            prefix: &allowed[1],
            ..files
        },
        Route {
            prefix: &allowed[2],
            ..files
        },
        Route {
            target: Target::Redirect {
                to: "https://live.ferrix-os.org",
                permanent: false,
            },
            ..files
        },
        Route {
            hosts: &direct,
            ..files
        },
    ];
    // One outstanding one-shot registration per channel. If the port
    // cannot be created or armed, preserve the bounded link-only wait.
    let mut events = ferrix_rt::native::port::create(Kernel).ok();
    let mut report_armed = false;
    let mut report_retry = 0;
    let mut sample_check = 0;
    let mut date = HttpDate::from_unix(0);
    let mut date_until = 0;
    loop {
        let t = now() / 1_000_000;
        let mut received = 0;
        // While the registration stands, the port has not said that anything came.
        while received < 32 && !wire.quiet() {
            match wire.receive(&mut packets)? {
                wire::Received::Dropped(drops) => {
                    public.counters.driver_drops = drops;
                    received += 1;
                }
                wire::Received::Frames => {
                    let count = packets.count();
                    received += count;
                    while let Some(frame) = packets.take_frame() {
                        public.counters.rx += frame.len() as u64;
                        public.counters.rx_frames += 1;
                        net.frame_in(frame, t);
                    }
                    // One frame was most likely all: where there was more, the
                    // port says so at once when it is armed again.
                    if count == 1 && events.is_some() {
                        break;
                    }
                }
                wire::Received::Nothing => break,
            }
        }
        if net.poll_at().is_some_and(|deadline| deadline <= t) {
            net.on_timer(t);
        }
        let mut accepts = 0;
        for _ in 0..24 {
            let Some(client) = net.accept() else { break };
            accepts += 1;
            let tls = if client.listener == 1 {
                let Some(tls) = config
                    .as_ref()
                    .and_then(|cfg| TlsConnection::new(Arc::clone(cfg)).ok())
                else {
                    net.close(client.connection);
                    continue;
                };
                Some(tls)
            } else {
                None
            };
            clients.insert(client.connection, Client::new(t, tls));
        }
        for id in net.reclaimed() {
            clients.remove(&id);
        }
        live.step(&mut net, t);
        if sweep <= t {
            for id in net.idle_except(t, 15_000, live.id()) {
                clients.remove(&id);
            }
            sweep = t + 1000;
        }
        if t >= date_until && (!clients.is_empty() || quic.is_some()) {
            date = HttpDate::from_unix(lift_calls::clock_read(Kernel, 1).map_err(|_| 21)?);
            date_until = t.saturating_add(500);
        }
        // An event sets sample_check to zero. A one-second deadline
        // also recovers a delayed report or failed handle transfer.
        if t >= sample_check {
            sample_check = t.saturating_add(if events.is_some() { 1000 } else { 50 });
            for _ in 0..8 {
                let mut sample = [0; 34 * 8];
                let mut slot = [Handle::INVALID];
                match report.read(&mut sample, &mut slot) {
                    Ok(m) if m.handles == 1 => {
                        let owned = OwnedHandle::from_raw(Kernel, slot[0]);
                        if m.bytes == 8 && &sample[..8] == b"FX-LODE1" {
                            live.detach(&mut net);
                            log.attach(Wire::from_owned(owned));
                        } else if m.bytes == 8 && &sample[..8] == b"FX-LIVE1" {
                            live.attach(&mut net, Wire::from_owned(owned));
                        }
                    }
                    Ok(m) if m.bytes == 8 => {
                        if let Ok(bytes) = sample[..8].try_into()
                            && let Some(word) = ferrix_rt::interest::decode(bytes)
                            && ferrix_rt::interest::active(word, now()) == Some(4)
                        {
                            ferrix_rt::log::set_interest(word);
                        }
                    }
                    Ok(m) if m.bytes == sample.len() => public.counters.sample = sample,
                    Err(ReadError::Failed(Error::ShouldWait)) => break,
                    // A failed handle delivery can leave the message queued.
                    // Retry at most once per second while HTTP keeps running.
                    _ => {
                        sample_check = t.saturating_add(1000);
                        report_retry = sample_check;
                        break;
                    }
                }
            }
        }
        public.counters.open = net.open();
        public.counters.refused = net.refused();
        public.counters.replies = served;
        public.counters.failed = failed;
        public.counters.detail = detail;
        public.counters.reasons = net.unmatched_reasons();
        public.counters.drops = net.packet_drops();
        if let Some(q) = &quic {
            public.counters.quic = [q.received, q.sent, q.replies];
            public.counters.replies += q.replies;
            public.counters.failed += q.failed;
            for (sum, n) in public.counters.detail.iter_mut().zip(q.detail) {
                *sum = sum.saturating_add(n);
            }
        }
        log.tick(t, &public.counters);
        public.counters.log_lost = log.lost;
        let site = Site {
            files: &public,
            tls: false,
            policy: Policy::DEFAULT,
            hidden: false,
            routes: if config.is_some() { &routes } else { &[] },
            peer: None,
            sni: None,
            redirect: false,
            limiter: None,
            log: None,
            connection: 0,
        };
        let mut more = received >= 32 || accepts == 24;
        if let Some(h3) = quic.as_mut() {
            more |= h3.step(&mut net, t, &site, date, &report, &mut log)?;
        }
        clients.retain(|&id, c| {
            c.http.access.enable();
            let tls_failed = |c: &Client| {
                c.tls
                    .as_ref()
                    .is_some_and(|tls| matches!(tls.phase(), ferrgate_tls::conn::Phase::Failed(_)))
            };
            let before = tls_failed(c);
            let keep = c.step(&mut net, id, &site, t, &date);
            more |= keep && c.progress;
            if !before && tls_failed(c) {
                log.event(3, 1, 1);
            }
            let ([good, bad], detail_delta) = if let Some(h2) = c.h2.as_mut() {
                log.drain(5, &mut h2.access);
                h2.take_counts()
            } else {
                log.drain(1, &mut c.http.access);
                (c.http.take_results(), c.http.take_detail())
            };
            for (sum, n) in detail.iter_mut().zip(detail_delta) {
                *sum = sum.saturating_add(n);
            }
            served = served.saturating_add(good).saturating_add(bad);
            failed = failed.saturating_add(bad);
            if keep {
                true
            } else {
                net.close(id);
                false
            }
        });
        let mut retry_tx = u64::MAX;
        for turn in 0..2 {
            packets.clear();
            let mut size = 0;
            while !packets.full() {
                let n = net.frame_into(t, |len| packets.reserve(len)).ok_or(20)?;
                if n == 0 {
                    break;
                }
                size += n as u64;
            }
            if packets.count() == 0 {
                break;
            }
            let count = packets.count() as u64;
            match wire.send(&packets) {
                Ok(()) => {
                    public.counters.tx += size;
                    public.counters.tx_frames += count;
                }
                Err(Error::ShouldWait) => {
                    public.counters.tx_drops += count;
                    // WRITABLE cannot be watched. A later batch may still
                    // be queued after the refused one was accounted for.
                    retry_tx = t.saturating_add(5);
                    break;
                }
                Err(_) => return Err(20),
            }
            if !packets.full() {
                break;
            }
            // Two full messages: there may be a third.
            more |= turn == 1;
        }
        if public.activation.ready.get() && config.is_none() {
            match configure(Arc::clone(&public.activation.keys)) {
                Ok(cfg) => {
                    quic = Some(h3::H3::new(configure(Arc::clone(
                        &public.activation.keys,
                    ))?)?);
                    config = Some(cfg);
                    let _ = report.write(b"TLS-READY live.ferrix-os.org:443");
                }
                Err(_) => {
                    let _ = report.write(b"TLS setup failed");
                    return Err(28);
                }
            }
        }
        if t >= next {
            if config.is_none() {
                next = t + 8000;
                let _ = report.write(waiting.as_bytes());
            } else {
                next = t + 30_000;
                let _ = report.write(
                    format!("TLS-READY live.ferrix-os.org:443   replies {served}").as_bytes(),
                );
            }
        }
        if more {
            continue;
        }
        let deadline = net
            .poll_at()
            .unwrap_or(u64::MAX)
            .min(sample_check)
            .min(retry_tx)
            .min(log.deadline())
            .min(live.deadline())
            .min(sweep)
            .min(next)
            .min(quic.as_ref().and_then(h3::H3::deadline).unwrap_or(u64::MAX))
            .min(
                clients
                    .values()
                    .map(|c| c.deadline)
                    .min()
                    .unwrap_or(u64::MAX),
            );
        let at = deadline.saturating_mul(1_000_000);
        if at <= now() {
            continue;
        }
        if let Some(port) = events.as_ref() {
            let signals = Signals::READABLE | Signals::PEER_CLOSED;
            let packet_armed = wire.arm(port);
            if !report_armed && t >= report_retry {
                report_armed = report.wait_async(port, signals, 2).is_ok();
            }
            if packet_armed && (report_armed || t < report_retry) {
                match port.wait(Deadline::At(at)) {
                    Ok(p) if p.key == wire::KEY => {
                        wire.woken();
                        continue;
                    }
                    Ok(p) if p.key == 2 => {
                        report_armed = false;
                        sample_check = report_retry;
                        continue;
                    }
                    Err(Error::TimedOut) => continue,
                    _ => {}
                }
            }
            events = None;
            wire.woken();
        }
        // Under allocation pressure HTTP continues without port delivery.
        idle(
            &wire.channel,
            at.saturating_sub(now()).min(if clients.is_empty() {
                50_000_000
            } else {
                5_000_000
            }),
        );
    }
}

struct Client {
    tls: Option<TlsConnection>,
    http: Connection,
    h2: Option<alloc::boxed::Box<ferrgate_http::H2>>,
    deadline: u64,
    progress: bool,
    pending: Vec<u8>,
    offset: usize,
    end: bool,
}
impl Client {
    fn new(t: u64, tls: Option<TlsConnection>) -> Self {
        Self {
            h2: None,
            http: if cfg!(feature = "extended-http1") && tls.is_some() {
                Connection::with_request_limit(Options::default(), 10_000)
            } else {
                Connection::new(Options::default())
            },
            tls,
            deadline: t + 15_000,
            progress: false,
            pending: Vec::new(),
            offset: 0,
            end: false,
        }
    }
    fn step(&mut self, net: &mut Net, id: u32, site: &Site<'_>, t: u64, date: &HttpDate) -> bool {
        self.progress = false;
        if t >= self.deadline {
            return false;
        }
        if self.pending.is_empty() {
            let mut input = [0; 2048];
            let n = match net.read(id, &mut input) {
                Read::Bytes(n) => n,
                Read::Empty if self.h2.is_some() => 0,
                Read::Empty => return true,
                _ => return false,
            };
            self.progress = n != 0;
            if let Some(tls) = self.tls.as_mut() {
                if n != 0 {
                    tls.receive(&input[..n]);
                }
                let plain = tls.take_plaintext();
                let mut answer = Vec::new();
                // Send SETTINGS as soon as ALPN settles, even if the peer waits
                // for our settings before sending its connection preface.
                if self.h2.is_none()
                    && tls.alpn() == Some(ferrgate_tls::ALPN_H2)
                    && matches!(tls.phase(), ferrgate_tls::conn::Phase::Open)
                {
                    let Some(mut h2) = ferrgate_http::H2::appliance(t, &mut answer) else {
                        return false;
                    };
                    h2.access.enable();
                    self.h2 = Some(alloc::boxed::Box::new(h2));
                }
                if let Some(h2) = self.h2.as_mut() {
                    self.end = h2.tick(t, &mut answer) == After::Close;
                }
                if !plain.is_empty() && !self.end {
                    let secure = Site {
                        tls: true,
                        routes: &[],
                        sni: ferrgate_proto::Name::new(b"live.ferrix-os.org"),
                        policy: Policy {
                            hsts: None,
                            ..Policy::DEFAULT
                        },
                        ..*site
                    };
                    if let Some(h2) = self.h2.as_mut() {
                        self.end =
                            h2.receive(&plain, &secure, date, t, &mut answer) == After::Close;
                    } else {
                        if tls.alpn() == Some(ferrgate_tls::ALPN_H2) {
                            return false;
                        }
                        self.end =
                            self.http.receive(&plain, &secure, date, &mut answer) == After::Close;
                        if let Some(pos) = answer.windows(4).position(|w| w == b"\r\n\r\n") {
                            answer.splice(
                                pos..pos,
                                b"\r\nalt-svc: h3=\":443\"; ma=300".iter().copied(),
                            );
                        }
                    }
                }
                // A multiplexed reply can exceed the TLS plaintext queue.
                for chunk in answer.chunks(ferrgate_tls::conn::MAX_SEND_QUEUE) {
                    if tls.send(chunk).is_err() {
                        return false;
                    }
                }
                if self.end {
                    tls.close();
                }
                self.end |= tls.is_over();
                self.pending = tls.take_outgoing();
            } else {
                self.end = self
                    .http
                    .receive(&input[..n], site, date, &mut self.pending)
                    == After::Close;
            }
            if self.pending.is_empty() {
                return !self.end;
            }
        }
        let Some(n) = net.write(id, &self.pending[self.offset..], t) else {
            return false;
        };
        self.progress |= n != 0;
        self.offset += n;
        if self.offset == self.pending.len() {
            self.pending.clear();
            self.offset = 0;
            self.deadline = t + 15_000;
            return !self.end;
        }
        true
    }
}
