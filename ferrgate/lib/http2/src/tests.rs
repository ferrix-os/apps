//! The rules of RFC 9113 §3.4, §4 and §6 and of `docs/PROTOCOLS.md` §3.3-
//! §3.4, one test each or near it, and the properties of [`crate::check`]
//! over a corpus cut every way.

#![allow(
    clippy::arithmetic_side_effects,
    reason = "test fixtures: small known numbers"
)]

use crate::budget::{Budget, Budgets, Kind, Meter};
use crate::check::{Item, chunking_holds, client, cut, frame, transcript};
use crate::error::{H2Error, Reason, Scope};
use crate::frame::{ErrorCode, GoAwayDebug, Priority, Settings, StreamId, setting};
use crate::limits::Limits;
use crate::reader::{Event, FrameReader, PREFACE};
use crate::writer::{FrameWriter, WriteError};

const DATA: u8 = 0x0;
const HEADERS: u8 = 0x1;
const PRIORITY: u8 = 0x2;
const RST_STREAM: u8 = 0x3;
const SETTINGS: u8 = 0x4;
const PUSH_PROMISE: u8 = 0x5;
const PING: u8 = 0x6;
const GOAWAY: u8 = 0x7;
const WINDOW_UPDATE: u8 = 0x8;
const CONTINUATION: u8 = 0x9;

const END_STREAM: u8 = 0x1;
const ACK: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIO: u8 = 0x20;

fn sid(id: u32) -> StreamId {
    StreamId::new(id).unwrap()
}

/// What `frames` after the preface and the empty SETTINGS give, those two
/// items dropped.
fn run(frames: &[u8]) -> Vec<Item> {
    run_with(&Limits::DEFAULT, frames)
}

fn run_with(limits: &Limits, frames: &[u8]) -> Vec<Item> {
    let mut items = transcript(limits, [client(frames).as_slice()]);
    assert_eq!(
        items.get(..2),
        Some(&[Item::Preface, Item::Settings(Settings::default())][..])
    );
    items.drain(..2);
    items
}

/// The connection error `frames` end in.
fn conn_error(frames: &[u8]) -> H2Error {
    conn_error_with(&Limits::DEFAULT, frames)
}

fn conn_error_with(limits: &Limits, frames: &[u8]) -> H2Error {
    let items = run_with(limits, frames);
    match items.last() {
        Some(Item::Error(error)) => {
            assert_eq!(error.scope, Scope::Connection);
            *error
        }
        other => panic!("no connection error: {other:?} in {items:?}"),
    }
}

fn expect_conn(frames: &[u8], code: ErrorCode, reason: Reason) {
    assert_eq!(
        conn_error(frames),
        H2Error::connection(code, reason),
        "{frames:?}"
    );
}

fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

// ---- The preface (§3.4) ----

#[test]
fn the_preface_then_settings_is_read() {
    let items = transcript(&Limits::DEFAULT, [client(&[]).as_slice()]);
    assert_eq!(
        items,
        vec![Item::Preface, Item::Settings(Settings::default())]
    );
}

#[test]
fn a_partial_preface_needs_more() {
    let mut reader = FrameReader::new(Limits::DEFAULT);
    assert_eq!(reader.advance(&PREFACE[..10]), (10, Event::NeedMore));
    assert_eq!(reader.advance(&PREFACE[10..]), (14, Event::Preface));
}

#[test]
fn anything_but_the_preface_is_a_protocol_error() {
    for input in [
        &b"GET / HTTP/1.1\r\n"[..],
        b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\r",
        b"PRI * HTTP/1.1",
        b"x",
    ] {
        let items = transcript(&Limits::DEFAULT, [input]);
        assert_eq!(
            items,
            vec![Item::Error(H2Error::connection(
                ErrorCode::PROTOCOL_ERROR,
                Reason::BadPreface
            ))],
            "{input:?}"
        );
    }
    // A one-byte mismatch is caught at its byte.
    let mut wrong = PREFACE.to_vec();
    wrong[23] = b'X';
    let mut reader = FrameReader::new(Limits::DEFAULT);
    assert_eq!(reader.advance(&wrong[..23]).1, Event::NeedMore);
    assert!(matches!(reader.advance(&wrong[23..]).1, Event::Error(_)));
}

#[test]
fn the_preface_must_be_followed_by_settings() {
    let mut input = PREFACE.to_vec();
    input.extend(frame(PING, 0, 0, &[0; 8]));
    let items = transcript(&Limits::DEFAULT, [input.as_slice()]);
    assert_eq!(
        items.last(),
        Some(&Item::Error(H2Error::connection(
            ErrorCode::PROTOCOL_ERROR,
            Reason::PrefaceNotSettings
        )))
    );
    let mut input = PREFACE.to_vec();
    input.extend(frame(SETTINGS, ACK, 0, &[]));
    let items = transcript(&Limits::DEFAULT, [input.as_slice()]);
    assert_eq!(
        items.last(),
        Some(&Item::Error(H2Error::connection(
            ErrorCode::PROTOCOL_ERROR,
            Reason::PrefaceNotSettings
        )))
    );
}

#[test]
fn an_error_is_said_again_and_nothing_more_is_read() {
    let mut reader = FrameReader::new(Limits::DEFAULT);
    let (_, first) = reader.advance(b"nope");
    let Event::Error(error) = first else {
        panic!("{first:?}")
    };
    assert_eq!(reader.advance(PREFACE), (0, Event::Error(error)));
    assert_eq!(reader.error(), Some(error));
}

// ---- Frame size (§4.2) ----

#[test]
fn a_frame_longer_than_max_frame_size_is_refused_from_its_header() {
    // Only the 9-byte header is given: the verdict needs no payload.
    let mut header = frame(DATA, 0, 1, &[]);
    header[0] = 0x00;
    header[1] = 0x40;
    header[2] = 0x01; // 16,385
    let input = client(&header);
    let mut reader = FrameReader::new(Limits::DEFAULT);
    let mut rest = input.as_slice();
    let mut last = Event::NeedMore;
    while !rest.is_empty() {
        let (taken, event) = reader.advance(rest);
        rest = &rest[taken..];
        if matches!(event, Event::Error(_)) {
            last = event;
            break;
        }
    }
    assert_eq!(
        last,
        Event::Error(H2Error::connection(
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameTooLarge
        ))
    );
    // Every type, unknown ones included.
    for kind in [DATA, HEADERS, SETTINGS, PING, CONTINUATION, 0x42] {
        let payload = vec![0; 16_385];
        expect_conn(
            &frame(kind, 0, 1, &payload),
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameTooLarge,
        );
    }
}

