use ferrgate_bundle::{Bundle, Source, build};

use super::*;

const INDEX: &str = "<!doctype html><h1>ferrgate</h1>\n";

fn bundle_bytes() -> Vec<u8> {
    let files = [
        ("index.html", "text/html; charset=utf-8", INDEX),
        ("style.css", "text/css; charset=utf-8", "h1{}"),
        (".env", "text/plain", "SECRET=1"),
    ];
    let sources: Vec<Source> = files
        .iter()
        .map(|(path, content_type, contents)| Source {
            path: (*path).into(),
            content_type: (*content_type).into(),
            contents: contents.as_bytes().to_vec(),
        })
        .collect();
    build(&sources).unwrap()
}

fn site(bytes: &[u8], tls: bool) -> Site<'_> {
    // Leaked: a test's bundle lives as long as the test needs its site.
    let bundle: &Bundle<'_> = Box::leak(Box::new(
        Bundle::open(bytes, &ferrix_sha256::digest(bytes)).unwrap(),
    ));
    Site {
        files: bundle,
        tls,
        policy: Policy::DEFAULT,
        hidden: false,
        routes: &[],
        peer: None,
        sni: None,
        redirect: false,
        limiter: None,
        log: None,
        connection: 0,
    }
}

#[test]
fn a_client_past_its_rate_gets_429_and_another_does_not() {
    let bytes = bundle_bytes();
    let rate = ferrgate_pace::Rate {
        per_second: 1_000,
        burst: 2,
    };
    let limiter = Limiter::new(rate, || 5_000);
    let mut site = site(&bytes, true);
    site.limiter = Some(&limiter);
    let mut from = |last: u8, times: usize| {
        let mut address = [0; 16];
        address[..4].copy_from_slice(&[192, 0, 2, last]);
        site.peer = Some(ferrgate_proto::Endpoint {
            address,
            v6: false,
            port: u16::from(last),
        });
        let mut out = Vec::new();
        let data = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(times);
        let date = HttpDate::from_unix(0);
        // Refused for now, not misread: the connection stays.
        assert_eq!(
            Connection::new(Options::default()).receive(&data, &site, &date, &mut out),
            After::Open
        );
        let text = String::from_utf8(out).unwrap();
        let many = |what: &str| text.matches(what).count();
        (
            many("HTTP/1.1 200 "),
            many("HTTP/1.1 429 Too Many Requests\r\n"),
            many("retry-after: 1\r\n"),
        )
    };
    assert_eq!(from(1, 3), (2, 1, 1));
    assert_eq!(from(1, 1), (0, 1, 1));
    assert_eq!(from(2, 1), (1, 0, 0));
    assert_eq!(limiter.refused(), 2);
}

#[test]
fn http1_request_limit_closes_at_the_boundary_even_in_a_pipeline() {
    let bytes = bundle_bytes();
    let site = site(&bytes, true);
    let date = HttpDate::from_unix(0);
    assert_eq!(Connection::new(Options::default()).request_limit, 1000);
    assert_eq!(
        Connection::with_request_limit(Options::default(), u32::MAX).request_limit,
        10_000
    );
    for (limit, expected) in [(0, 1), (2, 2)] {
        let mut c = Connection::with_request_limit(Options::default(), limit);
        let mut out = Vec::new();
        let data = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n".repeat(3);
        assert_eq!(c.receive(&data, &site, &date, &mut out), After::Close);
        assert_eq!(c.answered(), expected);
        assert_eq!(c.receive(&data, &site, &date, &mut out), After::Close);
        assert_eq!(c.answered(), expected);
    }
}

/// What a fresh connection answers `input` with, and whether it stays open.
fn exchange(input: &str, tls: bool) -> (String, After) {
    let bytes = bundle_bytes();
    let site = site(&bytes, tls);
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let after = connection.receive(input.as_bytes(), &site, &HttpDate::from_unix(0), &mut out);
    (String::from_utf8(out).unwrap(), after)
}

