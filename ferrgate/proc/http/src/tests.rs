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
        proxy: None,
        peer: None,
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
