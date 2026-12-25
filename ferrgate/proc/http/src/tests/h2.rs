//! HTTP/2 from the ring boundary, including the proxy channel in reverse.
use super::*;
use crate::endpoint::{Answer as Records, Endpoint};
use ferrgate_hpack::{Decoder, Encoder, FieldRef};
use ferrgate_http2::{ErrorCode as Code, FrameWriter, PREFACE, Settings, StreamId as Id};
use ferrgate_proto::{Alpn, Message, Name};
use ferrgate_ring::Kind;

fn opened(tls: bool) -> Message {
    Message::Opened {
        connection: 5,
        listener: 0,
        peer: ferrgate_proto::Endpoint {
            address: [0; 16],
            v6: false,
            port: 4321,
        },
        tls,
        alpn: Alpn::H2,
        sni: Name::EMPTY,
    }
}

fn open(limit: u32) -> Endpoint {
    let mut ep = Endpoint::new(Options::default()).with_h2(vec![true], limit, 1_048_576);
    let response = frames(ep.control(&opened(true)));
    assert_eq!(response[0].0, 4);
    assert_eq!(response[1].0, 8);
    ep
}

type Frame = (u8, u8, u32, Vec<u8>);
fn frames(answer: Records) -> Vec<Frame> {
    let bytes: Vec<_> = answer
        .records
        .into_iter()
        .flat_map(|(id, _, chunk)| {
            assert_eq!(id, 5);
            chunk
        })
        .collect();
    let mut result = Vec::new();
    let mut rest = bytes.as_slice();
    while !rest.is_empty() {
        let n = u32::from_be_bytes([0, rest[0], rest[1], rest[2]]) as usize;
        result.push((
            rest[3],
            rest[4],
            u32::from_be_bytes(rest[5..9].try_into().unwrap()),
            rest[9..9 + n].to_vec(),
        ));
        rest = &rest[9 + n..];
    }
    result
}
fn receive(ep: &mut Endpoint, input: &[u8], site: &Site<'_>) -> Vec<Frame> {
    frames(ep.record(5, Kind::Data, input, site, &HttpDate::from_unix(0)))
}

fn preface(initial: Option<u32>) -> Vec<u8> {
    let mut out = PREFACE.to_vec();
    FrameWriter::new().settings(
        &Settings {
            initial_window_size: initial,
            ..Settings::default()
        },
        &mut out,
    );
    out
}

fn request(
    out: &mut Vec<u8>,
    id: u32,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    end: bool,
) {
    let mut block = Vec::new();
    let fields = [
        (":method", method),
        (":scheme", "https"),
        (":authority", "ferrgate.test"),
        (":path", path),
    ];
    Encoder::http2(4096).encode(
        fields
            .iter()
            .chain(headers)
            .map(|(k, v)| FieldRef::new(k.as_bytes(), v.as_bytes())),
        &mut block,
    );
    FrameWriter::new()
        .headers(Id::new(id).unwrap(), &block, end, out)
        .unwrap();
}

fn field(decoder: &mut Decoder, frame: &Frame, key: &str) -> Vec<u8> {
    assert_eq!(frame.0, 1);
    let mut fields = Vec::new();
    decoder.feed(&frame.3, &mut fields).unwrap();
    decoder.end_block().unwrap();
    fields
        .iter()
        .find(|f| f.name == key.as_bytes())
        .unwrap()
        .value
        .clone()
}

#[test]
fn no_cleartext_or_unconfigured_h2() {
    let mut ep = Endpoint::new(Options::default()).with_h2(vec![true], 2, 65_535);
    assert_eq!(ep.control(&opened(false)).refused, [(5, "h2.not_served")]);
    let mut bad = Endpoint::new(Options::default()).with_h2(vec![true], 2, 0);
    assert_eq!(bad.control(&opened(true)).refused, [(5, "h2.not_served")]);
    assert_eq!(bad.open(), 0);
}

