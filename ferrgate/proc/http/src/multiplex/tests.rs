use super::*;
use crate::exchange::Payload;
use ferrgate_http1::response::Response;

fn sample() -> Vec<Field> {
    vec![
        Field::new(":method", "POST"),
        Field::new(":scheme", "https"),
        Field::new(":authority", "WWW.Example.org:443"),
        Field::new(":path", "/site/%66ile?x=%2f?y"),
    ]
}

fn answer(status: u16, body: Payload) -> Ready {
    Ready {
        response: Response::new(status),
        body,
        head_only: false,
        refused: false,
    }
}

#[test]
fn hpack_and_qpack_map_to_the_same_canonical_head() {
    let mut fields = sample();
    fields.extend([
        Field::new("cookie", "a=1"),
        Field::new("x-app", "ok"),
        Field::new("cookie", "b=2"),
        Field::new("expect", "100-Continue"),
        Field::new("te", "Trailers"),
        Field::new("content-length", "003"),
        Field::new("proxy-authorization", "Basic fake"),
        Field::new("trailer", "digest"),
        Field::new("http2-settings", "x"),
    ]);
    let mut wire = vec![];
    ferrgate_hpack::Encoder::new(4096, 4096).encode(fields.iter().map(Field::as_ref), &mut wire);
    let mut hp = ferrgate_hpack::Decoder::new(Default::default());
    let mut decoded = vec![];
    for byte in wire.chunks(1) {
        hp.feed(byte, &mut decoded).unwrap();
    }
    hp.end_block().unwrap();
    let head = request(&decoded).unwrap();
    assert!(head.persist && head.expect_continue && head.te_trailers);
    assert_eq!(head.authority.host, "www.example.org");
    assert_eq!(head.authority.port, Some(443));
    assert_eq!(head.method, Method::Post);
    assert_eq!(head.path.as_ref().unwrap().encode(), "/site/file");
    assert_eq!(head.query.as_deref(), Some("x=%2f?y"));
    assert_eq!(head.framing, Framing::Length(3));
    assert_eq!(head.fields.len(), 2);
    assert_eq!(head.fields[0].name, "cookie");
    assert_eq!(head.fields[0].value, b"a=1; b=2");
    assert_eq!(head.field("x-app"), Some(b"ok".as_slice()));

    wire.clear();
    ferrgate_http3::writer::headers(
        Section::Request {
            extended_connect: false,
        },
        &fields,
        Default::default(),
        &mut wire,
    )
    .unwrap();
    let mut qp = ferrgate_http3::Reader::request(false, 1024);
    let mut qhead = None;
    wire.extend_from_slice(b"\0\x03abc");
    for byte in wire.chunks(1) {
        qp.feed(byte, |event| {
            if let ferrgate_http3::Event::Headers(_, fields) = event {
                qhead = Some(request(&fields).unwrap());
            }
        })
        .unwrap();
    }
    qp.finish().unwrap();
    assert_eq!(qhead, Some(head));
}

#[test]
fn authority_host_and_path_rules() {
    let mut fields = sample();
    fields.remove(2);
    fields.push(Field::new("host", "[::1]:8443"));
    let head = request(&fields).unwrap();
    assert_eq!(head.authority.host, "[::1]");
    assert_eq!(head.framing, Framing::None);
    for host in ["other", "", "WWW.Example.org"] {
        let mut fields = sample();
        fields.push(Field::new("host", host));
        assert_eq!(request(&fields), Err(400));
    }
    let mut fields = sample();
    fields.push(Field::new("host", "WWW.Example.org:443"));
    request(&fields).unwrap();
    for (index, bad) in [
        (0, "GET X"),
        (1, "http"),
        (2, "[:::]"),
        (2, "me@host"),
        (3, "*"),
        (3, "/%2f"),
        (3, "/../secret"),
        (3, "/a?x\r\nhost: bad"),
        (3, "//host"),
    ] {
        let mut fields = sample();
        fields[index].value = bad.as_bytes().to_vec();
        assert_eq!(request(&fields), Err(400), "{bad}");
    }
    let mut fields = sample();
    fields[0].value = b"OPTIONS".to_vec();
    fields[3].value = b"*".to_vec();
    assert_eq!(request(&fields).unwrap().form, Form::Asterisk);
}

#[test]
fn malformed_headers_never_reach_the_exchange() {
    for (name, value, status) in [
        (":method", "GET", 400),
        (":status", "200", 400),
        ("x-Test", "1", 400),
        ("x-test", "x\nset-cookie:y", 400),
        ("x-test", "x\0", 400),
        ("te", "gzip", 400),
        ("transfer-encoding", "chunked", 400),
        ("connection", "close", 400),
        ("content-length", "1,1", 400),
        ("content-length", "0000000000000000000", 400),
        ("content-length", "1048577", 413),
        ("expect", "other", 417),
    ] {
        let mut fields = sample();
        fields.push(Field::new(name, value));
        assert_eq!(request(&fields), Err(status));
    }
    for (name, value, status) in [
        ("expect", "100-continue", 417),
        ("content-length", "1", 400),
    ] {
        let mut fields = sample();
        fields.extend(vec![Field::new(name, value); 2]);
        assert_eq!(request(&fields), Err(status));
    }
    let mut fields = sample();
    fields.insert(0, Field::new("x", "y"));
    assert_eq!(request(&fields), Err(400));
    let mut large = sample();
    large.extend(vec![Field::new("cookie", vec![b'a'; 4096]); 2]);
    assert_eq!(request(&large), Err(431));
}

