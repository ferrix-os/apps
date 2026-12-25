//! Offline capacity test. Both TCP endpoints are Ferrix values on a simulated
//! wire. No host sockets, timer sleeps, production keys or public targets.
use super::*;
use ferrgate_files::{Fetch, Fetched, Files, quoted_etag};
use std::io::{Read as _, Write as _};
use std::sync::Arc;
use std::time::Instant;

#[path = "../../../tls/tests/common/mod.rs"]
mod common;
#[path = "../../../../deploy/bios/src/counters.rs"]
mod counters;

struct Wire {
    net: Net,
    peer: Stack,
    nic: u32,
    socket: SocketId,
    id: u32,
    now: u64,
    frames: u64,
}
impl Wire {
    fn connect() -> Self {
        let mut p = plan();
        p.listeners = vec![listener(443)];
        let mut net = Net::new(p, &[11; 32]).unwrap();
        net.lease(lease());
        let (mut peer, nic) = client();
        let socket = peer.open_tcp(Family::V4);
        peer.connect(
            socket,
            Endpoint::new(IpAddress::V4(Ipv4::new(SERVER)), 443),
            1,
        )
        .unwrap();
        let mut w = Self {
            net,
            peer,
            nic,
            socket,
            id: 0,
            now: 1,
            frames: 0,
        };
        w.exchange();
        w.id = w.net.accept().unwrap().connection;
        w
    }
    fn exchange(&mut self) {
        for _ in 0..64 {
            let mut moved = false;
            while let Some(p) = self.peer.poll_transmit(self.now) {
                self.net.frame_in(&p.frame, self.now);
                self.frames += 1;
                moved = true;
            }
            while let Some(p) = self.net.frame_out(self.now) {
                self.peer.receive(self.nic, &p, self.now);
                self.frames += 1;
                moved = true;
            }
            if !moved {
                return;
            }
        }
        panic!("virtual wire stalled")
    }
    fn pass(&mut self, bytes: &[u8], to_server: bool) -> Vec<u8> {
        if bytes.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut sent = 0;
        let mut buf = [0; 16384];
        for _ in 0..128 {
            if sent < bytes.len() {
                let part = &bytes[sent..];
                sent += if to_server {
                    self.peer.send(self.socket, part, None, self.now).unwrap()
                } else {
                    self.net.write(self.id, part, self.now).unwrap()
                };
            }
            self.exchange();
            let n = if to_server {
                match self.net.read(self.id, &mut buf) {
                    Read::Bytes(n) => n,
                    Read::Empty => 0,
                    _ => panic!("server closed"),
                }
            } else {
                match self.peer.recv(self.socket, &mut buf, false) {
                    Ok(r) => r.bytes,
                    Err(Error::WouldBlock) => 0,
                    _ => panic!("peer closed"),
                }
            };
            out.extend_from_slice(&buf[..n]);
            if out.len() == bytes.len() {
                assert_eq!(out, bytes);
                return out;
            }
            self.now += 10;
            self.net.on_timer(self.now);
            self.peer.on_timer(self.now);
        }
        panic!("incomplete record")
    }
}
struct Session {
    client: rustls::ClientConnection,
    tls: ferrgate_tls::conn::TlsConnection,
    wire: Wire,
    http: Connection,
}
impl Session {
    fn start(client: Arc<rustls::ClientConfig>, server: Arc<rustls::ServerConfig>) -> Self {
        let mut s = Self {
            client: rustls::ClientConnection::new(client, "ferrgate.test".try_into().unwrap())
                .unwrap(),
            tls: ferrgate_tls::conn::TlsConnection::new(server).unwrap(),
            wire: Wire::connect(),
            http: Connection::new(Options::default()),
        };
        for _ in 0..16 {
            s.upload();
            s.download();
            if !s.client.is_handshaking()
                && !s.client.wants_write()
                && s.tls.phase() == &ferrgate_tls::conn::Phase::Open
            {
                assert_eq!(s.client.alpn_protocol(), Some(&b"http/1.1"[..]));
                assert_eq!(
                    s.client.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3)
                );
                assert_eq!(
                    s.client.negotiated_key_exchange_group().unwrap().name(),
                    rustls::NamedGroup::X25519MLKEM768
                );
                return s;
            }
        }
        panic!("handshake failed")
    }
    fn upload(&mut self) {
        let mut encrypted = Vec::new();
        while self.client.wants_write() {
            self.client.write_tls(&mut encrypted).unwrap();
        }
        if !encrypted.is_empty() {
            self.tls.receive(&self.wire.pass(&encrypted, true));
        }
    }
    fn download(&mut self) {
        let encrypted = self.tls.take_outgoing();
        let bytes = self.wire.pass(&encrypted, false);
        let mut rest = bytes.as_slice();
        while !rest.is_empty() {
            assert!(self.client.read_tls(&mut rest).unwrap() > 0);
            self.client.process_new_packets().unwrap();
        }
    }
    fn request(
        &mut self,
        request: &[u8],
        expected: Option<&[u8]>,
        replies: usize,
        site: &Site<'_>,
        date: &HttpDate,
    ) -> After {
        self.client.writer().write_all(request).unwrap();
        self.upload();
        let plain = self.tls.take_plaintext();
        assert_eq!(request, plain);
        let mut response = Vec::new();
        let after = self.http.receive(&plain, site, date, &mut response);
        let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        response.splice(
            end..end,
            b"\r\nalt-svc: h3=\":443\"; ma=300".iter().copied(),
        );
        assert_eq!(self.http.take_results(), [1, 0]);
        self.tls.send(&response).unwrap();
        if after == After::Close {
            self.tls.close();
        }
        self.download();
        let mut decoded = vec![0; response.len()];
        self.client.reader().read_exact(&mut decoded).unwrap();
        assert_eq!(decoded, response);
        assert!(decoded.starts_with(b"HTTP/1.1 200 OK\r\n"));
        let body = decoded
            .split_at(decoded.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4)
            .1;
        if let Some(expected) = expected {
            assert_eq!(body, expected);
        } else {
            assert!(body.starts_with(b"{\"uptime\"") && body.ends_with(b"}}"));
            let json = std::str::from_utf8(body).unwrap();
            assert!(json.starts_with(r#"{"uptime":16,"#));
            assert!(json.contains(&format!(r#""replies":{replies},"#)));
        }
        after
    }
}
struct Dashboard<'a> {
    bundle: Bundle<'a>,
    counters: counters::Counters,
}
impl Files for Dashboard<'_> {
    fn fetch(&self, f: &Fetch<'_>) -> Fetched {
        if f.segments.len() != 1 || f.segments[0] != "metrics.json" {
            return self.bundle.fetch(f);
        }
        let contents = self.counters.render(16500).unwrap().into_bytes();
        let hash = ferrix_sha256::digest(&contents);
        Fetched::Found {
            encoding: ferrgate_files::Encoding::Plain,
            contents,
            content_type: "application/json".into(),
            etag: quoted_etag(hash[..16].try_into().unwrap()),
        }
    }
}
const PATHS: [&str; 7] = [
    "/",
    "/style.css",
    "/status.css",
    "/status.js",
    "/assets/logo-mark.svg",
    "/assets/favicon.svg",
    "/metrics.json",
];
const PER_CONNECTION: usize = ferrgate_http::KEEPALIVE_REQUESTS as usize;
fn worker(start: Instant, connections: usize) -> (usize, u64, Vec<usize>) {
    let pages = std::path::PathBuf::from(std::env::var_os("FERRIX_TEST_PAGES").unwrap());
    let mut sources: Vec<_> = PATHS[..6]
        .iter()
        .zip([
            "text/html; charset=utf-8",
            "text/css",
            "text/css",
            "text/javascript",
            "image/svg+xml",
            "image/svg+xml",
        ])
        .map(|(path, ty)| {
            let file = if *path == "/" {
                "status.html"
            } else {
                &path[1..]
            };
            Source {
                path: if *path == "/" { "index.html" } else { file }.into(),
                content_type: ty.into(),
                contents: std::fs::read(pages.join(file)).unwrap(),
            }
        })
        .collect();
    let fixed = std::env::var_os("BENCH_1K").is_some();
    if fixed {
        sources[0].contents = sources[1].contents[..1024].to_vec();
    }
    let bundle = build(&sources).unwrap();
    let requests = PATHS.map(|path| {
        format!("GET {path} HTTP/1.1\r\nHost: ferrgate.test\r\nAccept: */*\r\n\r\n").into_bytes()
    });
    let mut files = Dashboard {
        bundle: Bundle::open(&bundle, &ferrix_sha256::digest(&bundle)).unwrap(),
        counters: Default::default(),
    };
    let values: [u64; 27] = [
        128220, 127000, 9530, 16500, 92240, 1220, 1, 1, 0, 0, 0, 2, 14501, 8342152921, 194, 194, 0,
        14502, 2311098431, 614, 614, 0, 14503, 71235618, 153, 153, 0,
    ];
    for (v, b) in values
        .iter()
        .zip(files.counters.sample.as_chunks_mut::<8>().0)
    {
        b.copy_from_slice(&v.to_le_bytes());
    }
    let cfg = common::server(common::LEAF, common::LEAF_KEY).0.unwrap();
    let client = Arc::new(common::client_config(common::provider()));
    let date = HttpDate::from_unix(1797117000);
    let mut frames = 0;
    let mut count = 0;
    let mut seconds = Vec::new();
    for _ in 0..connections {
        let mut s = Session::start(client.clone(), cfg.clone());
        for ordinal in 1..=PER_CONNECTION {
            let i = if fixed { 0 } else { count % PATHS.len() };
            files.counters.replies = count as u64;
            let site = Site {
                files: &files,
                tls: true,
                policy: Policy {
                    hsts: None,
                    ..Policy::DEFAULT
                },
                hidden: false,
                routes: &[],
                peer: None,
                sni: None,
                redirect: false,
                limiter: None,
                log: None,
                connection: 1,
            };
            let after = s.request(
                &requests[i],
                sources.get(i).map(|s| s.contents.as_slice()),
                count,
                &site,
                &date,
            );
            count += 1;
            assert_eq!(
                after,
                if ordinal == PER_CONNECTION {
                    After::Close
                } else {
                    After::Open
                }
            );
            let second = start.elapsed().as_secs() as usize;
            seconds.resize(second + 1, 0);
            seconds[second] += 1;
        }
        s.wire.net.close(s.wire.id);
        s.wire.peer.close(s.wire.socket);
        s.wire.exchange();
        frames += s.wire.frames;
    }
    (count, frames, seconds)
}

#[test]
#[ignore = "offline CPU scaling benchmark, requires a staged dashboard"]
fn dashboard_scale() {
    let jobs: usize = std::env::var("BENCH_WORKERS")
        .unwrap_or("1".into())
        .parse()
        .unwrap();
    let rounds: usize = std::env::var("BENCH_ROUNDS")
        .unwrap_or("2".into())
        .parse()
        .unwrap();
    assert!((1..=24).contains(&jobs) && (1..=700).contains(&rounds));
    let start = Instant::now();
    let handles: Vec<_> = (0..jobs)
        .map(|_| std::thread::spawn(move || worker(start, rounds)))
        .collect();
    let mut seconds = Vec::new();
    let mut total = 0;
    let mut frames = 0;
    for h in handles {
        let (n, f, bins) = h.join().unwrap();
        seconds.resize(seconds.len().max(bins.len()), 0usize);
        for (sum, n) in seconds.iter_mut().zip(bins) {
            *sum += n;
        }
        total += n;
        frames += f;
    }
    let elapsed = start.elapsed().as_secs_f64();
    assert_eq!(total, jobs * rounds * PER_CONNECTION);
    assert_eq!(total, seconds.iter().sum::<usize>());
    seconds.resize(elapsed as usize + 1, 0);
    let partial = seconds.pop().unwrap();
    let workload = if std::env::var_os("BENCH_1K").is_some() {
        "static1024"
    } else {
        "dashboard"
    };
    println!(
        "SIM workload={workload} connections={} requests_per_connection={PER_CONNECTION}",
        jobs * rounds
    );
    println!("SIM full_seconds={seconds:?} partial={partial}");
    println!(
        "SIM workers={jobs} verified={total} frames={frames} elapsed={elapsed:.6} rate={:.1}",
        total as f64 / elapsed
    );
}