#[test]
fn a_frame_of_exactly_max_frame_size_is_read() {
    let payload = vec![7; 16_384];
    let items = run(&frame(DATA, END_STREAM, 1, &payload));
    assert_eq!(
        items,
        vec![
            Item::DataStart {
                stream: sid(1),
                flow_len: 16_384,
                data_len: 16_384,
                end_stream: true
            },
            Item::Data(sid(1), payload),
            Item::DataEnd(sid(1), true),
        ]
    );
}

#[test]
fn a_larger_max_frame_size_takes_larger_frames() {
    let limits = Limits {
        max_frame_size: 20_000,
        ..Limits::DEFAULT
    };
    let payload = vec![1; 20_000];
    let items = run_with(&limits, &frame(DATA, 0, 3, &payload));
    assert_eq!(items.len(), 3);
    let error = conn_error_with(&limits, &frame(DATA, 0, 3, &[0; 20_001]));
    assert_eq!(error.reason, Reason::FrameTooLarge);
}

#[test]
fn the_reserved_bit_of_the_stream_id_is_ignored() {
    let items = run(&frame(DATA, 0, 0x8000_0005, b"x"));
    assert_eq!(
        items[0],
        Item::DataStart {
            stream: sid(5),
            flow_len: 1,
            data_len: 1,
            end_stream: false
        }
    );
}

// ---- DATA (§6.1) ----

#[test]
fn data_is_read() {
    let items = run(&concat(&[
        frame(DATA, 0, 1, b"hello"),
        frame(DATA, END_STREAM, 1, b""),
    ]));
    assert_eq!(
        items,
        vec![
            Item::DataStart {
                stream: sid(1),
                flow_len: 5,
                data_len: 5,
                end_stream: false
            },
            Item::Data(sid(1), b"hello".to_vec()),
            Item::DataEnd(sid(1), false),
            Item::DataStart {
                stream: sid(1),
                flow_len: 0,
                data_len: 0,
                end_stream: true
            },
            Item::DataEnd(sid(1), true),
        ]
    );
}

#[test]
fn padded_data_counts_its_padding_for_flow_control() {
    // Pad length 3, "abc", 3 zero bytes: 7 bytes of payload.
    let items = run(&frame(DATA, PADDED | END_STREAM, 1, b"\x03abc\0\0\0"));
    assert_eq!(
        items,
        vec![
            Item::DataStart {
                stream: sid(1),
                flow_len: 7,
                data_len: 3,
                end_stream: true
            },
            Item::Data(sid(1), b"abc".to_vec()),
            Item::DataEnd(sid(1), true),
        ]
    );
    // All padding, no data.
    let items = run(&frame(DATA, PADDED, 1, b"\x02\0\0"));
    assert_eq!(
        items[0],
        Item::DataStart {
            stream: sid(1),
            flow_len: 3,
            data_len: 0,
            end_stream: false
        }
    );
    // A zero pad length.
    let items = run(&frame(DATA, PADDED, 1, b"\x00ab"));
    assert_eq!(items[1], Item::Data(sid(1), b"ab".to_vec()));
}

