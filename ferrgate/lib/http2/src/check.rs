//! The reader's properties, as functions the host tests and the fuzz
//! targets share (`docs/VERIFICATION.md` §2.1-§2.2):
//!
//! * **Chunking independence** ([`chunking_holds`]): any split of an input
//!   into chunks gives the same [`Transcript`] as the whole input, and as
//!   the input fed one byte at a time.
//!
//! And helpers to build inputs: [`frame`] writes any frame, valid or not,
//! and [`client`] puts the preface and an empty SETTINGS before frames.

use alloc::vec::Vec;

use crate::error::H2Error;
use crate::frame::{ErrorCode, GoAwayDebug, Priority, Settings, StreamId};
use crate::limits::Limits;
use crate::reader::{Event, FrameReader, PREFACE};

/// An [`Event`] owned, its pieces joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// [`Event::Preface`].
    Preface,
    /// [`Event::DataStart`].
    DataStart {
        /// Its stream.
        stream: StreamId,
        /// What flow control counts.
        flow_len: u32,
        /// The data's length.
        data_len: u32,
        /// `END_STREAM`.
        end_stream: bool,
    },
    /// [`Event::Data`]s of one frame, joined.
    Data(StreamId, Vec<u8>),
    /// [`Event::DataEnd`].
    DataEnd(StreamId, bool),
    /// [`Event::HeadersStart`].
    HeadersStart {
        /// Its stream.
        stream: StreamId,
        /// `END_STREAM`.
        end_stream: bool,
        /// The priority fields.
        priority: Option<Priority>,
        /// The fragment's length.
        fragment_len: u32,
    },
    /// [`Event::Continuation`].
    Continuation(StreamId, u32),
    /// [`Event::HeaderFragment`]s, joined.
    Fragment(StreamId, Vec<u8>),
    /// [`Event::HeadersEnd`].
    HeadersEnd(StreamId, bool),
    /// [`Event::Priority`].
    Priority(StreamId, Priority),
    /// [`Event::RstStream`].
    RstStream(StreamId, ErrorCode),
    /// [`Event::Settings`].
    Settings(Settings),
    /// [`Event::SettingsAck`].
    SettingsAck,
    /// [`Event::Ping`].
    Ping([u8; 8]),
    /// [`Event::PingAck`].
    PingAck([u8; 8]),
    /// [`Event::GoAway`].
    GoAway(StreamId, ErrorCode, GoAwayDebug),
    /// [`Event::WindowUpdate`].
    WindowUpdate(StreamId, u32),
    /// [`Event::Unknown`].
    Unknown {
        /// Its type.
        kind: u8,
        /// Its flags.
        flags: u8,
        /// Its stream.
        stream: StreamId,
        /// Its length.
        len: u32,
    },
    /// [`Event::StreamError`].
    StreamError(H2Error),
    /// [`Event::Error`], after which nothing was read.
    Error(H2Error),
    /// The reader neither took bytes nor said why: a bug, which fails every
    /// property.
    Stuck,
}

/// Every [`Item`] of an input, in order.
pub type Transcript = Vec<Item>;