#[test]
fn fragmented_requests_streams_wait_for_their_own_window() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut ep = open(2);
    let mut wire = preface(Some(0));
    request(&mut wire, 1, "GET", "/", &[], true);
    request(&mut wire, 3, "GET", "/style.css", &[], true);
    let mut reply = Records::default();
    for b in wire {
        reply.records.extend(
            ep.record(5, Kind::Data, &[b], &here, &HttpDate::from_unix(0))
                .records,
        );
    }
    let head = frames(reply);
    assert_eq!(
        head.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(),
        [(4, 0), (1, 1), (1, 3)]
    );
    let mut update = Vec::new();
    for (id, credit) in [(3, 4), (1, 1), (1, 100)] {
        FrameWriter::new()
            .window_update(Id::new(id).unwrap(), credit, &mut update)
            .unwrap();
    }
    assert_eq!(
        receive(&mut ep, &update, &here),
        [
            (0, 1, 3, b"h1{}".to_vec()),
            (0, 0, 1, b"<".to_vec()),
            (0, 1, 1, INDEX.as_bytes()[1..].to_vec())
        ]
    );
    assert_eq!(ep.replies(), [2, 0, 0, 0, 0, 0]);
}

#[test]
fn proxy_responses_out_of_order_and_late_after_reset() {
    let echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let here = proxy_site(&bundle_bytes(), echo);
    let mut ep = open(3);
    let mut wire = preface(None);
    request(
        &mut wire,
        1,
        "POST",
        "/app/x",
        &[("expect", "100-continue")],
        false,
    );
    request(&mut wire, 3, "HEAD", "/app/y", &[], true);
    request(&mut wire, 5, "GET", "/app/z", &[], true);
    let w = FrameWriter::new();
    w.rst_stream(Id::new(5).unwrap(), Code::CANCEL, &mut wire)
        .unwrap();
    w.data(Id::new(1).unwrap(), b"abc", true, &mut wire)
        .unwrap();
    let mut decoder = Decoder::new(Default::default());
    let initial = receive(&mut ep, &wire, &here);
    assert_eq!(field(&mut decoder, &initial[1], ":status"), b"100");
    assert_eq!(echo.0.lock().unwrap().last().unwrap().1, "up /x 3 bytes");
    let mut reply = |stream, bytes: &[u8]| {
        frames(ep.answered(
            StreamId {
                connection: 5,
                stream,
            },
            bytes,
            true,
            &here,
            &HttpDate::from_unix(0),
        ))
    };
    assert!(reply(5, b"").is_empty());
    let head = reply(3, b"HTTP/1.1 200 OK\r\nContent-Length: 120\r\n\r\n");
    assert_eq!(head.len(), 1);
    assert_eq!((head[0].1, head[0].2), (5, 3));
    assert_eq!(field(&mut decoder, &head[0], "content-length"), b"120");
    let first = reply(
        1,
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nyes\r\n0\r\n\r\n",
    );
    assert_eq!(first[1], (0, 1, 1, b"yes".to_vec()));
    // Its upstream's to count.
    assert_eq!(ep.replies(), [0; 6]);
    assert_eq!(ep.open(), 1);
}

#[test]
fn bad_length_returns_credit_and_does_not_cancel_other_streams() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut ep = open(1);
    let mut wire = preface(None);
    request(&mut wire, 1, "POST", "/", &[("content-length", "3")], false);
    request(&mut wire, 3, "GET", "/", &[], true);
    FrameWriter::new()
        .data(Id::new(1).unwrap(), b"xy", true, &mut wire)
        .unwrap();
    request(&mut wire, 5, "GET", "/", &[], true);
    let reply = receive(&mut ep, &wire, &here);
    assert!(reply.contains(&(3, 0, 3, 7u32.to_be_bytes().to_vec())));
    assert!(reply.contains(&(3, 0, 1, 1u32.to_be_bytes().to_vec())));
    assert!(reply.contains(&(8, 0, 0, 2u32.to_be_bytes().to_vec())));
    assert!(reply.contains(&(0, 1, 5, INDEX.as_bytes().to_vec())));
    assert_eq!(ep.open(), 1);
}

#[test]
fn malformed_compression_and_ping_budget_end_the_connection() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    for code in [Code::COMPRESSION_ERROR, Code::ENHANCE_YOUR_CALM] {
        let mut ep = open(1);
        let mut wire = preface(None);
        if code == Code::COMPRESSION_ERROR {
            FrameWriter::new()
                .headers(Id::new(1).unwrap(), &[0x80], true, &mut wire)
                .unwrap();
        } else {
            for _ in 0..11 {
                FrameWriter::new().ping([0; 8], false, &mut wire);
            }
        }
        let reply = receive(&mut ep, &wire, &here);
        let last = reply.last().unwrap();
        assert_eq!(last.0, 7);
        assert_eq!(&last.3[4..], code.0.to_be_bytes());
        assert_eq!(ep.open(), 0);
    }
}