#[test]
fn data_padding_as_long_as_the_payload_is_a_protocol_error() {
    expect_conn(
        &frame(DATA, PADDED, 1, b"\x04ab\0"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::BadPadding,
    );
    // One less fits: all padding, no data.
    assert_eq!(run(&frame(DATA, PADDED, 1, b"\x03\0\0\0")).len(), 2);
    expect_conn(
        &frame(DATA, PADDED, 1, b"\x01"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::BadPadding,
    );
    expect_conn(
        &frame(DATA, PADDED, 1, b"\xffabc"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::BadPadding,
    );
}

#[test]
fn padded_data_without_a_pad_length_is_a_frame_size_error() {
    expect_conn(
        &frame(DATA, PADDED, 1, b""),
        ErrorCode::FRAME_SIZE_ERROR,
        Reason::FrameSize,
    );
}

#[test]
fn nonzero_padding_is_a_protocol_error() {
    expect_conn(
        &frame(DATA, PADDED, 1, b"\x02a\0\x01"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::PaddingNotZero,
    );
    expect_conn(
        &frame(HEADERS, PADDED | END_HEADERS, 1, b"\x01a\x07"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::PaddingNotZero,
    );
}

#[test]
fn data_on_stream_zero_is_a_protocol_error() {
    expect_conn(
        &frame(DATA, 0, 0, b"x"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamZero,
    );
}

// ---- HEADERS and CONTINUATION (§6.2, §6.10, §4.3) ----

#[test]
fn a_header_block_in_one_frame_is_read() {
    let items = run(&frame(HEADERS, END_HEADERS | END_STREAM, 1, b"\x82\x86"));
    assert_eq!(
        items,
        vec![
            Item::HeadersStart {
                stream: sid(1),
                end_stream: true,
                priority: None,
                fragment_len: 2
            },
            Item::Fragment(sid(1), b"\x82\x86".to_vec()),
            Item::HeadersEnd(sid(1), true),
        ]
    );
}

#[test]
fn a_header_block_with_continuations_is_yielded_as_it_arrives() {
    let items = run(&concat(&[
        frame(HEADERS, END_STREAM, 3, b"ab"),
        frame(CONTINUATION, 0, 3, b"cd"),
        frame(CONTINUATION, END_HEADERS, 3, b"e"),
    ]));
    assert_eq!(
        items,
        vec![
            Item::HeadersStart {
                stream: sid(3),
                end_stream: true,
                priority: None,
                fragment_len: 2
            },
            Item::Fragment(sid(3), b"ab".to_vec()),
            Item::Continuation(sid(3), 2),
            Item::Fragment(sid(3), b"cd".to_vec()),
            Item::Continuation(sid(3), 1),
            Item::Fragment(sid(3), b"e".to_vec()),
            Item::HeadersEnd(sid(3), true),
        ]
    );
}

#[test]
fn a_fragment_is_yielded_before_its_frame_is_complete() {
    let input = client(&frame(HEADERS, END_HEADERS, 1, b"abcdef"));
    let mut reader = FrameReader::new(Limits::DEFAULT);
    let cut_at = input.len() - 3;
    let mut rest = &input[..cut_at];
    let mut fragments = Vec::new();
    loop {
        let (taken, event) = reader.advance(rest);
        rest = &rest[taken..];
        match event {
            Event::NeedMore => break,
            Event::HeaderFragment { fragment, .. } => fragments.push(fragment.to_vec()),
            _ => {}
        }
    }
    assert_eq!(fragments, vec![b"abc".to_vec()]);
    assert!(reader.in_header_block());
}

#[test]
fn headers_with_priority_and_padding_are_read() {
    // Pad 2, exclusive dependency on 7, weight 15, "hb", padding.
    let payload = b"\x02\x80\x00\x00\x07\x0fhb\0\0";
    let items = run(&frame(HEADERS, PADDED | PRIO | END_HEADERS, 1, payload));
    assert_eq!(
        items,
        vec![
            Item::HeadersStart {
                stream: sid(1),
                end_stream: false,
                priority: Some(Priority {
                    exclusive: true,
                    dependency: sid(7),
                    weight: 15
                }),
                fragment_len: 2
            },
            Item::Fragment(sid(1), b"hb".to_vec()),
            Item::HeadersEnd(sid(1), false),
        ]
    );
    let items = run(&frame(
        HEADERS,
        PRIO | END_HEADERS,
        1,
        b"\x00\x00\x00\x03\x00x",
    ));
    assert_eq!(
        items[0],
        Item::HeadersStart {
            stream: sid(1),
            end_stream: false,
            priority: Some(Priority {
                exclusive: false,
                dependency: sid(3),
                weight: 0
            }),
            fragment_len: 1
        }
    );
}

#[test]
fn bad_headers_padding_and_priority_lengths_are_refused() {
    expect_conn(
        &frame(HEADERS, PADDED | END_HEADERS, 1, b"\x05ab"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::BadPadding,
    );
    expect_conn(
        &frame(HEADERS, PADDED | END_HEADERS, 1, b""),
        ErrorCode::FRAME_SIZE_ERROR,
        Reason::FrameSize,
    );
    expect_conn(
        &frame(HEADERS, PRIO | END_HEADERS, 1, b"\0\0\0"),
        ErrorCode::FRAME_SIZE_ERROR,
        Reason::FrameSize,
    );
    // The priority fields do not fit before the padding.
    expect_conn(
        &frame(HEADERS, PADDED | PRIO | END_HEADERS, 1, b"\x02\0\0\0\0\0"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::BadPadding,
    );
}

#[test]
fn headers_on_stream_zero_is_a_protocol_error() {
    expect_conn(
        &frame(HEADERS, END_HEADERS, 0, b"x"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamZero,
    );
}

#[test]
fn another_frame_inside_a_header_block_is_a_protocol_error() {
    for interloper in [
        frame(DATA, 0, 1, b"x"),
        frame(PING, 0, 0, &[0; 8]),
        frame(PRIORITY, 0, 1, &[0, 0, 0, 3, 1]),
        frame(SETTINGS, 0, 0, &[]),
        frame(HEADERS, END_HEADERS, 3, b"x"),
        frame(0x42, 0, 0, b"ext"),
    ] {
        expect_conn(
            &concat(&[frame(HEADERS, 0, 1, b"a"), interloper]),
            ErrorCode::PROTOCOL_ERROR,
            Reason::HeaderBlockInterrupted,
        );
    }
}

#[test]
fn continuation_on_another_stream_is_a_protocol_error() {
    expect_conn(
        &concat(&[
            frame(HEADERS, 0, 1, b"a"),
            frame(CONTINUATION, END_HEADERS, 3, b"b"),
        ]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::ContinuationStream,
    );
    expect_conn(
        &concat(&[
            frame(HEADERS, 0, 1, b"a"),
            frame(CONTINUATION, END_HEADERS, 0, b"b"),
        ]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::ContinuationStream,
    );
}

#[test]
fn continuation_without_a_block_is_a_protocol_error() {
    expect_conn(
        &frame(CONTINUATION, END_HEADERS, 1, b"x"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::UnexpectedContinuation,
    );
    expect_conn(
        &concat(&[
            frame(HEADERS, END_HEADERS, 1, b"a"),
            frame(CONTINUATION, END_HEADERS, 1, b"b"),
        ]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::UnexpectedContinuation,
    );
    expect_conn(
        &frame(CONTINUATION, END_HEADERS, 0, b"x"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamZero,
    );
}

#[test]
fn more_continuations_than_the_limit_is_a_flood() {
    let mut frames = vec![frame(HEADERS, 0, 1, b"a")];
    for _ in 0..8 {
        frames.push(frame(CONTINUATION, 0, 1, b"b"));
    }
    // Eight are allowed: the eighth may end the block.
    let mut ok = frames.clone();
    ok.push(frame(CONTINUATION, END_HEADERS, 1, b"c"));
    ok.remove(8);
    let items = run(&concat(&ok));
    assert_eq!(items.last(), Some(&Item::HeadersEnd(sid(1), false)));
    // The ninth is refused, whether or not it ends the block.
    frames.push(frame(CONTINUATION, END_HEADERS, 1, b"c"));
    expect_conn(
        &concat(&frames),
        ErrorCode::ENHANCE_YOUR_CALM,
        Reason::ContinuationFlood,
    );
}

#[test]
fn empty_continuations_are_still_counted() {
    let mut frames = vec![frame(HEADERS, 0, 1, b"")];
    for _ in 0..9 {
        frames.push(frame(CONTINUATION, 0, 1, b""));
    }
    expect_conn(
        &concat(&frames),
        ErrorCode::ENHANCE_YOUR_CALM,
        Reason::ContinuationFlood,
    );
}

#[test]
fn the_header_block_is_counted_at_each_frame_header() {
    let limits = Limits {
        max_header_block: 100,
        ..Limits::DEFAULT
    };
    // 60 + 40 fits exactly.
    let ok = concat(&[
        frame(HEADERS, 0, 1, &[1; 60]),
        frame(CONTINUATION, END_HEADERS, 1, &[2; 40]),
    ]);
    let items = run_with(&limits, &ok);
    assert_eq!(items.last(), Some(&Item::HeadersEnd(sid(1), false)));
    // One more byte is refused at the CONTINUATION's header: its payload is
    // not given, and the verdict does not wait for it.
    let mut over = concat(&[
        frame(HEADERS, 0, 1, &[1; 60]),
        frame(CONTINUATION, END_HEADERS, 1, &[2; 41]),
    ]);
    over.truncate(over.len() - 41);
    assert_eq!(
        conn_error_with(&limits, &over),
        H2Error::connection(ErrorCode::ENHANCE_YOUR_CALM, Reason::HeaderBlockTooLarge)
    );
    // A HEADERS alone over the limit, padded or not.
    assert_eq!(
        conn_error_with(&limits, &frame(HEADERS, END_HEADERS, 1, &[0; 101])).reason,
        Reason::HeaderBlockTooLarge
    );
    let mut padded = vec![10u8];
    padded.extend([0; 101]);
    padded.extend([0; 10]);
    assert_eq!(
        conn_error_with(&limits, &frame(HEADERS, PADDED | END_HEADERS, 1, &padded)).reason,
        Reason::HeaderBlockTooLarge
    );
    // Padding does not count: 100 bytes of block with 20 of padding fits.
    let mut padded = vec![20u8];
    padded.extend([0; 100]);
    padded.extend([0; 20]);
    let items = run_with(&limits, &frame(HEADERS, PADDED | END_HEADERS, 1, &padded));
    assert_eq!(items.last(), Some(&Item::HeadersEnd(sid(1), false)));
}

#[test]
fn the_default_header_block_limit_is_32_kib() {
    // Two full 16 KiB frames make 32 KiB; one byte more is refused.
    let ok = concat(&[
        frame(HEADERS, 0, 1, &[0; 16_384]),
        frame(CONTINUATION, END_HEADERS, 1, &[0; 16_384]),
    ]);
    assert_eq!(run(&ok).last(), Some(&Item::HeadersEnd(sid(1), false)));
    let over = concat(&[
        frame(HEADERS, 0, 1, &[0; 16_384]),
        frame(CONTINUATION, 0, 1, &[0; 16_384]),
        frame(CONTINUATION, END_HEADERS, 1, &[0; 1]),
    ]);
    assert_eq!(conn_error(&over).reason, Reason::HeaderBlockTooLarge);
}

#[test]
fn after_a_block_ends_other_frames_may_come() {
    let items = run(&concat(&[
        frame(HEADERS, 0, 1, b"a"),
        frame(CONTINUATION, END_HEADERS, 1, b"b"),
        frame(PING, 0, 0, b"12345678"),
    ]));
    assert_eq!(items.last(), Some(&Item::Ping(*b"12345678")));
}

// ---- PRIORITY (§6.3) ----

#[test]
fn priority_is_read() {
    let items = run(&frame(PRIORITY, 0, 5, &[0x80, 0, 0, 1, 255]));
    assert_eq!(
        items,
        vec![Item::Priority(
            sid(5),
            Priority {
                exclusive: true,
                dependency: sid(1),
                weight: 255
            }
        )]
    );
    // On its own stream: RFC 9113 no longer makes that an error.
    let items = run(&frame(PRIORITY, 0, 5, &[0, 0, 0, 5, 0]));
    assert!(matches!(items[0], Item::Priority(..)));
}

#[test]
fn priority_of_a_wrong_length_is_a_stream_error_and_reading_goes_on() {
    let items = run(&concat(&[
        frame(PRIORITY, 0, 5, &[0, 0, 0, 1]),
        frame(PRIORITY, 0, 7, &[0, 0, 0, 1, 2, 3]),
        frame(PING, 0, 0, b"abcdefgh"),
    ]));
    assert_eq!(
        items,
        vec![
            Item::StreamError(H2Error::stream(
                ErrorCode::FRAME_SIZE_ERROR,
                sid(5),
                Reason::FrameSize
            )),
            Item::StreamError(H2Error::stream(
                ErrorCode::FRAME_SIZE_ERROR,
                sid(7),
                Reason::FrameSize
            )),
            Item::Ping(*b"abcdefgh"),
        ]
    );
}

#[test]
fn priority_on_stream_zero_is_a_protocol_error() {
    expect_conn(
        &frame(PRIORITY, 0, 0, &[0, 0, 0, 1, 2]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamZero,
    );
}

// ---- RST_STREAM (§6.4) ----

#[test]
fn rst_stream_is_read() {
    let items = run(&frame(RST_STREAM, 0, 3, &[0, 0, 0, 8]));
    assert_eq!(items, vec![Item::RstStream(sid(3), ErrorCode::CANCEL)]);
    // An unknown code is carried, not refused (§7).
    let items = run(&frame(RST_STREAM, 0, 3, &[0, 0, 1, 0]));
    assert_eq!(items, vec![Item::RstStream(sid(3), ErrorCode(256))]);
}

#[test]
fn bad_rst_streams_are_refused() {
    expect_conn(
        &frame(RST_STREAM, 0, 0, &[0, 0, 0, 8]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamZero,
    );
    for len in [0, 3, 5, 8] {
        expect_conn(
            &frame(RST_STREAM, 0, 1, &vec![0; len]),
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameSize,
        );
    }
}

// ---- SETTINGS (§6.5) ----

fn entry(id: u16, value: u32) -> Vec<u8> {
    let mut out = id.to_be_bytes().to_vec();
    out.extend(value.to_be_bytes());
    out
}

#[test]
fn settings_are_read_the_last_value_winning_and_unknown_ids_ignored() {
    let payload = concat(&[
        entry(setting::HEADER_TABLE_SIZE, 0),
        entry(setting::ENABLE_PUSH, 0),
        entry(setting::MAX_CONCURRENT_STREAMS, 7),
        entry(setting::INITIAL_WINDOW_SIZE, 0x7fff_ffff),
        entry(setting::MAX_FRAME_SIZE, 16_777_215),
        entry(setting::MAX_HEADER_LIST_SIZE, 1000),
        entry(setting::ENABLE_CONNECT_PROTOCOL, 1),
        entry(0x99, 12345),
        entry(setting::MAX_CONCURRENT_STREAMS, 9),
    ]);
    let items = run(&frame(SETTINGS, 0, 0, &payload));
    assert_eq!(
        items,
        vec![Item::Settings(Settings {
            header_table_size: Some(0),
            enable_push: Some(false),
            max_concurrent_streams: Some(9),
            initial_window_size: Some(0x7fff_ffff),
            max_frame_size: Some(16_777_215),
            max_header_list_size: Some(1000),
            enable_connect_protocol: Some(true),
        })]
    );
}

#[test]
fn a_second_settings_starts_afresh() {
    let items = run(&concat(&[
        frame(SETTINGS, 0, 0, &entry(setting::MAX_CONCURRENT_STREAMS, 7)),
        frame(SETTINGS, 0, 0, &entry(setting::HEADER_TABLE_SIZE, 1)),
    ]));
    assert_eq!(
        items[1],
        Item::Settings(Settings {
            header_table_size: Some(1),
            ..Settings::default()
        })
    );
}

#[test]
fn settings_ack_is_read() {
    assert_eq!(run(&frame(SETTINGS, ACK, 0, &[])), vec![Item::SettingsAck]);
}

#[test]
fn bad_settings_frames_are_refused() {
    expect_conn(
        &frame(SETTINGS, 0, 1, &[]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamNotZero,
    );
    expect_conn(
        &frame(SETTINGS, ACK, 0, &entry(1, 1)),
        ErrorCode::FRAME_SIZE_ERROR,
        Reason::FrameSize,
    );
    for len in [1, 5, 7, 13] {
        expect_conn(
            &frame(SETTINGS, 0, 0, &vec![0; len]),
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameSize,
        );
    }
}

#[test]
fn setting_values_out_of_range_are_refused() {
    for (id, value, code) in [
        (setting::ENABLE_PUSH, 2, ErrorCode::PROTOCOL_ERROR),
        (
            setting::INITIAL_WINDOW_SIZE,
            0x8000_0000,
            ErrorCode::FLOW_CONTROL_ERROR,
        ),
        (setting::MAX_FRAME_SIZE, 16_383, ErrorCode::PROTOCOL_ERROR),
        (
            setting::MAX_FRAME_SIZE,
            16_777_216,
            ErrorCode::PROTOCOL_ERROR,
        ),
        (
            setting::ENABLE_CONNECT_PROTOCOL,
            2,
            ErrorCode::PROTOCOL_ERROR,
        ),
    ] {
        expect_conn(
            &frame(SETTINGS, 0, 0, &entry(id, value)),
            code,
            Reason::BadSetting,
        );
    }
    // A client may send ENABLE_PUSH = 1; only a server may not (§6.5.2).
    let items = run(&frame(SETTINGS, 0, 0, &entry(setting::ENABLE_PUSH, 1)));
    assert_eq!(
        items,
        vec![Item::Settings(Settings {
            enable_push: Some(true),
            ..Settings::default()
        })]
    );
}

// ---- PUSH_PROMISE (§6.6, §8.4) ----

#[test]
fn push_promise_from_a_client_is_a_protocol_error() {
    expect_conn(
        &frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2, 0x82]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::PushPromise,
    );
}

// ---- PING (§6.7) ----

#[test]
fn ping_and_its_ack_are_read() {
    let items = run(&concat(&[
        frame(PING, 0, 0, b"12345678"),
        frame(PING, ACK, 0, b"abcdefgh"),
    ]));
    assert_eq!(
        items,
        vec![Item::Ping(*b"12345678"), Item::PingAck(*b"abcdefgh")]
    );
}

#[test]
fn bad_pings_are_refused() {
    expect_conn(
        &frame(PING, 0, 1, b"12345678"),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamNotZero,
    );
    for len in [0, 7, 9, 16] {
        expect_conn(
            &frame(PING, 0, 0, &vec![0; len]),
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameSize,
        );
    }
}

// ---- GOAWAY (§6.8) ----

#[test]
fn goaway_is_read_its_debug_data_kept_up_to_a_bound() {
    let mut payload = vec![0x80, 0, 0, 9, 0, 0, 0, 0xb];
    payload.extend(b"calm down");
    let items = run(&frame(GOAWAY, 0, 0, &payload));
    let Item::GoAway(last, code, debug) = &items[0] else {
        panic!("{items:?}")
    };
    assert_eq!((*last, *code), (sid(9), ErrorCode::ENHANCE_YOUR_CALM));
    assert_eq!(debug.kept(), b"calm down");
    assert_eq!(debug.len, 9);

    let mut payload = vec![0, 0, 0, 1, 0, 0, 0, 0];
    payload.extend([b'z'; 1000]);
    let items = run(&concat(&[
        frame(GOAWAY, 0, 0, &payload),
        frame(PING, 0, 0, b"after!!!"),
    ]));
    let Item::GoAway(_, code, debug) = &items[0] else {
        panic!("{items:?}")
    };
    assert_eq!(*code, ErrorCode::NO_ERROR);
    assert_eq!(debug.kept(), &[b'z'; GoAwayDebug::KEPT][..]);
    assert_eq!(debug.len, 1000);
    assert_eq!(items[1], Item::Ping(*b"after!!!"));
}

#[test]
fn bad_goaways_are_refused() {
    expect_conn(
        &frame(GOAWAY, 0, 1, &[0; 8]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::StreamNotZero,
    );
    expect_conn(
        &frame(GOAWAY, 0, 0, &[0; 7]),
        ErrorCode::FRAME_SIZE_ERROR,
        Reason::FrameSize,
    );
}

// ---- WINDOW_UPDATE (§6.9) ----

#[test]
fn window_update_is_read_on_a_stream_and_the_connection() {
    let items = run(&concat(&[
        frame(WINDOW_UPDATE, 0, 0, &[0, 0, 0x10, 0]),
        frame(WINDOW_UPDATE, 0, 3, &[0xff, 0xff, 0xff, 0xff]),
    ]));
    assert_eq!(
        items,
        vec![
            Item::WindowUpdate(StreamId::ZERO, 4096),
            Item::WindowUpdate(sid(3), 0x7fff_ffff),
        ]
    );
}

#[test]
fn a_zero_increment_is_an_error_of_its_stream_id() {
    let items = run(&concat(&[
        frame(WINDOW_UPDATE, 0, 3, &[0, 0, 0, 0]),
        frame(WINDOW_UPDATE, 0, 3, &[0x80, 0, 0, 0]),
        frame(PING, 0, 0, b"still on"),
    ]));
    let stream_error = Item::StreamError(H2Error::stream(
        ErrorCode::PROTOCOL_ERROR,
        sid(3),
        Reason::ZeroIncrement,
    ));
    assert_eq!(
        items,
        vec![stream_error.clone(), stream_error, Item::Ping(*b"still on")]
    );
    expect_conn(
        &frame(WINDOW_UPDATE, 0, 0, &[0, 0, 0, 0]),
        ErrorCode::PROTOCOL_ERROR,
        Reason::ZeroIncrement,
    );
}

#[test]
fn window_update_of_a_wrong_length_is_a_frame_size_error() {
    for (stream, len) in [(0, 3), (1, 5), (1, 0)] {
        expect_conn(
            &frame(WINDOW_UPDATE, 0, stream, &vec![1; len]),
            ErrorCode::FRAME_SIZE_ERROR,
            Reason::FrameSize,
        );
    }
}

// ---- Unknown types (§5.5) ----

#[test]
fn unknown_frame_types_are_skipped() {
    let items = run(&concat(&[
        frame(0x0a, 0xff, 0, b"altsvc-ish"),
        frame(0xee, 0, 7, &[]),
        frame(PING, 0, 0, b"12345678"),
    ]));
    assert_eq!(
        items,
        vec![
            Item::Unknown {
                kind: 0x0a,
                flags: 0xff,
                stream: StreamId::ZERO,
                len: 10
            },
            Item::Unknown {
                kind: 0xee,
                flags: 0,
                stream: sid(7),
                len: 0
            },
            Item::Ping(*b"12345678"),
        ]
    );
}

#[test]
fn undefined_flags_are_ignored() {
    let items = run(&frame(PING, 0xfe, 0, b"12345678"));
    assert_eq!(items, vec![Item::Ping(*b"12345678")]);
    let items = run(&frame(RST_STREAM, 0xff, 1, &[0, 0, 0, 0]));
    assert_eq!(items, vec![Item::RstStream(sid(1), ErrorCode::NO_ERROR)]);
}

// ---- The writer, and write -> read round trips ----

/// What the writer's frames give a reader, after a client's preface (the
/// reader reads frames, whoever writes them).
fn read_back(written: &[u8]) -> Vec<Item> {
    run(written)
}

#[test]
fn server_settings_are_ferrgates_and_read_back() {
    let writer = FrameWriter::new();
    let mut out = Vec::new();
    writer.settings(&Limits::DEFAULT.settings(), &mut out);
    let items = read_back(&out);
    assert_eq!(
        items,
        vec![Item::Settings(Settings {
            header_table_size: Some(4096),
            enable_push: Some(false),
            max_concurrent_streams: Some(100),
            initial_window_size: Some(65_536),
            max_frame_size: Some(16_384),
            max_header_list_size: Some(32_768),
            enable_connect_protocol: None,
        })]
    );
    let limits = Limits {
        enable_connect_protocol: true,
        ..Limits::DEFAULT
    };
    let mut out = Vec::new();
    writer.settings(&limits.settings(), &mut out);
    let Item::Settings(settings) = read_back(&out)[0] else {
        panic!()
    };
    assert_eq!(settings.enable_connect_protocol, Some(true));
    assert_eq!(out.len(), 9 + 7 * 6);
}

#[test]
fn control_frames_round_trip() {
    let writer = FrameWriter::new();
    let mut out = Vec::new();
    writer.settings_ack(&mut out);
    writer.ping(*b"pingpong", true, &mut out);
    writer.ping(*b"liveness", false, &mut out);
    writer
        .rst_stream(sid(5), ErrorCode::REFUSED_STREAM, &mut out)
        .unwrap();
    writer
        .window_update(StreamId::ZERO, 1_048_576 - 65_535, &mut out)
        .unwrap();
    writer.window_update(sid(5), 0x7fff_ffff, &mut out).unwrap();
    writer
        .goaway(
            sid(7),
            ErrorCode::ENHANCE_YOUR_CALM,
            b"h2.rapid_reset",
            &mut out,
        )
        .unwrap();
    let items = read_back(&out);
    let mut debug = GoAwayDebug::EMPTY;
    debug.push(b"h2.rapid_reset");
    assert_eq!(
        items,
        vec![
            Item::SettingsAck,
            Item::PingAck(*b"pingpong"),
            Item::Ping(*b"liveness"),
            Item::RstStream(sid(5), ErrorCode::REFUSED_STREAM),
            Item::WindowUpdate(StreamId::ZERO, 1_048_576 - 65_535),
            Item::WindowUpdate(sid(5), 0x7fff_ffff),
            Item::GoAway(sid(7), ErrorCode::ENHANCE_YOUR_CALM, debug),
        ]
    );
}

#[test]
fn data_is_split_by_the_peers_frame_size() {
    let writer = FrameWriter::new();
    let body: Vec<u8> = (0..40_000u32).map(|n| n as u8).collect();
    let mut out = Vec::new();
    writer.data(sid(1), &body, true, &mut out).unwrap();
    assert_eq!(out.len(), 40_000 + 3 * 9);
    let items = read_back(&out);
    let sizes: Vec<_> = items
        .iter()
        .filter_map(|item| match item {
            Item::DataStart {
                data_len,
                end_stream,
                ..
            } => Some((*data_len, *end_stream)),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, vec![(16_384, false), (16_384, false), (7_232, true)]);
    let joined: Vec<u8> = items
        .iter()
        .filter_map(|item| match item {
            Item::Data(_, data) => Some(data.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(joined, body);
    // Empty data with END_STREAM is one empty frame.
    let mut out = Vec::new();
    writer.data(sid(1), &[], true, &mut out).unwrap();
    assert_eq!(
        read_back(&out),
        vec![
            Item::DataStart {
                stream: sid(1),
                flow_len: 0,
                data_len: 0,
                end_stream: true
            },
            Item::DataEnd(sid(1), true),
        ]
    );
}

#[test]
fn a_header_block_is_split_into_headers_and_continuations() {
    let mut writer = FrameWriter::new();
    writer.set_peer_max_frame_size(16_384).unwrap();
    let block: Vec<u8> = (0..40_000u32).map(|n| (n % 251) as u8).collect();
    let mut out = Vec::new();
    writer.headers(sid(3), &block, true, &mut out).unwrap();
    let limits = Limits {
        max_header_block: 65_536,
        ..Limits::DEFAULT
    };
    let items = run_with(&limits, &out);
    assert_eq!(
        items,
        vec![
            Item::HeadersStart {
                stream: sid(3),
                end_stream: true,
                priority: None,
                fragment_len: 16_384
            },
            Item::Fragment(sid(3), block[..16_384].to_vec()),
            Item::Continuation(sid(3), 16_384),
            Item::Fragment(sid(3), block[16_384..32_768].to_vec()),
            Item::Continuation(sid(3), 7_232),
            Item::Fragment(sid(3), block[32_768..].to_vec()),
            Item::HeadersEnd(sid(3), true),
        ]
    );
    // A small block is one HEADERS with END_HEADERS; an empty one too.
    for small in [&b"\x82\x84"[..], b""] {
        let mut out = Vec::new();
        writer.headers(sid(1), small, false, &mut out).unwrap();
        assert_eq!(out[4], END_HEADERS);
        assert_eq!(
            read_back(&out).last(),
            Some(&Item::HeadersEnd(sid(1), false))
        );
    }
}

#[test]
fn a_larger_peer_frame_size_makes_fewer_frames() {
    let mut writer = FrameWriter::new();
    writer.set_peer_max_frame_size(65_536).unwrap();
    let mut out = Vec::new();
    writer.data(sid(1), &[0; 40_000], false, &mut out).unwrap();
    assert_eq!(out.len(), 40_000 + 9);
    assert_eq!(&out[..3], &[0x00, 0x9c, 0x40]);
}

#[test]
fn the_writer_refuses_what_is_not_a_frame() {
    let mut writer = FrameWriter::new();
    let mut out = Vec::new();
    assert_eq!(
        writer.data(StreamId::ZERO, b"x", false, &mut out),
        Err(WriteError::StreamZero)
    );
    assert_eq!(
        writer.headers(StreamId::ZERO, b"x", false, &mut out),
        Err(WriteError::StreamZero)
    );
    assert_eq!(
        writer.rst_stream(StreamId::ZERO, ErrorCode::CANCEL, &mut out),
        Err(WriteError::StreamZero)
    );
    assert_eq!(
        writer.window_update(sid(1), 0, &mut out),
        Err(WriteError::BadIncrement)
    );
    assert_eq!(
        writer.window_update(sid(1), 0x8000_0000, &mut out),
        Err(WriteError::BadIncrement)
    );
    assert_eq!(
        writer.goaway(sid(1), ErrorCode::NO_ERROR, &[0; 16_377], &mut out),
        Err(WriteError::TooLarge)
    );
    assert!(
        writer
            .goaway(sid(1), ErrorCode::NO_ERROR, &[0; 16_376], &mut out)
            .is_ok()
    );
    out.clear();
    assert_eq!(
        writer.set_peer_max_frame_size(16_383),
        Err(WriteError::BadFrameSize)
    );
    assert_eq!(
        writer.set_peer_max_frame_size(16_777_216),
        Err(WriteError::BadFrameSize)
    );
    assert_eq!(writer.peer_max_frame_size(), 16_384);
    assert!(out.is_empty());
}

// ---- Limits ----

#[test]
fn the_default_limits_are_the_documents() {
    let limits = Limits::default();
    assert!(limits.is_valid());
    assert!(Limits::CEILING.is_valid());
    assert_eq!(limits.max_frame_size, 16_384);
    assert_eq!(limits.max_header_list_size, 32_768);
    assert_eq!(limits.continuation_frames, 8);
    assert_eq!(limits.connection_window, 1 << 20);
    assert!(
        !Limits {
            max_frame_size: 16_383,
            ..limits
        }
        .is_valid()
    );
    assert!(
        !Limits {
            max_concurrent_streams: 1001,
            ..limits
        }
        .is_valid()
    );
    assert!(
        !Limits {
            connection_window: 16_777_217,
            ..limits
        }
        .is_valid()
    );
}

// ---- Budgets (`docs/PROTOCOLS.md` §3.4) ----

#[test]
fn the_default_budgets_are_the_documents() {
    let budgets = Budgets::DEFAULT;
    assert_eq!(budgets.rapid_reset, Budget::new(100, 10_000));
    assert_eq!(budgets.ping, Budget::new(10, 1_000));
    assert_eq!(budgets.settings, Budget::new(10, 1_000));
    assert_eq!(budgets.empty, Budget::new(100, 10_000));
    assert_eq!(budgets.window_update, Budget::new(1_000, 10_000));
    assert_eq!(budgets.priority, Budget::new(1_000, 10_000));
}

#[test]
fn a_budget_allows_its_count_and_refuses_the_next() {
    for kind in Kind::ALL {
        let mut meter = Meter::default();
        let count = meter.budgets().of(kind).count;
        for n in 0..count {
            assert_eq!(
                meter.charge(kind, u64::from(n % 50)),
                Ok(()),
                "{kind:?} {n}"
            );
        }
        let exceeded = meter.charge(kind, 50).unwrap_err();
        assert_eq!(exceeded.kind, kind);
        assert_eq!(
            H2Error::from(exceeded),
            H2Error::connection(ErrorCode::ENHANCE_YOUR_CALM, kind.reason())
        );
        assert_eq!(meter.count(kind, 50), count);
    }
    assert_eq!(Kind::RapidReset.reason().code(), "h2.rapid_reset");
}

#[test]
fn kinds_are_counted_apart() {
    let mut meter = Meter::default();
    for _ in 0..10 {
        meter.charge(Kind::Ping, 0).unwrap();
    }
    assert!(meter.charge(Kind::Ping, 0).is_err());
    meter.charge(Kind::Settings, 0).unwrap();
    assert_eq!(meter.count(Kind::Settings, 0), 1);
}

#[test]
fn the_window_slides() {
    let mut meter = Meter::default();
    // 10 pings in the first 100 ms of a 1 s window.
    for t in 0..10 {
        meter.charge(Kind::Ping, t * 10).unwrap();
    }
    assert!(meter.charge(Kind::Ping, 500).is_err());
    assert!(meter.charge(Kind::Ping, 999).is_err());
    // A full window later they have left it.
    assert_eq!(meter.count(Kind::Ping, 1_100), 0);
    meter.charge(Kind::Ping, 1_100).unwrap();
    // Spread charges: 5 early, 5 late; the early ones leave first.
    let mut meter = Meter::default();
    for _ in 0..5 {
        meter.charge(Kind::Ping, 0).unwrap();
    }
    for _ in 0..5 {
        meter.charge(Kind::Ping, 600).unwrap();
    }
    assert!(meter.charge(Kind::Ping, 900).is_err());
    assert_eq!(meter.count(Kind::Ping, 1_050), 5);
    meter.charge(Kind::Ping, 1_050).unwrap();
}

#[test]
fn a_steady_rate_under_the_budget_is_never_refused() {
    // Rapid Reset: 100 per 10 s; one every 101 ms for a minute.
    let mut meter = Meter::default();
    for n in 0..600u64 {
        assert_eq!(meter.charge(Kind::RapidReset, n * 101), Ok(()), "{n}");
    }
    // One every 50 ms is refused within the first window.
    let mut meter = Meter::default();
    let refused = (0..200u64).find(|n| meter.charge(Kind::RapidReset, n * 50).is_err());
    assert_eq!(refused, Some(100));
}

#[test]
fn a_clock_that_steps_back_erases_nothing() {
    let mut meter = Meter::default();
    for _ in 0..10 {
        meter.charge(Kind::Settings, 5_000).unwrap();
    }
    assert!(meter.charge(Kind::Settings, 4_000).is_err());
    assert!(meter.charge(Kind::Settings, 0).is_err());
}

#[test]
fn a_meter_is_fixed_in_size() {
    assert!(core::mem::size_of::<Meter>() < 1_200);
}

// ---- The any-split property ----

/// A corpus covering every frame type, valid and not.
fn corpus() -> Vec<Vec<u8>> {
    let writer = FrameWriter::new();
    let mut settings = Vec::new();
    writer.settings(&Limits::DEFAULT.settings(), &mut settings);
    let mut long_headers = Vec::new();
    writer
        .headers(sid(1), &[9; 20_000], false, &mut long_headers)
        .unwrap();
    let mut goaway_payload = vec![0, 0, 0, 3, 0, 0, 0, 2];
    goaway_payload.extend([b'd'; 100]);
    let mut list = vec![
        settings,
        frame(DATA, 0, 1, b"hello"),
        frame(DATA, PADDED | END_STREAM, 1, b"\x03abc\0\0\0"),
        frame(DATA, PADDED, 1, b"\x03ab\0"),
        frame(DATA, PADDED, 1, b"\x02a\0\x01"),
        frame(HEADERS, END_HEADERS | END_STREAM, 1, b"\x82\x86\x84"),
        frame(
            HEADERS,
            PADDED | PRIO | END_HEADERS,
            1,
            b"\x02\x80\0\0\x07\x0fhb\0\0",
        ),
        concat(&[
            frame(HEADERS, 0, 3, b"ab"),
            frame(CONTINUATION, 0, 3, b"cd"),
            frame(CONTINUATION, END_HEADERS, 3, b"e"),
        ]),
        concat(&[frame(HEADERS, 0, 1, b"a"), frame(DATA, 0, 1, b"x")]),
        concat(&[frame(HEADERS, 0, 1, b"a"), frame(CONTINUATION, 0, 3, b"x")]),
        long_headers,
        frame(PRIORITY, 0, 5, &[0x80, 0, 0, 1, 255]),
        frame(PRIORITY, 0, 5, &[0, 0, 1]),
        frame(RST_STREAM, 0, 3, &[0, 0, 0, 8]),
        frame(RST_STREAM, 0, 3, &[0, 0, 8]),
        frame(SETTINGS, ACK, 0, &[]),
        frame(SETTINGS, 0, 0, &entry(setting::MAX_FRAME_SIZE, 1)),
        frame(SETTINGS, 0, 0, &[0; 7]),
        frame(PUSH_PROMISE, END_HEADERS, 1, &[0, 0, 0, 2]),
        frame(PING, 0, 0, b"12345678"),
        frame(PING, ACK, 0, b"12345678"),
        frame(GOAWAY, 0, 0, &goaway_payload),
        frame(WINDOW_UPDATE, 0, 0, &[0, 1, 0, 0]),
        frame(WINDOW_UPDATE, 0, 1, &[0, 0, 0, 0]),
        frame(WINDOW_UPDATE, 0, 0, &[0, 0, 0, 0]),
        frame(CONTINUATION, END_HEADERS, 1, b"x"),
        frame(0x42, 0, 1, b"extension"),
        frame(DATA, 0, 1, &[0; 16_385]),
    ];
    let all = list.concat();
    list.push(all);
    list.into_iter().map(|frames| client(&frames)).collect()
}

#[test]
fn any_split_gives_the_same_frames() {
    let limits = Limits::DEFAULT;
    for input in corpus() {
        let len = input.len();
        for point in [1, 2, 9, 23, 24, 25, 33, 34, 40, len / 3, len / 2, len - 1] {
            assert!(
                chunking_holds(&limits, &input, &[point]),
                "{point} of {len}"
            );
        }
        assert!(chunking_holds(&limits, &input, &[5, 30, 31, 42, 100, 1000]));
    }
}

#[test]
fn every_two_way_split_of_a_small_input_gives_the_same_frames() {
    let input = client(&concat(&[
        frame(HEADERS, PADDED | PRIO, 1, b"\x01\0\0\0\x03\x05ab\0"),
        frame(CONTINUATION, END_HEADERS, 1, b"cd"),
        frame(DATA, PADDED | END_STREAM, 1, b"\x01xy\0"),
        frame(SETTINGS, 0, 0, &entry(setting::INITIAL_WINDOW_SIZE, 1)),
        frame(GOAWAY, 0, 0, b"\0\0\0\x01\0\0\0\0dbg"),
        frame(PRIORITY, 0, 3, &[0; 4]),
    ]));
    let whole = transcript(&Limits::DEFAULT, [input.as_slice()]);
    assert!(!whole.iter().any(|item| matches!(item, Item::Error(_))));
    for a in 1..input.len() {
        for b in (a + 1..input.len()).step_by(7) {
            assert_eq!(
                transcript(&Limits::DEFAULT, cut(&input, &[a, b])),
                whole,
                "{a} {b}"
            );
        }
    }
}

#[test]
fn a_reader_is_back_between_frames_after_each() {
    let mut reader = FrameReader::new(Limits::DEFAULT);
    let input = client(&frame(PING, 0, 0, b"12345678"));
    let mut rest = input.as_slice();
    loop {
        let (taken, event) = reader.advance(rest);
        rest = &rest[taken..];
        if matches!(event, Event::NeedMore) {
            break;
        }
    }
    assert!(reader.between_frames());
}

#[test]
fn mutated_inputs_hold_the_property_and_never_stick() {
    // A small deterministic fuzz: the corpus with bytes flipped, cut at
    // pseudo-random points, under the defaults and under small limits.
    let small = Limits {
        max_header_block: 64,
        continuation_frames: 2,
        ..Limits::DEFAULT
    };
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for input in corpus().into_iter().filter(|input| input.len() < 2_000) {
        for _ in 0..40 {
            let mut mutated = input.clone();
            for _ in 0..3 {
                let at = 24 + (next() as usize) % (mutated.len() - 24);
                mutated[at] = next() as u8;
            }
            let cuts = [
                next() as usize % mutated.len(),
                next() as usize % mutated.len(),
            ];
            assert!(chunking_holds(&Limits::DEFAULT, &mutated, &cuts));
            assert!(chunking_holds(&small, &mutated, &cuts));
        }
    }
}