/// Feed `chunks` to a reader, one after another, and record what it says.
pub fn transcript<'a>(limits: &Limits, chunks: impl IntoIterator<Item = &'a [u8]>) -> Transcript {
    let mut reader = FrameReader::new(*limits);
    let mut items = Transcript::new();
    for chunk in chunks {
        let mut rest = chunk;
        // A frame header of 9 bytes gives at most two events with no payload
        // taken (a start and an end), and every other event takes a byte;
        // this bound only guards the guard.
        let mut turns = rest.len().saturating_mul(4).saturating_add(16);
        loop {
            if turns == 0 {
                items.push(Item::Stuck);
                return items;
            }
            turns = turns.saturating_sub(1);
            let (taken, event) = reader.advance(rest);
            rest = rest.get(taken..).unwrap_or(&[]);
            let item = match event {
                Event::NeedMore => break,
                Event::Preface => Item::Preface,
                Event::DataStart {
                    stream,
                    flow_len,
                    data_len,
                    end_stream,
                } => Item::DataStart {
                    stream,
                    flow_len,
                    data_len,
                    end_stream,
                },
                Event::Data { stream, data } => {
                    if let Some(Item::Data(at, joined)) = items.last_mut()
                        && *at == stream
                    {
                        joined.extend_from_slice(data);
                        continue;
                    }
                    Item::Data(stream, data.to_vec())
                }
                Event::DataEnd { stream, end_stream } => Item::DataEnd(stream, end_stream),
                Event::HeadersStart {
                    stream,
                    end_stream,
                    priority,
                    fragment_len,
                } => Item::HeadersStart {
                    stream,
                    end_stream,
                    priority,
                    fragment_len,
                },
                Event::Continuation {
                    stream,
                    fragment_len,
                } => Item::Continuation(stream, fragment_len),
                Event::HeaderFragment { stream, fragment } => {
                    if let Some(Item::Fragment(at, joined)) = items.last_mut()
                        && *at == stream
                    {
                        joined.extend_from_slice(fragment);
                        continue;
                    }
                    Item::Fragment(stream, fragment.to_vec())
                }
                Event::HeadersEnd { stream, end_stream } => Item::HeadersEnd(stream, end_stream),
                Event::Priority { stream, priority } => Item::Priority(stream, priority),
                Event::RstStream { stream, code } => Item::RstStream(stream, code),
                Event::Settings(settings) => Item::Settings(settings),
                Event::SettingsAck => Item::SettingsAck,
                Event::Ping(data) => Item::Ping(data),
                Event::PingAck(data) => Item::PingAck(data),
                Event::GoAway {
                    last_stream,
                    code,
                    debug,
                } => Item::GoAway(last_stream, code, debug),
                Event::WindowUpdate { stream, increment } => Item::WindowUpdate(stream, increment),
                Event::Unknown {
                    kind,
                    flags,
                    stream,
                    len,
                } => Item::Unknown {
                    kind,
                    flags,
                    stream,
                    len,
                },
                Event::StreamError(error) => Item::StreamError(error),
                Event::Error(error) => {
                    items.push(Item::Error(error));
                    return items;
                }
            };
            items.push(item);
        }
    }
    items
}

/// `input` cut at `cuts` (offsets, in any order; those past the end are
/// ignored).
#[must_use]
pub fn cut<'a>(input: &'a [u8], cuts: &[usize]) -> Vec<&'a [u8]> {
    let mut points: Vec<usize> = cuts
        .iter()
        .copied()
        .filter(|&point| point > 0 && point < input.len())
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut chunks = Vec::with_capacity(points.len().saturating_add(1));
    let mut from = 0;
    for point in points {
        chunks.push(input.get(from..point).unwrap_or(&[]));
        from = point;
    }
    chunks.push(input.get(from..).unwrap_or(&[]));
    chunks
}

/// Whether `input` gives the same transcript whole, cut at `cuts`, and one
/// byte at a time, and never [`Item::Stuck`].
#[must_use]
pub fn chunking_holds(limits: &Limits, input: &[u8], cuts: &[usize]) -> bool {
    let whole = transcript(limits, [input]);
    let pieces = transcript(limits, cut(input, cuts));
    let bytes = transcript(limits, input.chunks(1));
    !whole.contains(&Item::Stuck) && whole == pieces && whole == bytes
}

/// A frame of any type, flags, stream bits and payload, valid or not. The
/// length is the payload's, cut to 24 bits.
#[must_use]
pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let [_, l0, l1, l2] = len.to_be_bytes();
    let [s0, s1, s2, s3] = stream.to_be_bytes();
    let mut out = Vec::with_capacity(payload.len().saturating_add(9));
    out.extend_from_slice(&[l0, l1, l2, kind, flags, s0, s1, s2, s3]);
    out.extend_from_slice(payload);
    out
}

/// `frames` as a client sends them: the preface and an empty SETTINGS
/// first.
#[must_use]
pub fn client(frames: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames.len().saturating_add(33));
    out.extend_from_slice(PREFACE);
    out.extend_from_slice(&frame(0x4, 0, 0, &[]));
    out.extend_from_slice(frames);
    out
}
