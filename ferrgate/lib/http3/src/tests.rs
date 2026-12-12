use super::*;
use crate::varint::{Varint, write};

const REQUEST: Section = Section::Request {
    extended_connect: false,
};
const RESPONSE: Section = Section::Response {
    head: false,
    connect: false,
};

fn fields(method: &str, path: &str) -> Vec<Field> {
    vec![
        Field::new(":method", method),
        Field::new(":scheme", "https"),
        Field::new(":authority", "demo.example"),
        Field::new(":path", path),
    ]
}

fn request() -> Vec<Field> {
    fields("GET", "/item?x=3")
}

fn wire(fields: &[Field]) -> Vec<u8> {
    let section = ferrgate_qpack::encode(fields.iter().map(Field::as_ref), 32768).unwrap();
    let mut bytes = vec![1];
    write(section.len() as u64, &mut bytes).unwrap();
    bytes.extend_from_slice(&section);
    bytes
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Transcript {
    headers: Vec<(Metadata, Vec<Field>)>,
    trailers: Option<Vec<Field>>,
    data: Vec<u8>,
    empty: usize,
    settings: Option<Settings>,
    ignored: Vec<u64>,
    goaway: Vec<u64>,
}

impl Transcript {
    fn record(&mut self, event: Event<'_>) {
        match event {
            Event::Headers(meta, fields) => self.headers.push((meta, fields)),
            Event::Trailers(fields) => self.trailers = Some(fields),
            Event::Data([]) => self.empty = self.empty.saturating_add(1),
            Event::Data(bytes) => self.data.extend_from_slice(bytes),
            Event::Settings(s) => self.settings = Some(s),
            Event::GoAway(id) => self.goaway.push(id),
            Event::Ignored(id) => self.ignored.push(id),
        }
    }
}

fn read<'a>(
    mut reader: Reader,
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> (Transcript, Result<(), Error>) {
    let mut log = Transcript::default();
    for chunk in chunks {
        if let Err(e) = reader.feed(chunk, |evt| log.record(evt)) {
            assert_eq!(reader.feed(&[], |_| {}), Err(e));
            break;
        }
    }
    (log, reader.finish())
}

fn splits(bytes: &[u8], outcome: Result<(), Error>) -> Transcript {
    let fresh = || Reader::request(false, 1024);
    let whole = read(fresh(), [bytes]);
    assert_eq!(whole.1, outcome);
    assert_eq!(whole, read(fresh(), bytes.chunks(1)));
    for split in 0..=bytes.len() {
        let (a, b) = bytes.split_at(split);
        assert_eq!(whole, read(fresh(), [a, b]));
    }
    whole.0
}

fn control(bytes: &[u8]) -> Result<Transcript, Error> {
    let mut stream = UniStream::default();
    let mut reg = CriticalStreams::default();
    let mut log = Transcript::default();
    for part in bytes.chunks(1) {
        stream.feed(&mut reg, part, |evt| log.record(evt))?;
    }
    Ok(log)
}

#[test]
fn varint_boundaries_and_longer_than_minimal() {
    for number in [
        0_u64,
        63,
        64,
        16383,
        16384,
        0x3fff_ffff,
        0x4000_0000,
        0x3fff_ffff_ffff_ffff,
    ] {
        let mut out = vec![];
        write(number, &mut out).unwrap();
        let mut v = Varint::default();
        let decoded: Vec<_> = out.iter().filter_map(|&b| v.push(b)).collect();
        assert_eq!(decoded, [number]);
        assert!(!v.pending());
    }
    let mut out = vec![];
    assert_eq!(writer::data_header(1 << 62, &mut out), Err(Error::Frame));
    assert!(out.is_empty());
    let log = control(&[0x40, 0, 0x80, 0, 0, 4, 0xc0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
    assert_eq!(log.settings, Some(Settings::default()));
}

#[test]
fn headers_data_and_trailers_at_every_split() {
    let mut head = fields("POST", "/upload");
    head.push(Field::new("content-length", "6"));
    head.push(Field::new("te", "trailers"));
    let trailers = vec![Field::new("digest", "sha-256=xxx")];
    let mut bytes = vec![0x21, 0];
    writer::headers(REQUEST, &head, Settings::default(), &mut bytes).unwrap();
    bytes.extend_from_slice(b"\0\x03abc\x21\x03xxx\0\0");
    writer::data_header(3, &mut bytes).unwrap();
    bytes.extend_from_slice(b"def");
    writer::headers(
        Section::Trailers,
        &trailers,
        Settings::default(),
        &mut bytes,
    )
    .unwrap();
    bytes.extend_from_slice(&[0x40, 0x41, 0]);
    let log = splits(&bytes, Ok(()));
    assert_eq!(log.data, b"abcdef");
    assert_eq!(log.empty, 1);
    assert_eq!(log.headers[0].0.content_length, Some(6));
    assert_eq!(log.headers[0].1, head);
    assert_eq!(log.trailers, Some(trailers));
    assert_eq!(log.ignored, [33, 33, 65]);
}

#[test]
fn content_length_checked_before_overflow_and_on_fin_or_trailers() {
    let mut head = request();
    head.push(Field::new("content-length", "3"));
    let mut bytes = wire(&head);
    splits(&bytes, Err(Error::Message));
    bytes.extend_from_slice(&[0, 2, 1, 2]);
    splits(&bytes, Err(Error::Message));
    bytes.extend_from_slice(&[1, 2, 0, 0]);
    splits(&bytes, Err(Error::Message));
    let mut bytes = wire(&head);
    bytes.extend_from_slice(&[0, 4, 1, 2, 3, 4]);
    assert!(splits(&bytes, Err(Error::Message)).data.is_empty());
    assert_eq!(
        read(Reader::request(false, 2), [bytes.as_slice()]).1,
        Err(Error::ExcessiveLoad)
    );
}

#[test]
fn reserved_and_misplaced_frames() {
    for kind in [0, 2, 3, 4, 5, 6, 7, 8, 9, 13] {
        splits(&[kind, 0], Err(Error::Unexpected));
    }
    for kind in [0, 1, 2, 4, 5, 6, 8, 9] {
        assert_eq!(control(&[0, 4, 0, kind, 0]), Err(Error::Unexpected));
    }
    let mut bytes = wire(&request());
    bytes.extend_from_slice(&[1, 2, 0, 0]);
    for bad in [0, 1] {
        let mut wire = bytes.clone();
        wire.extend_from_slice(&[bad, 0]);
        splits(&wire, Err(Error::Unexpected));
    }
}

#[test]
fn missing_and_truncated_frames_differ_from_qpack_refusals() {
    splits(&[], Err(Error::Incomplete));
    splits(&[0x21, 0], Err(Error::Incomplete));
    for bytes in [&[0x40][..], &[1], &[1, 0x40], &[1, 4, 0, 0], &[0x21, 1]] {
        splits(bytes, Err(Error::Frame));
    }
    let err = Error::Qpack(ferrgate_qpack::Error::Truncated);
    splits(&[1, 1, 0], Err(err));
    assert_eq!(err.code(), 0x200);
    assert!(!err.stream_only());
    assert!(Error::Message.stream_only());
    assert_eq!(Error::Message.code(), 0x10e);
    splits(&[1, 2, 0, 0], Err(Error::Message));
    splits(
        &[1, 3, 0, 0, 0x10],
        Err(Error::Qpack(ferrgate_qpack::Error::DynamicReference)),
    );
}

#[test]
fn early_length_guards_and_cumulative_extension_budget() {
    for kind in [1, 33] {
        let mut bytes = vec![kind];
        write(0x3fff_ffff_ffff_ffff, &mut bytes).unwrap();
        splits(&bytes, Err(Error::ExcessiveLoad));
    }
    let mut bytes = vec![33];
    write(MAX_SKIPPED, &mut bytes).unwrap();
    bytes.extend_from_slice(&vec![0; 65536]);
    bytes.extend_from_slice(&[34, 1]);
    assert_eq!(
        read(Reader::request(false, 100), bytes.chunks(13)).1,
        Err(Error::ExcessiveLoad)
    );
    let mut bytes = wire(&request());
    writer::data_header(1025, &mut bytes).unwrap();
    splits(&bytes, Err(Error::ExcessiveLoad));
}

#[test]
fn request_pseudo_fields_precede_regular_and_are_unique() {
    let valid = request();
    for at in 0..4 {
        let mut missing = valid.clone();
        missing.remove(at);
        assert_eq!(validate(REQUEST, &missing), Err(Error::Message));
        let mut repeated = valid.clone();
        repeated.push(valid[at].clone());
        assert_eq!(validate(REQUEST, &repeated), Err(Error::Message));
    }
    let mut late = valid;
    late.insert(0, Field::new("x-a", "one"));
    splits(&wire(&late), Err(Error::Message));
    for (name, value) in [
        (":other", "a"),
        (":status", "200"),
        (":protocol", "websocket"),
        ("host", "other.example"),
    ] {
        let mut head = request();
        head.push(Field::new(name, value));
        assert_eq!(validate(REQUEST, &head), Err(Error::Message));
    }
    let mut host = request();
    host.push(Field::new("host", "demo.example"));
    validate(REQUEST, &host).unwrap();
    host.remove(2);
    validate(REQUEST, &host).unwrap();
}

#[test]
fn path_authority_method_and_protocol() {
    for path in ["", "*", "x", "/a/..", "/a#x", "/x?abc def", "/%2f"] {
        assert_eq!(
            validate(REQUEST, &fields("GET", path)),
            Err(Error::Message),
            "{path}"
        );
    }
    validate(REQUEST, &fields("OPTIONS", "*")).unwrap();
    for (index, bad) in [(0, "GE T"), (1, "ftp"), (2, "user@demo.example"), (2, "")] {
        let mut head = request();
        head[index].value = bad.as_bytes().to_vec();
        assert_eq!(validate(REQUEST, &head), Err(Error::Message));
    }
    let mut tunnel = fields("CONNECT", "/chat");
    assert_eq!(validate(REQUEST, &tunnel), Err(Error::Message));
    tunnel.push(Field::new(":protocol", "websocket"));
    assert_eq!(validate(REQUEST, &tunnel), Err(Error::Message));
    assert!(
        validate(
            Section::Request {
                extended_connect: true
            },
            &tunnel
        )
        .unwrap()
        .tunnel
    );
    let simple = [
        Field::new(":method", "CONNECT"),
        Field::new(":authority", "demo.example:443"),
    ];
    assert!(validate(REQUEST, &simple).unwrap().tunnel);
    let mut bytes = wire(&simple);
    bytes.extend_from_slice(&[1, 2, 0, 0]);
    splits(&bytes, Err(Error::Unexpected));
}

#[test]
fn reject_forbidden_names_values_and_lengths() {
    for (name, value) in [
        ("Connection", "close"),
        ("connection", "close"),
        ("keep-alive", "x"),
        ("proxy-connection", "x"),
        ("transfer-encoding", "chunked"),
        ("upgrade", "h2c"),
        ("te", "gzip"),
        ("x_A", "x"),
        ("x.y", "x"),
        ("A", "b"),
        ("", "b"),
        ("x", "\r"),
        ("x", "1\n2"),
        ("x", "\0"),
        ("x", "\tbad"),
        ("x", "bad "),
        ("content-length", "1, 1"),
        ("content-length", "-1"),
        ("content-length", "18446744073709551616"),
    ] {
        let mut head = request();
        head.push(Field::new(name, value));
        assert_eq!(
            validate(REQUEST, &head),
            Err(Error::Message),
            "{name} {value:?}"
        );
    }
    let mut head = request();
    head.push(Field::new("content-length", "1"));
    head.push(Field::new("content-length", "1"));
    assert_eq!(validate(REQUEST, &head), Err(Error::Message));
    for name in [":status", "host", "te", "content-length", "authorization"] {
        assert_eq!(
            validate(Section::Trailers, &[Field::new(name, "x")]),
            Err(Error::Message)
        );
    }
}

#[test]
fn settings_must_be_first_and_unique_even_unknown() {
    assert_eq!(control(&[0, 33, 0]), Err(Error::MissingSettings));
    assert_eq!(control(&[0, 4, 0, 4, 0]), Err(Error::Unexpected));
    assert_eq!(control(&[0, 4, 4, 33, 1, 33, 2]), Err(Error::Settings));
    for id in 2..=5 {
        assert_eq!(control(&[0, 4, 2, id, 0]), Err(Error::Settings));
    }
    for id in [8, 0x33] {
        assert_eq!(control(&[0, 4, 2, id, 2]), Err(Error::Settings));
    }
    assert_eq!(control(&[0, 4, 1, 1]), Err(Error::Frame));
    assert_eq!(control(&[0, 4, 2, 1, 0x40]), Err(Error::Frame));
    let settings = control(&writer::server_control())
        .unwrap()
        .settings
        .unwrap();
    assert_eq!(settings.max_field_section_size, Some(32768));
    assert_eq!(settings.qpack_capacity, 0);
    assert_eq!(settings.blocked_streams, 0);
    let other = control(&[0, 4, 12, 33, 2, 1, 2, 7, 1, 6, 4, 8, 1, 0x33, 1])
        .unwrap()
        .settings
        .unwrap();
    assert_eq!(other.send_limit(), 4);
    assert!(other.datagram && other.extended_connect);
    let mut out = vec![0xaa];
    assert_eq!(
        writer::headers(REQUEST, &request(), other, &mut out),
        Err(Error::ExcessiveLoad)
    );
    assert_eq!(out, [0xaa]);
}

#[test]
fn settings_count_and_payload_bounds() {
    let mut pairs = Vec::new();
    for id in 100..165 {
        write(id, &mut pairs).unwrap();
        write(0, &mut pairs).unwrap();
    }
    let mut bytes = vec![0, 4];
    write(pairs.len() as u64, &mut bytes).unwrap();
    bytes.extend_from_slice(&pairs);
    assert_eq!(control(&bytes), Err(Error::ExcessiveLoad));
    assert_eq!(control(&[0, 4, 0x44, 1]), Err(Error::ExcessiveLoad));
}

#[test]
fn goaway_nonincreasing_and_push_disabled() {
    assert_eq!(
        control(&[0, 4, 0, 7, 1, 3, 7, 1, 2]).unwrap().goaway,
        [3, 2]
    );
    assert_eq!(control(&[0, 4, 0, 7, 1, 1, 7, 1, 2]), Err(Error::Id));
    assert_eq!(control(&[0, 4, 0, 7, 2, 1, 2]), Err(Error::Frame));
    assert_eq!(control(&[0, 4, 0, 7, 1, 0x40]), Err(Error::Frame));
    assert_eq!(control(&[0, 4, 0, 13, 1, 2, 13, 1, 1]), Err(Error::Id));
    assert_eq!(control(&[0, 4, 0, 13, 1, 1, 3, 1, 1]), Err(Error::Id));
    let mut out = vec![];
    assert_eq!(writer::goaway(1, &mut out), Err(Error::Id));
    writer::goaway(64, &mut out).unwrap();
    assert_eq!(out, [7, 2, 0x40, 64]);
}

#[test]
fn critical_stream_registry_and_unknown_streams() {
    let mut reg = CriticalStreams::default();
    for kind in [0, 2, 3] {
        let mut stream = UniStream::default();
        stream.feed(&mut reg, &[kind], |_| {}).unwrap();
        let mut duplicate = UniStream::default();
        assert_eq!(
            duplicate.feed(&mut reg, &[0x40, kind], |_| {}),
            Err(Error::StreamCreation)
        );
        assert_eq!(stream.finish(), Err(Error::CriticalClosed));
    }
    for bytes in [&[][..], &[0x40], &[33, 0, 1, 4, 2], &[0x40, 0x40, 7, 0]] {
        let mut stream = UniStream::default();
        stream.feed(&mut reg, bytes, |_| {}).unwrap();
        stream.finish().unwrap();
    }
    assert_eq!(control(&[1]), Err(Error::StreamCreation));
    assert_eq!(control(&[2, 0x20]).unwrap_err().code(), 0x201);
    assert_eq!(control(&[3, 0x80]).unwrap_err().code(), 0x202);
    control(&[3, 0x40, 0x7f, 0x80, 1]).unwrap();
}

#[test]
fn response_status_interim_and_body_semantics() {
    for code in ["99", "010", "101", "60X", "600"] {
        assert_eq!(
            validate(RESPONSE, &[Field::new(":status", code)]),
            Err(Error::Message)
        );
    }
    let mut bytes = wire(&[Field::new(":status", "103")]);
    assert_eq!(
        read(Reader::response(false, false, 100), bytes.chunks(1)).1,
        Err(Error::Message)
    );
    bytes.extend_from_slice(&wire(&[
        Field::new(":status", "200"),
        Field::new("content-length", "3"),
    ]));
    bytes.extend_from_slice(b"\0\x03abc");
    let (log, verdict) = read(Reader::response(false, false, 100), bytes.chunks(1));
    assert_eq!(verdict, Ok(()));
    assert_eq!(log.headers.len(), 2);
    assert_eq!(log.data, b"abc");
    assert_eq!(
        read(Reader::response(true, false, 100), bytes.chunks(1)).1,
        Err(Error::Message)
    );
    for (status, head) in [("304", false), ("200", true)] {
        let bytes = wire(&[
            Field::new(":status", status),
            Field::new("content-length", "9999"),
        ]);
        assert_eq!(
            read(Reader::response(head, false, 1), bytes.chunks(1)).1,
            Ok(())
        );
    }
    for status in ["100", "103", "204"] {
        let bytes = wire(&[
            Field::new(":status", status),
            Field::new("content-length", "0"),
        ]);
        assert_eq!(
            read(Reader::response(false, false, 1), bytes.chunks(1)).1,
            Err(Error::Message)
        );
    }
    let interim = wire(&[Field::new(":status", "103")]).repeat(17);
    assert_eq!(
        read(Reader::response(false, false, 100), interim.chunks(1)).1,
        Err(Error::ExcessiveLoad)
    );
}
