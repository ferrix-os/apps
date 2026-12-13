//! An independent HTTP/2 peer at fg-http's post-TLS boundary. Run with
//! `cargo test -p ferrgate-http --lib h2_curl -- --ignored` on a host
//! with curl supporting HTTP/2 and the :scheme pseudo-header override.
//! No TLS handshake, certificate, listener configuration or external host.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use ferrgate_http1::{HttpDate, Options};
use ferrgate_proto::{Alpn, Endpoint as Address, Message, Name};
use ferrgate_ring::{Kind, MOST_PAYLOAD};

use super::{INDEX, bundle_bytes, site};
use crate::endpoint::{Answer, Endpoint};

const CONNECTION: u32 = 1;

#[test]
#[ignore = "requires HTTP/2 curl with :scheme override and IPv4 loopback"]
fn curl_get_and_head_share_one_h2_connection() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    // curl's plaintext prior knowledge bypasses ALPN. Ask curl itself
    // to produce the https scheme fg-tls would carry. Pass every frame
    // unchanged, including HPACK references on the second stream.
    let transfer = [
        "--noproxy",
        "*",
        "--silent",
        "--show-error",
        "--max-time",
        "5",
        "--http2-prior-knowledge",
        "--header",
        ":scheme: https",
        "--write-out",
        "\n@curl %{http_version} %{response_code} %{num_connects} %{size_download}\n",
        &url,
    ];
    let server = thread::spawn(move || serve(listener));
    let output = Command::new("curl")
        .args(["--disable", "--include"])
        .args(transfer)
        .args(["--next", "--head"])
        .args(transfer)
        .output()
        .unwrap();
    server.join().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).unwrap();
    let get = format!("\n@curl 2 200 1 {}\n", INDEX.len());
    let (first, rest) = stdout.split_once(&get).expect(&stdout);
    // num_connects == 0 on the HEAD proves reuse, and size_download
    // must be zero even though content-length describes the GET.
    let second = rest.strip_suffix("\n@curl 2 200 0 0\n").expect(&stdout);
    check(first, INDEX);
    check(second, "");
}

fn check(response: &str, body: &str) {
    let (head, received) = response.split_once("\r\n\r\n").unwrap();
    assert_eq!(received, body);
    let mut lines = head.lines();
    assert_eq!(lines.next().unwrap().trim_end(), "HTTP/2 200");
    let length = format!("content-length: {}", INDEX.len());
    for header in [
        &length[..],
        "date: Thu, 01 Jan 1970 00:00:00 GMT",
        "strict-transport-security: max-age=31536000; includeSubDomains",
        "x-content-type-options: nosniff",
        "cross-origin-opener-policy: same-origin",
    ] {
        assert!(
            lines.clone().any(|line| line == header),
            "{header} in {head}"
        );
    }
    assert_eq!(lines.filter(|line| line.starts_with("date:")).count(), 1);
}

fn serve(listener: TcpListener) {
    // Accept exactly one connection. Bound the wait even if curl lacks
    // HTTP/2 and exits before opening a socket.
    listener.set_nonblocking(true).unwrap();
    let start = Instant::now();
    let (mut socket, peer) = loop {
        match listener.accept() {
            Ok(pair) => break pair,
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "curl did not connect"
                );
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("accept: {e}"),
        }
    };
    drop(listener);
    socket.set_nonblocking(false).unwrap();
    let timeout = Some(Duration::from_secs(5));
    socket.set_read_timeout(timeout).unwrap();
    socket.set_write_timeout(timeout).unwrap();
    let mut address = [0; 16];
    address[..4].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
    let mut endpoint = Endpoint::new(Options::default()).with_h2(vec![true], 100, 1_048_576);
    let opened = endpoint.control(&Message::Opened {
        connection: CONNECTION,
        listener: 0,
        tls: true,
        alpn: Alpn::H2,
        peer: Address {
            address,
            v6: false,
            port: peer.port(),
        },
        sni: Name::EMPTY,
    });
    // Deliver server SETTINGS even before the first read.
    send(&mut socket, opened);
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let date = HttpDate::from_unix(0);
    let mut buf = [0; MOST_PAYLOAD];
    loop {
        assert!(start.elapsed() < Duration::from_secs(12));
        let n = socket.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        let answer = endpoint.record(CONNECTION, Kind::Data, &buf[..n], &here, &date);
        // libcurl can send GOAWAY(NO_ERROR) after the last transfer.
        // The socket may already be gone when we get the reply.
        if !answer.control.is_empty() {
            assert_eq!(
                answer.control,
                [Message::Close {
                    connection: CONNECTION,
                    graceful: true
                }]
            );
            let [(CONNECTION, Kind::Data, last), (CONNECTION, Kind::End, _)] =
                answer.records.as_slice()
            else {
                panic!("unexpected close {answer:?}")
            };
            assert_eq!(last, &[0, 0, 8, 7, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0]);
            break;
        }
        send(&mut socket, answer);
    }
}

fn send(socket: &mut TcpStream, answer: Answer) {
    assert!(answer.refused.is_empty(), "{:?}", answer.refused);
    assert!(answer.control.is_empty(), "{:?}", answer.control);
    for (id, kind, payload) in answer.records {
        assert_eq!((id, kind), (CONNECTION, Kind::Data));
        socket.write_all(&payload).unwrap();
    }
}