#[test]
fn deadlines_do_not_require_further_input() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut ep = open(2);
    assert!(frames(ep.tick(9_999)).is_empty());
    let last = frames(ep.tick(10_000));
    assert_eq!(last[0].0, 7);
    assert_eq!(&last[0].3[4..], Code::SETTINGS_TIMEOUT.0.to_be_bytes());
    assert_eq!(ep.open(), 0);

    let mut ep = open(2);
    let mut wire = preface(Some(0));
    FrameWriter::new().settings_ack(&mut wire);
    request(&mut wire, 1, "GET", "/", &[], true);
    request(&mut wire, 3, "POST", "/", &[], false);
    receive(&mut ep, &wire, &here);
    assert!(frames(ep.tick(29_999)).is_empty());
    assert_eq!(
        frames(ep.tick(30_000)),
        [(3, 0, 1, Code::CANCEL.0.to_be_bytes().to_vec())]
    );
    assert_eq!(
        frames(ep.tick(60_000)),
        [(3, 0, 3, Code::CANCEL.0.to_be_bytes().to_vec())]
    );
    assert_eq!(ep.open(), 1);
    assert_eq!(frames(ep.tick(60_001))[0].0, 7);
    assert_eq!(ep.open(), 0);
}

#[test]
fn reset_budget_covers_both_ends() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut ep = open(1);
    let mut wire = preface(None);
    for n in 0..101 {
        let id = n * 2 + 1;
        if n % 2 == 0 {
            request(&mut wire, id, "POST", "/", &[], false);
            FrameWriter::new()
                .rst_stream(Id::new(id).unwrap(), Code::CANCEL, &mut wire)
                .unwrap();
        } else {
            request(&mut wire, id, "GET", "/", &[("connection", "close")], true);
        }
    }
    let reply = receive(&mut ep, &wire, &here);
    let last = reply.last().unwrap();
    assert_eq!(last.0, 7);
    assert_eq!(&last.3[4..], Code::ENHANCE_YOUR_CALM.0.to_be_bytes());
    assert_eq!(ep.open(), 0);
}

#[test]
fn trailers_finish_a_body_without_a_declared_length() {
    let echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let here = proxy_site(&bundle_bytes(), echo);
    let mut ep = open(2);
    let mut wire = preface(None);
    request(&mut wire, 1, "POST", "/app/path", &[], false);
    let w = FrameWriter::new();
    let id = Id::new(1).unwrap();
    w.data(id, b"hello", false, &mut wire).unwrap();
    w.headers(id, &[], true, &mut wire).unwrap();
    receive(&mut ep, &wire, &here);
    assert_eq!(echo.0.lock().unwrap()[0].1, "up /path 5 bytes");
    assert_eq!(ep.open(), 1);
}

#[test]
fn file_replies_are_bound_to_live_tickets_even_when_a_connection_id_returns() {
    use crate::fetches::Fetches;
    use ferrgate_files::{Fetched, wire};
    let files = Fetches::default();
    let bytes = bundle_bytes();
    let mut here = site(&bytes, true);
    here.files = &files;
    let mut ep = open(2);
    let mut wire = preface(None);
    request(&mut wire, 1, "GET", "/", &[], true);
    request(&mut wire, 3, "GET", "/style.css", &[], true);
    assert_eq!(receive(&mut ep, &wire, &here).len(), 1);
    let mut ticket = 0;
    let sent = files.poll(
        1,
        |id, t| ep.waiting_file(id, t),
        |request| {
            let (t, inner) = wire::split(request).unwrap();
            ticket = t;
            wire::read_fetch(inner).unwrap().segments.is_empty()
        },
    );
    assert!(sent.is_none());
    let old = ticket;
    let mut reset = Vec::new();
    FrameWriter::new()
        .rst_stream(Id::new(1).unwrap(), Code::CANCEL, &mut reset)
        .unwrap();
    receive(&mut ep, &reset, &here);
    assert!(
        files
            .poll(
                2,
                |id, t| ep.waiting_file(id, t),
                |request| {
                    let (t, inner) = wire::split(request).unwrap();
                    ticket = t;
                    wire::read_fetch(inner).unwrap().segments == ["style.css"]
                }
            )
            .is_none()
    );
    assert_ne!(ticket, old);
    let response = wire::answer(&Fetched::NotFound);
    assert!(
        files
            .receive(&wire::tagged(old, &response[0]).unwrap())
            .is_none()
    );
    let done = files
        .receive(&wire::tagged(ticket, &response[0]).unwrap())
        .unwrap();
    assert_eq!(done.id.stream, 3);
    let answer = frames(ep.fetched(done.id, ticket, done.file, &here, &HttpDate::NO_CLOCK));
    assert_eq!(answer[0].2, 3);
    assert_eq!(
        field(&mut Decoder::new(Default::default()), &answer[0], ":status"),
        b"404"
    );

    let mut replacement = open(1);
    let mut fresh = preface(None);
    request(&mut fresh, 1, "GET", "/", &[], true);
    receive(&mut replacement, &fresh, &here);
    let id = StreamId {
        connection: 5,
        stream: 1,
    };
    assert!(!replacement.waiting_file(id, old));
    assert!(
        replacement
            .fetched(id, old, Fetched::NotFound, &here, &HttpDate::NO_CLOCK)
            .records
            .is_empty()
    );
    let timed = files
        .poll(
            2_000_000_100,
            |id, t| replacement.waiting_file(id, t),
            |_| panic!("expired"),
        )
        .unwrap();
    assert_eq!(timed.file, Fetched::Unavailable);
    let answer = frames(replacement.fetched(
        timed.id,
        timed.ticket,
        timed.file,
        &here,
        &HttpDate::NO_CLOCK,
    ));
    assert_eq!(
        field(&mut Decoder::new(Default::default()), &answer[0], ":status"),
        b"503"
    );
}

