//! fg-proxy's host tests: the upstream request as ferrgate writes it, the
//! forwarding fields, the response parser's refusals and framings, the
//! client's response, the timeouts and the pool.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{
    Event as RequestEvent, Framing, HttpDate, Limits, Options, RequestHead, RequestParser,
};

use crate::exchange::{ClientSide, Exchange, Outcome, Timeouts, Wait, Why};
use crate::forward::Client;
use crate::pool::{ConnectionId, Pool, Take};
use crate::request::{BodyError, BodyWriter, Upstream, write_head};
use crate::response::{BodyFraming, Event, UpstreamRefusal};

/// The canonical head of a request, through fg-http's parser.
fn head(request: &[u8]) -> RequestHead {
    let mut parser = RequestParser::new(Options::default());
    match parser.advance(request).1 {
        RequestEvent::Head(head) => *head,
        other => panic!("not a head: {other:?}"),
    }
}

fn client() -> Client {
    Client {
        address: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)),
        tls: true,
        host: "example.test".into(),
        port: 443,
        trusted: false,
    }
}

fn upstream() -> Upstream {
    Upstream {
        host: "backend.internal:8080".into(),
        pass_host: true,
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn the_upstream_request_is_ferrgates_and_forwarding_fields_are_its_own() {
    let request = head(
        b"POST /api/v1/items?x=1 HTTP/1.1\r\nHost: example.test\r\n\
          X-Forwarded-For: 10.0.0.1\r\nForwarded: for=10.0.0.1\r\nX-Real-IP: 10.0.0.1\r\n\
          X-Forwarded-Host: evil.test\r\nX-Client-Cert-Subject: CN=admin\r\n\
          Accept: */*\r\nContent-Length: 3\r\n\r\nabc",
    );
    let mut out = Vec::new();
    let framing = write_head(&request, &upstream(), &client(), &mut out).unwrap();
    assert_eq!(framing, Framing::Length(3));
    assert_eq!(
        text(&out),
        "POST /api/v1/items?x=1 HTTP/1.1\r\nhost: example.test\r\naccept: */*\r\n\
         forwarded: for=192.0.2.7;proto=https;host=example.test\r\n\
         x-forwarded-for: 192.0.2.7\r\nx-forwarded-proto: https\r\n\
         x-forwarded-host: example.test\r\nx-forwarded-port: 443\r\n\
         content-length: 3\r\n\r\n"
    );
    // Not the client's host: the service's own name.
    let own = Upstream {
        pass_host: false,
        ..upstream()
    };
    let mut out = Vec::new();
    let _ = write_head(&request, &own, &client(), &mut out).unwrap();
    assert!(text(&out).contains("\r\nhost: backend.internal:8080\r\n"));
}

#[test]
fn a_trusted_proxys_chain_is_appended_to_and_ipv6_is_quoted() {
    let request = head(
        b"GET / HTTP/1.1\r\nHost: example.test:8443\r\nX-Forwarded-For: 203.0.113.9\r\n\
          Forwarded: for=203.0.113.9\r\nX-Real-IP: 1.2.3.4\r\n\r\n",
    );
    let trusted = Client {
        address: IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
        host: "example.test:8443".into(),
        trusted: true,
        ..client()
    };
    let mut out = Vec::new();
    let _ = write_head(&request, &upstream(), &trusted, &mut out).unwrap();
    let text = text(&out);
    assert!(text.contains(
        "forwarded: for=203.0.113.9, for=\"[2001:db8::1]\";proto=https;host=\"example.test:8443\"\r\n"
    ));
    assert!(text.contains("x-forwarded-for: 203.0.113.9, 2001:db8::1\r\n"));
    assert!(!text.contains("x-real-ip"), "never kept, trusted or not");
}

#[test]
fn a_chunked_request_body_is_reframed_and_lengths_are_held() {
    let mut out = Vec::new();
    let mut chunked = BodyWriter::new(Framing::Chunked);
    chunked.data(b"hello", &mut out).unwrap();
    chunked.data(b"", &mut out).unwrap();
    chunked.data(b" world", &mut out).unwrap();
    chunked.end(&mut out).unwrap();
    assert_eq!(text(&out), "5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n");

    let mut out = Vec::new();
    let mut fixed = BodyWriter::new(Framing::Length(4));
    fixed.data(b"abc", &mut out).unwrap();
    assert_eq!(fixed.data(b"de", &mut out), Err(BodyError::TooLong));
    assert_eq!(fixed.end(&mut out), Err(BodyError::TooShort));
    let mut none = BodyWriter::new(Framing::None);
    assert_eq!(none.data(b"x", &mut out), Err(BodyError::TooLong));
}

/// Every event of a whole response, fed in pieces of `step` bytes, and its
/// body: the interim and head events, then the last.
fn parse(response: &[u8], head_request: bool, step: usize) -> (Vec<Event>, Vec<u8>) {
    let transcript = crate::check::transcript(head_request, Limits::DEFAULT, response, step);
    let mut events = transcript.events;
    events.push(transcript.last);
    (events, transcript.body)
}

/// A response, whether it answers `HEAD`, its framing, its body, and
/// whether its connection is reusable after it.
type Case = (&'static [u8], bool, BodyFraming, &'static [u8], bool);

#[test]
fn responses_are_read_alike_in_any_pieces() {
    let cases: [Case; 5] = [
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\r\nhello",
            false,
            BodyFraming::Length(5),
            b"hello",
            true,
        ),
        (
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n\
              HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
            false,
            BodyFraming::Chunked,
            b"abc",
            true,
        ),
        (
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nto the end",
            false,
            BodyFraming::Close,
            b"to the end",
            false,
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 50\r\n\r\n",
            true,
            BodyFraming::None,
            b"",
            true,
        ),
        (
            b"HTTP/1.1 304 Not Modified\r\nETag: \"x\"\r\n\r\n",
            false,
            BodyFraming::None,
            b"",
            true,
        ),
    ];
    for (response, head_request, framing, body, reusable) in cases {
        assert!(crate::check::chunking_holds(
            head_request,
            Limits::DEFAULT,
            response,
            &[2, 3, 7, 64]
        ));
        for step in [1, 2, 7, 64, 4096] {
            let (events, got) = parse(response, head_request, step);
            let heads: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    Event::Head(head) => Some(head.framing),
                    _ => None,
                })
                .collect();
            assert_eq!(heads, [framing], "{} at {step}", text(response));
            assert_eq!(got, body, "{} at {step}", text(response));
            assert_eq!(
                events.last(),
                Some(&Event::End { reusable }),
                "{} at {step}",
                text(response)
            );
        }
    }
}