#[test]
fn unsupported_methods_and_extension() {
    let connect = vec![
        Field::new(":method", "CONNECT"),
        Field::new(":authority", "host:443"),
    ];
    assert_eq!(request(&connect), Err(501));
    let mut fields = sample();
    fields[0].value = b"TRACE".to_vec();
    assert_eq!(request(&fields), Err(501));
    fields[0].value = b"CUSTOM".to_vec();
    assert_eq!(
        request(&fields).unwrap().method,
        Method::Other("CUSTOM".into())
    );
    fields[0].value = b"CONNECT".to_vec();
    fields.push(Field::new(":protocol", "websocket"));
    assert_eq!(request(&fields), Err(400));
}

#[test]
fn trailers_do_not_override_the_routed_request() {
    trailers(&[Field::new("digest", "abc")]).unwrap();
    for name in [
        ":path",
        "host",
        "te",
        "content-length",
        "authorization",
        "expect",
        "content-type",
        "content-encoding",
        "cookie",
    ] {
        assert_eq!(trailers(&[Field::new(name, "x")]), Err(400));
    }
    assert_eq!(trailers(&vec![Field::new("x", ""); 17]), Err(431));
}

#[test]
fn date_length_and_sensitive_literals_survive_compression() {
    let mut ready = answer(200, Payload::Bytes(b"abc".to_vec()));
    ready.head_only = true;
    ready.response.add("Set-Cookie", b"a=secret").unwrap();
    ready.response.add("Set-Cookie", b"b=secret").unwrap();
    ready.response.add("x-app", b"private").unwrap();
    ready.response.add("server", b"upstream").unwrap();
    let date = HttpDate::from_unix(0);
    let fields = response(&ready, date).unwrap();
    assert_eq!(fields[0], Field::new(":status", "200"));
    assert_eq!(value(&fields, b"date"), Some(date.as_bytes().as_slice()));
    assert_eq!(value(&fields, b"content-length"), Some(b"3".as_slice()));
    assert_eq!(value(&fields, b"server"), None);
    assert_eq!(
        fields
            .iter()
            .filter(|f| f.name == b"set-cookie" && f.never_indexed)
            .count(),
        2
    );
    assert!(
        fields
            .iter()
            .find(|f| f.name == b"x-app")
            .unwrap()
            .never_indexed
    );

    let mut wire = vec![];
    ferrgate_hpack::Encoder::new(4096, 4096).encode(fields.iter().map(Field::as_ref), &mut wire);
    let mut decoder = ferrgate_hpack::Decoder::new(Default::default());
    let mut decoded = vec![];
    decoder.feed(&wire, &mut decoded).unwrap();
    decoder.end_block().unwrap();
    assert_eq!(decoded, fields);
    wire.clear();
    ferrgate_http3::writer::headers(
        Section::Response {
            head: true,
            connect: false,
        },
        &fields,
        Default::default(),
        &mut wire,
    )
    .unwrap();
    let mut reader = ferrgate_http3::Reader::response(true, false, 0);
    let mut got = None;
    reader
        .feed(&wire, |evt| {
            if let ferrgate_http3::Event::Headers(_, hdrs) = evt {
                got = Some(hdrs);
            }
        })
        .unwrap();
    reader.finish().unwrap();
    assert_eq!(got, Some(fields));
}

#[test]
fn bodyless_and_untrusted_responses() {
    for status in [100, 103, 204, 304] {
        let fields = response(&answer(status, Payload::None), HttpDate::NO_CLOCK).unwrap();
        assert_eq!(fields, vec![Field::new(":status", status.to_string())]);
        assert_eq!(
            response(&answer(status, Payload::Bytes(vec![1])), HttpDate::NO_CLOCK),
            Err(500)
        );
    }
    let mut ready = answer(308, Payload::Bytes(vec![]));
    assert_eq!(
        value(
            &response(&ready, HttpDate::NO_CLOCK).unwrap(),
            b"content-length"
        ),
        Some(b"0".as_slice())
    );
    for (name, value) in [
        (":status", "400"),
        ("date", "fake"),
        ("content-length", "0"),
        ("connection", "close"),
        ("transfer-encoding", "chunked"),
        ("x", "bad\r\nx: secret"),
        ("Upper", "y"),
    ] {
        ready.response.fields = vec![Header {
            name: name.into(),
            value: value.as_bytes().to_vec(),
        }];
        assert_eq!(response(&ready, HttpDate::NO_CLOCK), Err(500));
    }
}
