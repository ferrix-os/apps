#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use super::*;

const CLIENT_REQUEST: &[u8] = b"GET /app/items?page=2 HTTP/1.1\r\nHost: ferrgate.test\r\n\
    X-Forwarded-For: 10.6.6.6\r\nX-Real-IP: 10.6.6.6\r\nAccept: text/html\r\n\r\n";

fn head(bytes: &[u8]) -> RequestHead {
    let mut parser = RequestParser::new(Options::default());
    match parser.advance(bytes).1 {
        Event::Head(head) => *head,
        other => panic!("{other:?}"),
    }
}

fn peer() -> ferrgate_proto::Endpoint {
    let mut address = [0; 16];
    address[..4].copy_from_slice(&[10, 0, 2, 2]);
    ferrgate_proto::Endpoint {
        address,
        v6: false,
        port: 49_152,
    }
}

fn upstream() -> Upstream {
    Upstream {
        host: "backend.internal:8080".into(),
        pass_host: true,
    }
}

#[test]
fn a_request_crosses_and_goes_up_with_ferrgates_forwarding_fields() {
    let message = request(
        9,
        &head(CLIENT_REQUEST),
        &[],
        &peer(),
        true,
        Persist::KeepAlive,
    )
    .unwrap();
    let read = read_request(&message).unwrap();
    assert_eq!(read.id, 9);
    assert_eq!(read.client.address, IpAddr::V4(Ipv4Addr::new(10, 0, 2, 2)));
    assert_eq!(read.client.host, "ferrgate.test");
    assert_eq!(read.client.port, 443);
    assert!(read.client.tls && !read.client.trusted);
    assert!(read.side.tls && !read.side.head_request && !read.side.http10);

    let up = upstream_request(&read, &upstream()).unwrap();
    let (seen, body) = read_again(&up).unwrap();
    assert!(body.is_empty());
    assert_eq!(seen.authority.host, "ferrgate.test");
    assert_eq!(seen.query.as_deref(), Some("page=2"));
    assert_eq!(seen.field("x-forwarded-for"), Some(&b"10.0.2.2"[..]));
    assert_eq!(seen.field("x-forwarded-proto"), Some(&b"https"[..]));
    assert_eq!(seen.field("x-real-ip"), None);
    assert_eq!(seen.field("accept"), Some(&b"text/html"[..]));
}

#[test]
fn a_hostile_request_message_is_refused() {
    let good = request(
        9,
        &head(CLIENT_REQUEST),
        &[],
        &peer(),
        false,
        Persist::Close,
    )
    .unwrap();
    // The fixed part and the host (`ferrgate.test`): 44 bytes.
    for cut in 0..44 {
        assert_eq!(read_request(&good[..cut]), Err(Refused), "cut at {cut}");
    }
    let mut tag = good.clone();
    tag[0] = 0x40;
    assert_eq!(read_request(&tag), Err(Refused));
    let mut flags = good.clone();
    flags[9] = 8;
    assert_eq!(read_request(&flags), Err(Refused));
    let mut persist = good.clone();
    persist[10] = 3;
    assert_eq!(read_request(&persist), Err(Refused));
    let mut v4 = good.clone();
    v4[11 + 15] = 1;
    assert_eq!(
        read_request(&v4),
        Err(Refused),
        "an IPv4 address with more bytes"
    );

    // A request the strict parser refuses never goes up.
    let mut smuggled = read_request(&good).unwrap();
    smuggled.bytes =
        b"GET / HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\nTransfer-Encoding: chunked\r\n\r\n"
            .to_vec();
    assert!(upstream_request(&smuggled, &upstream()).is_err());
    smuggled.bytes = b"GET / HTTP/1.1\r\n".to_vec();
    assert_eq!(upstream_request(&smuggled, &upstream()), Err(Status(400)));
}

#[test]
fn an_answer_is_read_whole_and_no_further() {
    let response = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok";
    let mut reading =
        Reading::head(&answer(3, true, u32::try_from(response.len()).unwrap())).unwrap();
    assert!(reading.close_client && !reading.whole());
    reading.chunk(&chunk(3, &response[..10])).unwrap();
    reading.chunk(&chunk(3, &response[10..])).unwrap();
    assert!(reading.whole());
    assert_eq!(reading.bytes, response);
    assert_eq!(reading.chunk(&chunk(3, b"x")), Err(Refused));
    assert_eq!(answer_id(&chunk(3, b"x")), Some(3));
    assert_eq!(answer_id(&answer(4, false, 0)), Some(4));
    assert_eq!(
        Reading::head(&answer(3, false, MOST_RESPONSE + 1)),
        Err(Refused)
    );
    assert_eq!(
        Reading::head(&[ANSWER, 0, 0, 0, 0, 2, 0, 0, 0, 0]),
        Err(Refused)
    );
    assert_eq!(Reading::head(&chunk(3, b"abcde")), Err(Refused));
}

#[test]
fn a_body_crosses_with_its_length_and_goes_up_reframed() {
    let post = b"POST /app/items HTTP/1.1\r\nHost: ferrgate.test\r\nContent-Length: 7\r\n\r\n";
    let message = request(
        9,
        &head(post),
        b"{\"a\":1}",
        &peer(),
        true,
        Persist::KeepAlive,
    )
    .unwrap();
    let read = read_request(&message).unwrap();
    let up = upstream_request(&read, &upstream()).unwrap();
    let (seen, body) = read_again(&up).unwrap();
    assert_eq!(seen.method, ferrgate_http1::Method::Post);
    assert_eq!(body, b"{\"a\":1}");
}

#[test]
fn a_plan_without_a_proxy_route_idles_and_one_with_it_serves() {
    assert_eq!(start(None), Start::Idle);
    let Start::Serve { to, route } = start(Some(([10, 0, 3, 2], 8080, true))) else {
        panic!("a plan with an upstream serves it");
    };
    assert_eq!(to.address[..4], [10, 0, 3, 2]);
    assert_eq!(to.port, 8080);
    assert_eq!(route.host, "10.0.3.2:8080");
    assert!(route.pass_host);
}