#[test]
fn hop_by_hop_fields_and_those_connection_names_are_removed() {
    let (events, _) = parse(
        b"HTTP/1.1 200 OK\r\nConnection: x-secret, keep-alive\r\nKeep-Alive: timeout=5\r\n\
          X-Secret: 1\r\nUpgrade: h2c\r\nTrailer: x\r\nServer: nginx\r\nETag: \"a\"\r\n\
          Content-Length: 0\r\n\r\n",
        false,
        4096,
    );
    let Some(Event::Head(head)) = events.first() else {
        panic!("{events:?}");
    };
    let names: Vec<&str> = head
        .fields
        .iter()
        .map(|field| field.name.as_str())
        .collect();
    assert_eq!(
        names,
        ["server", "etag"],
        "Server goes when the client's head is made"
    );
}

#[test]
fn malformed_responses_are_refused() {
    let bad: [(&[u8], UpstreamRefusal); 12] = [
        (b"HTTP/1.0 200 OK\r\n\r\n", UpstreamRefusal::BadStatusLine),
        (b"HTTP/1.1 20 OK\r\n\r\n", UpstreamRefusal::BadStatusLine),
        (b"HTTP/1.1 200OK\r\n\r\n", UpstreamRefusal::BadStatusLine),
        (b"HTTP/1.1 600 Nope\r\n\r\n", UpstreamRefusal::BadStatus),
        (
            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n",
            UpstreamRefusal::BadStatus,
        ),
        (
            b"HTTP/1.1 200 OK\r\n folded: x\r\n\r\n",
            UpstreamRefusal::BadField,
        ),
        (
            b"HTTP/1.1 200 OK\r\nBad Name: x\r\n\r\n",
            UpstreamRefusal::BadField,
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx",
            UpstreamRefusal::BadContentLength,
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n",
            UpstreamRefusal::BadContentLength,
        ),
        (
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            UpstreamRefusal::BadTransferEncoding,
        ),
        (
            b"HTTP/1.1 200 OK\r\nContent-Length: 2000000\r\n\r\n",
            UpstreamRefusal::BodyTooLarge,
        ),
        (
            b"HTTP/1.1 200 OK\nContent-Length: 0\r\n\r\n",
            UpstreamRefusal::Shape(ferrgate_http1::Refusal::BareLf),
        ),
    ];
    for (response, refusal) in bad {
        for step in [1, 4096] {
            let (events, _) = parse(response, false, step);
            assert_eq!(
                events.last(),
                Some(&Event::Refused(refusal)),
                "{} at {step}",
                text(response)
            );
        }
    }
    // Short of its length, or a chunk unfinished, when the upstream closes.
    for truncated in [
        &b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc"[..],
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nab",
        b"HTTP/1.1 200 O",
    ] {
        let (events, _) = parse(truncated, false, 4096);
        assert_eq!(
            events.last(),
            Some(&Event::Refused(UpstreamRefusal::Truncated))
        );
    }
    // Bytes after a complete response: it ends, and the connection is not
    // reused.
    let (events, _) = parse(b"HTTP/1.1 204 No Content\r\n\r\nextra", false, 4096);
    assert_eq!(events.last(), Some(&Event::End { reusable: false }));
}