#[test]
fn a_file_is_served_with_its_type_etag_and_secure_headers() {
    let (out, after) = exchange("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"), "{out}");
    assert!(out.contains("\r\ncontent-type: text/html; charset=utf-8\r\n"));
    assert!(out.contains("\r\netag: \""));
    assert!(out.contains("\r\nx-content-type-options: nosniff\r\n"));
    assert!(out.contains(&format!("\r\ncontent-length: {}\r\n", INDEX.len())));
    assert!(out.ends_with(&format!("\r\n\r\n{INDEX}")));
    assert!(!out.contains("strict-transport-security"));
    assert_eq!(after, After::Open);
    let (tls, _) = exchange("GET /index.html HTTP/1.1\r\nHost: localhost\r\n\r\n", true);
    for header in [
        "strict-transport-security: max-age=31536000; includeSubDomains",
        "content-security-policy: ",
        "permissions-policy: ",
        "cross-origin-opener-policy: same-origin",
    ] {
        assert!(tls.contains(header), "{header} in {tls}");
    }
    let (css, _) = exchange("GET /style.css HTTP/1.1\r\nHost: localhost\r\n\r\n", true);
    assert!(!css.contains("content-security-policy"));
}

#[test]
fn head_has_the_length_and_no_body() {
    let (out, _) = exchange("HEAD / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(out.contains(&format!("\r\ncontent-length: {}\r\n", INDEX.len())));
    assert!(out.ends_with("\r\n\r\n"));
}

#[test]
fn the_etag_makes_a_304() {
    let (out, _) = exchange("GET / HTTP/1.1\r\nHost: localhost\r\n\r\n", false);
    let etag = out
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap()
        .to_owned();
    let (again, after) = exchange(
        &format!("GET / HTTP/1.1\r\nHost: localhost\r\nIf-None-Match: {etag}\r\n\r\n"),
        false,
    );
    assert!(
        again.starts_with("HTTP/1.1 304 Not Modified\r\n"),
        "{again}"
    );
    assert!(again.ends_with("\r\n\r\n"));
    assert!(!again.contains("content-length"));
    assert_eq!(after, After::Open);
}

#[test]
fn missing_and_hidden_files_are_404() {
    for path in ["/missing", "/.env", "/style.css/x"] {
        let (out, after) = exchange(&format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n"), false);
        assert!(
            out.starts_with("HTTP/1.1 404 Not Found\r\n"),
            "{path}: {out}"
        );
        assert_eq!(after, After::Open);
    }
}

#[test]
fn refusals_are_answered_and_close() {
    for (input, status) in [
        ("GET /a/../index.html HTTP/1.1\r\nHost: a\r\n\r\n", "400"),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n",
            "400",
        ),
        ("GET / HTTP/1.1\nHost: a\r\n\r\n", "400"),
        ("GET / HTTP/2.0\r\nHost: a\r\n\r\n", "505"),
        (
            "GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 4\r\n\r\nbody",
            "413",
        ),
    ] {
        let (out, after) = exchange(input, false);
        assert!(
            out.starts_with(&format!("HTTP/1.1 {status} ")),
            "{input:?}: {out}"
        );
        assert!(out.contains("\r\nconnection: close\r\n"));
        assert_eq!(after, After::Close);
    }
}

#[test]
fn other_methods_are_405_with_allow() {
    let (out, after) = exchange("DELETE / HTTP/1.1\r\nHost: a\r\n\r\n", false);
    assert!(out.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"));
    assert!(out.contains("\r\nallow: GET, HEAD\r\n"));
    assert_eq!(after, After::Open);
}

#[test]
fn pipelined_requests_are_answered_in_order_and_close_stops_reading() {
    let input = "GET /style.css HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\nGET /style.css HTTP/1.1\r\nHost: a\r\n\r\n";
    let (out, after) = exchange(input, false);
    assert_eq!(out.matches("HTTP/1.1 200 OK\r\n").count(), 2);
    let css = out.find("h1{}").unwrap();
    let html = out.find("<h1>ferrgate</h1>").unwrap();
    assert!(css < html);
    assert!(out.contains("\r\nconnection: close\r\n"));
    assert_eq!(after, After::Close);
}

#[test]
fn http10_keeps_alive_only_when_asked() {
    let (out, after) = exchange("GET / HTTP/1.0\r\nHost: a\r\n\r\n", false);
    assert!(out.contains("\r\nconnection: close\r\n"));
    assert_eq!(after, After::Close);
    let (out, after) = exchange(
        "GET / HTTP/1.0\r\nHost: a\r\nConnection: keep-alive\r\n\r\n",
        false,
    );
    assert!(out.contains("\r\nconnection: keep-alive\r\n"));
    assert_eq!(after, After::Open);
}

#[test]
fn a_request_cut_anywhere_is_answered_the_same() {
    let input = b"GET /style.css HTTP/1.1\r\nHost: a\r\n\r\nGET / HTTP/1.1\r\nHost: a\r\n\r\n";
    let bytes = bundle_bytes();
    let site = site(&bytes, false);
    let date = HttpDate::from_unix(0);
    let mut whole = Vec::new();
    let _ = Connection::new(Options::default()).receive(input, &site, &date, &mut whole);
    for cut in 0..=input.len() {
        let mut connection = Connection::new(Options::default());
        let mut out = Vec::new();
        let _ = connection.receive(&input[..cut], &site, &date, &mut out);
        let _ = connection.receive(&input[cut..], &site, &date, &mut out);
        assert_eq!(out, whole, "cut at {cut}");
    }
}

mod pipeline {
    //! fg-net's side, a child with the cleartext stage where fg-tls goes, and
    //! fg-http's endpoint, joined by four fgrings and ferrgate-proto's
    //! messages: the path a request takes between the MVP's processes.

    use ferrgate_proto::{Endpoint as Address, Message};
    use ferrgate_ring::{Bytes, Kind, MOST_PAYLOAD, Reader, Writer};
    use ferrgate_stage::{Child, Cleartext, Rings, Side};

    use super::{INDEX, bundle_bytes, site};
    use crate::endpoint::Endpoint;
    use ferrgate_http1::{HttpDate, Options};

    const CAPACITY: usize = 16_384;
    const SIZE: usize = ferrgate_ring::HEADER + CAPACITY;

    fn address(port: u16) -> Address {
        let mut address = [0; 16];
        address[..4].copy_from_slice(&[192, 0, 2, 7]);
        Address {
            address,
            v6: false,
            port,
        }
    }

    #[test]
    fn a_request_crosses_the_processes_and_its_answer_comes_back() {
        let bytes = bundle_bytes();
        let site = site(&bytes, false);
        let date = HttpDate::from_unix(0);
        // The four rings: net -> child, child -> net, http -> child,
        // child -> http, each made by its reader.
        let mut net_in = vec![0; SIZE];
        let mut net_out = vec![0; SIZE];
        let mut app_in = vec![0; SIZE];
        let mut app_out = vec![0; SIZE];
        let child_reads_net = Reader::create(&mut Bytes(&mut net_in), CAPACITY).unwrap();
        let mut net_reads = Reader::create(&mut Bytes(&mut net_out), CAPACITY).unwrap();
        let child_reads_app = Reader::create(&mut Bytes(&mut app_in), CAPACITY).unwrap();
        let mut http_reads = Reader::create(&mut Bytes(&mut app_out), CAPACITY).unwrap();
        let mut net_writes = Writer::attach(&Bytes(&mut net_in)).unwrap();
        let child_writes_net = Writer::attach(&Bytes(&mut net_out)).unwrap();
        let mut http_writes = Writer::attach(&Bytes(&mut app_in)).unwrap();
        let child_writes_app = Writer::attach(&Bytes(&mut app_out)).unwrap();
        let mut child = Child::new(
            Cleartext,
            Side::new(child_reads_net, child_writes_net),
            Side::new(child_reads_app, child_writes_app),
        );
        assert_eq!(child.started(), Message::Ready);
        let mut http = Endpoint::new(Options::default());

        // fg-net accepts connection 11 and its request arrives.
        let accepted = Message::Accepted {
            connection: 11,
            listener: 0,
            peer: address(40_000),
            local: address(80),
        };
        let out = child.network_control(&accepted);
        for message in &out.control_to_application {
            assert!(http.control(message).control.is_empty());
        }
        assert_eq!(http.open(), 1);
        let request = b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        assert!(
            net_writes
                .send(&mut Bytes(&mut net_in), 11, Kind::Data, request)
                .unwrap()
        );

        let mut buffer = [0_u8; MOST_PAYLOAD];
        let mut answered = Vec::new();
        let mut ended = false;
        let mut closes = Vec::new();
        for _ in 0..16 {
            let mut rings = Rings {
                network_in: Bytes(&mut net_in),
                network_out: Bytes(&mut net_out),
                application_in: Bytes(&mut app_in),
                application_out: Bytes(&mut app_out),
            };
            let _ = child.turn(&mut rings, 64);
            // fg-http reads what the child passed on, and answers.
            while let Some(record) = http_reads
                .receive(&mut Bytes(&mut app_out), &mut buffer)
                .unwrap()
            {
                let answer = http.record(
                    record.connection,
                    record.kind,
                    &buffer[..record.length],
                    &site,
                    &date,
                );
                for (connection, kind, payload) in answer.records {
                    assert!(
                        http_writes
                            .send(&mut Bytes(&mut app_in), connection, kind, &payload)
                            .unwrap()
                    );
                }
                for message in answer.control {
                    closes.extend(child.application_control(&message).control_to_network);
                }
            }
            // fg-net reads what comes back.
            while let Some(record) = net_reads
                .receive(&mut Bytes(&mut net_out), &mut buffer)
                .unwrap()
            {
                assert_eq!(record.connection, 11);
                match record.kind {
                    Kind::Data => answered.extend_from_slice(&buffer[..record.length]),
                    Kind::End => ended = true,
                    Kind::Reset => panic!("reset"),
                    Kind::Datagram => panic!("datagram"),
                }
            }
        }
        let answered = String::from_utf8(answered).unwrap();
        assert!(answered.starts_with("HTTP/1.1 200 OK\r\n"), "{answered}");
        assert!(answered.ends_with(INDEX));
        assert!(ended);
        assert_eq!(
            closes,
            [Message::Close {
                connection: 11,
                graceful: true
            }]
        );
        assert_eq!(http.open(), 0);
    }

    #[test]
    fn a_keep_alive_connection_the_client_ends_is_ended_back() {
        let bytes = bundle_bytes();
        let site = site(&bytes, false);
        let date = HttpDate::from_unix(0);
        let mut http = Endpoint::new(Options::default());
        let opened = Message::Opened {
            connection: 5,
            listener: 0,
            peer: address(40_001),
            tls: true,
            alpn: ferrgate_proto::Alpn::Http11,
            sni: ferrgate_proto::Name::EMPTY,
        };
        assert!(http.control(&opened).control.is_empty());
        // A keep-alive request is answered and the connection stays.
        let answer = http.record(
            5,
            Kind::Data,
            b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
            &site,
            &date,
        );
        assert!(
            answer
                .records
                .iter()
                .all(|(_, kind, _)| *kind == Kind::Data)
        );
        assert_eq!(http.open(), 1);
        // The client finishes: the server ends its side too, so the
        // processes before it close the connection and free its place.
        let answer = http.record(5, Kind::End, &[], &site, &date);
        assert_eq!(answer.records, [(5, Kind::End, Vec::new())]);
        assert!(answer.control.is_empty());
        assert_eq!(http.open(), 0);
        // A reset needs no answer.
        assert!(http.control(&opened).control.is_empty());
        let answer = http.record(5, Kind::Reset, &[], &site, &date);
        assert!(answer.records.is_empty());
        assert_eq!(http.open(), 0);
    }

    #[test]
    fn a_connection_that_settled_h2_is_ended_cleanly_unserved() {
        let bytes = bundle_bytes();
        let site = site(&bytes, true);
        let mut http = Endpoint::new(Options::default());
        let opened = |connection, alpn| Message::Opened {
            connection,
            listener: 1,
            peer: address(40_002),
            tls: true,
            alpn,
            sni: ferrgate_proto::Name::new(b"localhost").unwrap(),
        };
        let answer = http.control(&opened(8, ferrgate_proto::Alpn::H2));
        assert_eq!(answer.records, [(8, Kind::End, Vec::new())]);
        assert_eq!(
            answer.control,
            [Message::Close {
                connection: 8,
                graceful: true
            }]
        );
        assert_eq!(answer.refused, [(8, "h2.not_served")]);
        assert_eq!(http.open(), 0);
        assert_eq!(http.alpn(8), None);
        // Its bytes, should any come, find no connection.
        let answer = http.record(
            8,
            Kind::Data,
            b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
            &site,
            &HttpDate::from_unix(0),
        );
        assert!(answer.records.is_empty());
        // HTTP/1.1, by ALPN or by none, is served and its protocol kept.
        for (connection, alpn) in [
            (9, ferrgate_proto::Alpn::Http11),
            (10, ferrgate_proto::Alpn::None),
        ] {
            let answer = http.control(&opened(connection, alpn));
            assert_eq!(answer, Default::default());
            assert_eq!(http.alpn(connection), Some(alpn));
        }
        assert_eq!(http.open(), 2);
    }

    #[test]
    fn bytes_of_a_connection_never_opened_are_refused() {
        let bytes = bundle_bytes();
        let site = site(&bytes, false);
        let mut http = Endpoint::new(Options::default());
        let answer = http.record(
            3,
            Kind::Data,
            b"GET / HTTP/1.1\r\n\r\n",
            &site,
            &HttpDate::from_unix(0),
        );
        assert!(answer.records.is_empty());
        assert_eq!(
            answer.control,
            [Message::Close {
                connection: 3,
                graceful: false
            }]
        );
    }
}

/// A proxy that keeps what it was sent, for the test to answer later
/// with the path and the body's length.
struct Echo(std::sync::Mutex<Vec<(StreamId, String)>>);

impl Proxy for Echo {
    fn send(
        &self,
        id: StreamId,
        head: &RequestHead,
        body: &[u8],
        _peer: &ferrgate_proto::Endpoint,
        _tls: bool,
        _persist: Persist,
    ) -> bool {
        let path = head
            .path
            .as_ref()
            .map(|path| path.encode())
            .unwrap_or_default();
        self.0
            .lock()
            .unwrap()
            .push((id, format!("up {path} {} bytes", body.len())));
        true
    }
}

/// What the routed site answers `input` with: TLS with `sni`, or a
/// cleartext listener that redirects or not.
fn routed(input: &str, sni: Option<&str>, redirect: bool) -> String {
    let bytes = bundle_bytes();
    let mut here = site(&bytes, sni.is_some());
    let hosts: &'static [String] = Box::leak(Box::new(vec![
        String::from("ferrgate.test"),
        String::from("*.sites.test"),
    ]));
    let app: &'static [String] = Box::leak(Box::new(vec![String::from("app")]));
    let headers: &'static [(String, String)] = Box::leak(Box::new(vec![(
        String::from("x-served-by"),
        String::from("ferrgate-test"),
    )]));
    let echo: &'static Echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let routes: &'static [Route<'static>] = Box::leak(Box::new([
        Route {
            hosts: &hosts[..1],
            prefix: app,
            strip: app,
            headers,
            target: Target::Proxy(echo),
        },
        Route {
            hosts: &hosts[..1],
            prefix: &[],
            strip: &[],
            headers: &[],
            target: Target::Files,
        },
    ]));
    here.routes = routes;
    here.peer = Some(ferrgate_proto::Endpoint {
        address: [10, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        v6: false,
        port: 40_000,
    });
    here.sni = sni.map(|name| ferrgate_proto::Name::new(name.as_bytes()).unwrap());
    here.redirect = redirect;
    here.connection = 5;
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let _ = connection.receive(input.as_bytes(), &here, &HttpDate::NO_CLOCK, &mut out);
    // fg-proxy's answers, as they come back, each letting held bytes on.
    loop {
        let sent: Vec<(StreamId, String)> = echo.0.lock().unwrap().drain(..).collect();
        if sent.is_empty() {
            break;
        }
        for (id, body) in sent {
            assert_eq!(id.connection, 5);
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = connection.proxy_answer(
                id.stream,
                answer.as_bytes(),
                false,
                &here,
                &HttpDate::NO_CLOCK,
                &mut out,
            );
        }
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn a_request_goes_to_its_hosts_router_and_no_other() {
    let page = routed(
        "GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    assert!(
        page.starts_with("HTTP/1.1 200 OK\r\n") && page.ends_with(INDEX),
        "{page}"
    );
    assert!(!page.contains("date:"), "no Date without a clock: {page}");
    let unknown = routed(
        "GET / HTTP/1.1\r\nHost: a.sites.test\r\n\r\n",
        Some("a.sites.test"),
        false,
    );
    assert!(
        unknown.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "{unknown}"
    );
}

#[test]
fn a_host_that_is_not_the_handshakes_name_is_misdirected() {
    let out = routed(
        "GET / HTTP/1.1\r\nHost: a.sites.test\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    assert!(
        out.starts_with("HTTP/1.1 421 Misdirected Request\r\n"),
        "{out}"
    );
    let case = routed(
        "GET / HTTP/1.1\r\nHost: FerrGate.Test\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    assert!(case.starts_with("HTTP/1.1 200 OK\r\n"), "{case}");
}

#[test]
fn a_redirecting_listener_sends_a_routed_host_to_https() {
    let out = routed(
        "GET /a/b?c=1 HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n",
        None,
        true,
    );
    assert!(
        out.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"),
        "{out}"
    );
    assert!(
        out.contains("\r\nlocation: https://ferrgate.test/a/b?c=1\r\n"),
        "{out}"
    );
    let unrouted = routed("GET / HTTP/1.1\r\nHost: evil.example\r\n\r\n", None, true);
    assert!(
        unrouted.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "{unrouted}"
    );
    let plain = routed("GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n", None, false);
    assert!(plain.starts_with("HTTP/1.1 200 OK\r\n"), "{plain}");
}

#[test]
fn a_routers_middlewares_strip_its_prefix_and_set_its_fields() {
    let out = routed(
        "GET /app/hello HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    assert!(
        out.starts_with("HTTP/1.1 200 OK\r\nx-served-by: ferrgate-test\r\n"),
        "{out}"
    );
    assert!(out.ends_with("up /hello 0 bytes"), "{out}");
}

#[test]
fn a_proxied_body_goes_up_whole_and_a_long_one_is_413() {
    let body = "x".repeat(3000);
    let out = routed(
        &format!(
            "POST /app/echo HTTP/1.1\r\nHost: ferrgate.test\r\nContent-Length: 3000\r\n\r\n{body}"
        ),
        Some("ferrgate.test"),
        false,
    );
    assert!(out.ends_with("up /echo 3000 bytes"), "{out}");
    let chunked = routed(
        "POST /app/echo HTTP/1.1\r\nHost: ferrgate.test\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    assert!(chunked.ends_with("up /echo 5 bytes"), "{chunked}");
    let long = routed(
        &format!(
            "POST /app/echo HTTP/1.1\r\nHost: ferrgate.test\r\nContent-Length: {}\r\n\r\n",
            MOST_BODY + 1
        ),
        Some("ferrgate.test"),
        false,
    );
    assert!(long.starts_with("HTTP/1.1 413 "), "{long}");
    let mut stream = String::from(
        "POST /app/echo HTTP/1.1\r\nHost: ferrgate.test\r\nTransfer-Encoding: chunked\r\n\r\n",
    );
    for _ in 0..9 {
        stream.push_str(&format!("1000\r\n{}\r\n", "y".repeat(4096)));
    }
    stream.push_str("0\r\n\r\n");
    let streamed = routed(&stream, Some("ferrgate.test"), false);
    assert!(streamed.starts_with("HTTP/1.1 413 "), "{streamed}");
}

#[test]
fn a_pipelined_request_waits_for_the_proxied_answer_before_it() {
    let out = routed(
        "GET /app/one HTTP/1.1\r\nHost: ferrgate.test\r\n\r\nGET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n",
        Some("ferrgate.test"),
        false,
    );
    let proxied = out.find("up /one 0 bytes").expect(&out);
    let page = out.find("<!doctype html>").expect(&out);
    assert!(
        proxied < page,
        "the answers in their requests' order: {out}"
    );
}

/// A site whose `/app/` router is `echo`'s, on connection 5.
fn proxy_site(bytes: &[u8], echo: &'static Echo) -> Site<'static> {
    let bytes: &'static [u8] = Box::leak(bytes.to_vec().into_boxed_slice());
    let mut here = site(bytes, false);
    let hosts: &'static [String] = Box::leak(Box::new(vec![String::from("ferrgate.test")]));
    let app: &'static [String] = Box::leak(Box::new(vec![String::from("app")]));
    let routes: &'static [Route<'static>] = Box::leak(Box::new([Route {
        hosts,
        prefix: app,
        strip: app,
        headers: &[],
        target: Target::Proxy(echo),
    }]));
    here.routes = routes;
    here.peer = Some(ferrgate_proto::Endpoint {
        address: [10, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        v6: false,
        port: 40_000,
    });
    here.connection = 5;
    here
}

#[test]
fn pipelined_proxied_requests_go_up_under_rising_streams() {
    let echo: &'static Echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let here = proxy_site(&bundle_bytes(), echo);
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let two = "GET /app/a HTTP/1.1\r\nHost: ferrgate.test\r\n\r\nGET /app/b HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n";
    let _ = connection.receive(two.as_bytes(), &here, &HttpDate::NO_CLOCK, &mut out);
    // The second waits, held, until the first's answer is written.
    let first: Vec<_> = echo.0.lock().unwrap().drain(..).collect();
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0].0,
        StreamId {
            connection: 5,
            stream: 1
        }
    );
    let answer = b"HTTP/1.1 204 No Content\r\n\r\n";
    let _ = connection.proxy_answer(1, answer, false, &here, &HttpDate::NO_CLOCK, &mut out);
    let second: Vec<_> = echo.0.lock().unwrap().drain(..).collect();
    assert_eq!(second.len(), 1);
    assert_eq!(
        second[0].0,
        StreamId {
            connection: 5,
            stream: 2
        }
    );
    assert_eq!(second[0].1, "up /b 0 bytes");
}

#[test]
fn an_answer_to_a_request_not_awaited_is_dropped() {
    let echo: &'static Echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let here = proxy_site(&bundle_bytes(), echo);
    let mut connection = Connection::new(Options::default());
    let mut out = Vec::new();
    let one = "GET /app/a HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n";
    let _ = connection.receive(one.as_bytes(), &here, &HttpDate::NO_CLOCK, &mut out);
    assert!(out.is_empty());
    // An answer under another stream (a request gone, a confused fg-proxy)
    // is not this request's: nothing is written and it still waits.
    let stale = b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n";
    let after = connection.proxy_answer(9, stale, false, &here, &HttpDate::NO_CLOCK, &mut out);
    assert_eq!(after, After::Open);
    assert!(out.is_empty());
    let answer = b"HTTP/1.1 204 No Content\r\n\r\n";
    let _ = connection.proxy_answer(1, answer, false, &here, &HttpDate::NO_CLOCK, &mut out);
    assert_eq!(out, answer);
}

mod h2_curl;
mod h2_spec;

mod h2;

#[test]
fn a_request_is_logged_without_its_query_or_its_clients_whole_address() {
    let bytes = bundle_bytes();
    let log = Logbook::new("tcp", Some("figures".into()), || Some(7));
    let mut site = site(&bytes, true);
    site.log = Some(&log);
    let mut address = [0; 16];
    address[..4].copy_from_slice(&[192, 0, 2, 77]);
    site.peer = Some(ferrgate_proto::Endpoint {
        address,
        v6: false,
        port: 1,
    });
    let ask = |site: &Site<'_>, line: &str| {
        let data = format!("{line} HTTP/1.1\r\nHost: localhost\r\n\r\n");
        let date = HttpDate::from_unix(0);
        let mut out = Vec::new();
        Connection::new(Options::default()).receive(data.as_bytes(), site, &date, &mut out);
    };
    ask(&site, "GET /?secret=1");
    ask(&site, "HEAD /a%22b");
    ask(&site, "GET /figures/now");
    let lines = String::from_utf8(log.take().unwrap()).unwrap();
    let start = r#"{"t":7,"from":"192.0.2.0/24","via":"tcp","method":"#;
    let lines: Vec<&str> = lines
        .lines()
        .map(|line| line.strip_prefix(start).unwrap())
        .collect();
    let first = format!(r#""GET","path":"/","status":200,"bytes":{}}}"#, INDEX.len());
    assert_eq!(
        lines,
        [&first, r#""HEAD","path":"/a%22b","status":404,"bytes":0}"#]
    );
    assert_eq!(log.take(), None);
    if let Some(peer) = &mut site.peer {
        peer.v6 = true;
        peer.address[..8].copy_from_slice(&[0x20, 1, 0xd, 0xb8, 0, 5, 9, 9]);
    }
    ask(&site, "GET /");
    let line = String::from_utf8(log.take().unwrap()).unwrap();
    assert!(line.contains(r#""2001:db8:5::/48""#), "{line}");
    ask(&site, "GET /oldest");
    for _ in 0..1_000 {
        ask(&site, "GET /");
    }
    ask(&site, "GET /newest");
    let mut attempted = Vec::new();
    log.flush(|lines| {
        attempted.extend_from_slice(lines);
        false
    });
    let lines = String::from_utf8(log.take().unwrap()).unwrap();
    assert_eq!(lines.as_bytes(), attempted);
    assert!(!lines.contains("/oldest"));
    assert!(lines.contains("/newest"));
    assert_eq!(log.lost() as usize + lines.lines().count(), 1_003);
    assert_eq!(log.take(), None);
    assert!(lines.len() < 33_000);
    assert!(lines.lines().last().unwrap().starts_with(r#"{"lost":"#));
}

#[test]
fn a_malformed_request_is_logged_once_with_the_reason_but_not_what_it_was() {
    let bytes = bundle_bytes();
    let log = Logbook::new("tcp", None, || Some(7));
    let mut site = site(&bytes, true);
    site.log = Some(&log);
    let refused = |sent: &[u8]| {
        let mut out = Vec::new();
        let date = HttpDate::from_unix(0);
        Connection::new(Options::default()).receive(sent, &site, &date, &mut out);
        let line = String::from_utf8(log.take().unwrap_or_default()).unwrap();
        assert_eq!(line.lines().count(), 1, "{line}");
        (String::from_utf8(out).unwrap(), line)
    };
    let (answer, line) =
        refused(b"GET /../../etc/passwd?k=hunter2 HTTP/1.1\r\nHost: localhost\r\n\r\n");
    assert!(answer.starts_with("HTTP/1.1 400 "));
    let start = r#"{"t":7,"from":"","via":"tcp","refused":""#;
    assert!(
        line.starts_with(start) && line.contains(r#"","status":400,"bytes":"#),
        "{line}"
    );
    assert!(!line.contains("passwd") && !line.contains("hunter2"));
    let (_, line) = refused(b"NOT A REQUEST\r\n\r\n");
    assert!(line.contains(r#""status":400"#), "{line}");
    // One too large by its head alone is a refusal of the same kind.
    let (answer, line) =
        refused(b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99999999\r\n\r\n");
    assert!(answer.starts_with("HTTP/1.1 413 "), "{answer}");
    assert!(line.contains(r#""status":413"#), "{line}");
}