#[test]
fn http1_file_wait_resumes_a_pipeline_in_order() {
    use crate::fetches::Fetches;
    use ferrgate_files::{Fetched, wire};
    let files = Fetches::default();
    let bytes = bundle_bytes();
    let mut here = site(&bytes, true);
    here.files = &files;
    let mut ep = Endpoint::new(Options::default());
    let mut message = opened(true);
    if let Message::Opened { alpn, .. } = &mut message {
        *alpn = Alpn::Http11;
    }
    ep.control(&message);
    let date = HttpDate::from_unix(0);
    let wire=b"GET / HTTP/1.1\r\nHost: ferrgate.test\r\n\r\nHEAD /style.css HTTP/1.1\r\nHost: ferrgate.test\r\n\r\n";
    assert!(
        ep.record(5, Kind::Data, wire, &here, &date)
            .records
            .is_empty()
    );
    for stream in 1..=2 {
        let mut ticket = 0;
        assert!(
            files
                .poll(
                    5,
                    |id, t| ep.waiting_file(id, t),
                    |bytes| {
                        ticket = wire::split(bytes).unwrap().0;
                        true
                    }
                )
                .is_none()
        );
        let reply = wire::answer(&Fetched::Found {
            encoding: ferrgate_files::Encoding::Plain,
            content_type: "text/plain".into(),
            etag: *b"\"12345678123456781234567812345678\"",
            contents: b"contents".to_vec(),
        });
        assert!(
            files
                .receive(&wire::tagged(ticket, &reply[0]).unwrap())
                .is_none()
        );
        let done = files
            .receive(&wire::tagged(ticket, &reply[1]).unwrap())
            .unwrap();
        assert_eq!(done.id.stream, stream);
        let answer = ep.fetched(done.id, ticket, done.file, &here, &date);
        let payload = &answer.records[0].2;
        assert!(payload.starts_with(b"HTTP/1.1 200"));
        assert_eq!(payload.ends_with(b"contents"), stream == 1);
    }
}

#[test]
fn appliance_settings_multiplex_alt_svc_and_accounting() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut out = Vec::new();
    let mut h2 = crate::H2::appliance(0, &mut out).unwrap();
    h2.access.enable();
    assert_eq!(out[3], 4);
    let mut wire = preface(None);
    request(&mut wire, 1, "GET", "/", &[], true);
    request(&mut wire, 3, "HEAD", "/missing", &[], true);
    for chunk in wire.chunks(3) {
        assert_eq!(
            h2.receive(chunk, &here, &HttpDate::from_unix(0), 1, &mut out),
            After::Open
        );
    }
    let frames = frames(Records {
        records: vec![(5, Kind::Data, out)],
        ..Records::default()
    });
    let mut decoder = Decoder::new(ferrgate_hpack::Limits::DEFAULT);
    let mut headers = frames.iter().filter(|f| f.0 == 1);
    for id in [1, 3] {
        let header = headers.next().unwrap();
        assert_eq!(header.2, id);
        assert_eq!(
            field(&mut decoder, header, "alt-svc"),
            br#"h3=":443"; ma=300"#
        );
    }
    assert!(frames.iter().any(|f| f.0 == 0 && f.2 == 1));
    assert!(!frames.iter().any(|f| f.0 == 0 && f.2 == 3));
    assert_eq!(h2.take_counts(), ([1, 1], [1, 1, 0, 0]));
    assert_eq!(h2.take_counts(), ([0; 2], [0; 4]));
    let mut results = Vec::new();
    h2.access
        .drain(|status, labels| results.push((status, labels)));
    assert_eq!(results, [(200, [1, 1]), (404, [2, 6])]);
}