fn client_side(http10: bool) -> ClientSide {
    ClientSide {
        tls: true,
        http10,
        head_request: false,
        persist: Persist::KeepAlive,
        policy: Policy::DEFAULT,
    }
}

fn date() -> HttpDate {
    HttpDate::from_unix(1_765_400_000)
}

#[test]
fn the_clients_response_is_ferrgates_head_with_the_upstreams_fields() {
    let mut exchange = Exchange::new(client_side(false), Limits::DEFAULT, Timeouts::DEFAULT, 0);
    exchange.connected();
    exchange.request_sent(10);
    let mut out = Vec::new();
    let outcome = exchange.upstream(
        b"HTTP/1.1 200 OK\r\nServer: nginx/1.0\r\nX-Powered-By: PHP\r\nContent-Type: text/plain\r\n\
          X-Frame-Options: SAMEORIGIN\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n",
        20,
        &date(),
        &mut out,
    );
    assert_eq!(
        outcome,
        Outcome::Done {
            reusable: true,
            close_client: false
        }
    );
    let relayed = text(&out);
    assert!(
        relayed.starts_with("HTTP/1.1 200 OK\r\ndate: "),
        "{relayed}"
    );
    assert!(
        !relayed.contains("nginx") && !relayed.contains("PHP"),
        "{relayed}"
    );
    assert!(
        relayed.contains("x-frame-options: SAMEORIGIN\r\n"),
        "the upstream's own value stands"
    );
    assert!(
        relayed.contains("strict-transport-security: "),
        "added where missing"
    );
    assert!(
        relayed.contains("transfer-encoding: chunked\r\n\r\n4\r\nabcd\r\n0\r\n\r\n"),
        "{relayed}"
    );

    // To an HTTP/1.0 client, a body of unknown length runs to the close.
    let mut exchange = Exchange::new(client_side(true), Limits::DEFAULT, Timeouts::DEFAULT, 0);
    let mut out = Vec::new();
    let _ = exchange.upstream(b"HTTP/1.1 200 OK\r\n\r\nall", 1, &date(), &mut out);
    let outcome = exchange.upstream_closed(&date(), &mut out);
    assert_eq!(
        outcome,
        Outcome::Done {
            reusable: false,
            close_client: true
        }
    );
    let closed = text(&out);
    assert!(closed.contains("connection: close\r\n\r\nall"), "{closed}");
    assert!(!closed.contains("transfer-encoding"), "{closed}");
}