#[test]
fn an_upstream_is_told_of_every_request_given_up() {
    let echo = Box::leak(Box::new(Echo(std::sync::Mutex::new(Vec::new()))));
    let here = proxy_site(&bundle_bytes(), echo);
    let mut ep = open(5);
    let mut wire = preface(None);
    for id in [1, 3, 5] {
        request(&mut wire, id, "GET", "/app/x", &[], true);
    }
    receive(&mut ep, &wire, &here);
    assert_eq!(ep.take_gone(), []);
    let mut reset = Vec::new();
    FrameWriter::new()
        .rst_stream(Id::new(3).unwrap(), Code::CANCEL, &mut reset)
        .unwrap();
    receive(&mut ep, &reset, &here);
    let of = |streams: &[u32]| -> Vec<StreamId> {
        streams
            .iter()
            .map(|&stream| StreamId {
                connection: 5,
                stream,
            })
            .collect()
    };
    assert_eq!(ep.take_gone(), of(&[3]));
    ep.answered(
        of(&[1])[0],
        b"HTTP/1.1 204 No Content\r\n\r\n",
        false,
        &here,
        &HttpDate::from_unix(0),
    );
    ep.record(5, Kind::Reset, &[], &here, &HttpDate::from_unix(0));
    assert_eq!(ep.take_gone(), of(&[5]));
}

#[test]
fn a_reader_of_a_byte_now_and_then_is_given_up() {
    let bytes = bundle_bytes();
    let here = site(&bytes, true);
    let mut ep = open(2);
    let mut wire = preface(Some(0));
    FrameWriter::new().settings_ack(&mut wire);
    request(&mut wire, 1, "GET", "/", &[], true);
    receive(&mut ep, &wire, &here);
    let mut byte = Vec::new();
    FrameWriter::new()
        .window_update(Id::new(1).unwrap(), 1, &mut byte)
        .unwrap();
    for second in [10, 25, 40, 55] {
        assert!(frames(ep.tick(second * 1_000)).is_empty());
        assert_eq!(receive(&mut ep, &byte, &here).len(), 1);
    }
    let end = frames(ep.tick(60_000));
    assert_eq!(end.iter().map(|f| (f.0, f.2)).collect::<Vec<_>>(), [(3, 1)]);
}

#[test]
fn all_connections_together_hold_no_more_than_the_unit_can() {
    let large = vec![b'x'; 1_500_000];
    let source = ferrgate_bundle::Source {
        path: "large".into(),
        content_type: "text/plain".into(),
        contents: large,
    };
    let bytes = ferrgate_bundle::build(&[source]).unwrap();
    let here = site(&bytes, true);
    let date = HttpDate::from_unix(0);
    let mut ep = Endpoint::new(Options::default()).with_h2(vec![true], 2, 65_535);
    let ask = |ep: &mut Endpoint, connection| {
        let Message::Opened {
            listener,
            peer,
            tls,
            alpn,
            sni,
            ..
        } = opened(true)
        else {
            unreachable!();
        };
        ep.control(&Message::Opened {
            connection,
            listener,
            peer,
            tls,
            alpn,
            sni,
        });
        let mut wire = preface(Some(0));
        request(&mut wire, 1, "GET", "/large", &[], true);
        let answer = ep.record(connection, Kind::Data, &wire, &here, &date);
        let sent: Vec<u8> = answer.records.into_iter().flat_map(|r| r.2).collect();
        // The frame after the SETTINGS acknowledgement: HEADERS or RST_STREAM.
        sent[9 + 3]
    };
    let given: Vec<u8> = (1..=20)
        .map(|connection| ask(&mut ep, connection))
        .collect();
    assert_eq!(given.iter().filter(|kind| **kind == 1).count(), 8);
    assert_eq!(given.iter().filter(|kind| **kind == 3).count(), 12);
    // One that goes makes room for one.
    ep.record(1, Kind::Reset, &[], &here, &date);
    assert_eq!((ask(&mut ep, 21), ask(&mut ep, 22)), (1, 3));
}