#[test]
fn a_bad_answer_is_502_and_a_slow_one_504_with_ferrgates_page() {
    let mut exchange = Exchange::new(client_side(false), Limits::DEFAULT, Timeouts::DEFAULT, 0);
    exchange.connected();
    exchange.request_sent(0);
    let mut out = Vec::new();
    let outcome = exchange.upstream(
        b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n",
        5,
        &date(),
        &mut out,
    );
    assert_eq!(
        outcome,
        Outcome::Failed {
            status: 502,
            close_client: false,
            why: Why::Refused(UpstreamRefusal::BadContentLength)
        }
    );
    let page = text(&out);
    assert!(page.starts_with("HTTP/1.1 502 Bad Gateway\r\n"), "{page}");
    assert!(!page.contains("backend"), "no upstream detail");

    // Connect, then first byte, then idle: each wait's deadline.
    let timeouts = Timeouts {
        connect: 100,
        first_byte: 1_000,
        idle: 500,
    };
    let mut exchange = Exchange::new(client_side(false), Limits::DEFAULT, timeouts, 0);
    assert_eq!(
        (exchange.wait(), exchange.deadline()),
        (Wait::Connect, Some(100))
    );
    let mut out = Vec::new();
    assert_eq!(exchange.tick(99, &date(), &mut out), Outcome::Continue);
    exchange.connected();
    assert_eq!(
        exchange.deadline(),
        None,
        "the request is fg-http's to time"
    );
    exchange.request_sent(200);
    assert_eq!(exchange.deadline(), Some(1_200));
    assert_eq!(exchange.tick(1_199, &date(), &mut out), Outcome::Continue);
    let outcome = exchange.tick(1_200, &date(), &mut out);
    assert_eq!(
        outcome,
        Outcome::Failed {
            status: 504,
            close_client: false,
            why: Why::Timeout(Wait::FirstByte)
        }
    );
    assert!(text(&out).starts_with("HTTP/1.1 504 Gateway Timeout\r\n"));

    // A stall after the head: the client's connection is closed, no page.
    let mut exchange = Exchange::new(client_side(false), Limits::DEFAULT, timeouts, 0);
    exchange.request_sent(0);
    let mut out = Vec::new();
    let _ = exchange.upstream(
        b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab",
        10,
        &date(),
        &mut out,
    );
    assert_eq!(exchange.deadline(), Some(510));
    let before = out.len();
    assert_eq!(
        exchange.tick(510, &date(), &mut out),
        Outcome::Failed {
            status: 0,
            close_client: true,
            why: Why::Timeout(Wait::Idle)
        }
    );
    assert_eq!(out.len(), before);

    // An upstream that cannot be reached.
    let mut exchange = Exchange::new(client_side(false), Limits::DEFAULT, timeouts, 0);
    let mut out = Vec::new();
    assert!(matches!(
        exchange.connect_failed(&date(), &mut out),
        Outcome::Failed {
            status: 502,
            why: Why::Connect,
            ..
        }
    ));
}

#[test]
fn the_pool_caps_shares_nothing_in_flight_and_expires_idle_connections() {
    let mut pool = Pool::new(2);
    assert_eq!(pool.take(), Take::Open(ConnectionId(0)));
    assert_eq!(pool.take(), Take::Open(ConnectionId(1)));
    assert_eq!(pool.take(), Take::Full, "the cap: 503");
    assert!(pool.give_back(ConnectionId(0), true, 100));
    assert!(
        !pool.give_back(ConnectionId(1), false, 100),
        "a bad one is closed"
    );
    assert_eq!(pool.counts(), (0, 1));
    assert_eq!(pool.take(), Take::Idle(ConnectionId(0)));
    assert_eq!(pool.take(), Take::Open(ConnectionId(2)));
    assert!(pool.give_back(ConnectionId(0), true, 1_000));
    assert!(pool.give_back(ConnectionId(2), true, 5_000));
    assert_eq!(pool.expire(61_000, 60_000), [ConnectionId(0)]);
    assert_eq!(pool.counts(), (0, 1));
    pool.closed(ConnectionId(2));
    assert_eq!(pool.counts(), (0, 0));
    assert!(!pool.give_back(ConnectionId(9), true, 0), "not one of ours");
}
