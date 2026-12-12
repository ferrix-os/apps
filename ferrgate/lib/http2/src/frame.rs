//! The vocabulary of frames (RFC 9113 §4.1, §6, §7): stream ids, frame
//! types and flags, error codes, priority fields and settings.

use crate::error::{H2Error, Reason, Scope};

/// The frame header's length: 24 bits of length, 8 of type, 8 of flags, a
/// reserved bit and 31 bits of stream id (RFC 9113 §4.1).
pub const HEADER_LEN: usize = 9;

/// The smallest `SETTINGS_MAX_FRAME_SIZE`, and its initial value: 2^14
/// (RFC 9113 §4.2, §6.5.2).
pub const MIN_MAX_FRAME_SIZE: u32 = 16_384;

/// The largest `SETTINGS_MAX_FRAME_SIZE`: 2^24-1 (RFC 9113 §4.2, §6.5.2).
pub const MAX_MAX_FRAME_SIZE: u32 = 16_777_215;

/// The largest flow-control window, and the largest `WINDOW_UPDATE`
/// increment: 2^31-1 (RFC 9113 §6.9, §6.9.1).
pub const MAX_WINDOW: u32 = 0x7fff_ffff;

/// The initial flow-control window of a stream and of the connection:
/// 2^16-1 (RFC 9113 §6.5.2, §6.9.2).
pub const DEFAULT_WINDOW: u32 = 65_535;

/// A stream identifier: 31 bits, the reserved bit dropped (RFC 9113 §4.1,
/// §5.1.1). Zero is the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct StreamId(u32);

impl StreamId {
    /// Stream 0: the connection as a whole.
    pub const ZERO: StreamId = StreamId(0);
    /// The largest stream id, 2^31-1.
    pub const MAX: StreamId = StreamId(MAX_WINDOW);

    /// `id`, when it fits 31 bits.
    #[must_use]
    pub const fn new(id: u32) -> Option<StreamId> {
        if id > MAX_WINDOW {
            None
        } else {
            Some(StreamId(id))
        }
    }

    /// The id of a frame's 32 bits, the reserved bit ignored as a receiver
    /// must (RFC 9113 §4.1).
    #[must_use]
    pub const fn from_wire(bits: u32) -> StreamId {
        StreamId(bits & MAX_WINDOW)
    }

    /// Its value.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Whether it is stream 0, the connection.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.0 == 0
    }

    /// Whether a client opens it: an odd id (RFC 9113 §5.1.1).
    #[must_use]
    pub const fn is_client(self) -> bool {
        self.0 & 1 == 1
    }
}

/// The frame types of RFC 9113 §6, and every other type as unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrameType {
    /// DATA, 0x00 (§6.1).
    Data,
    /// HEADERS, 0x01 (§6.2).
    Headers,
    /// PRIORITY, 0x02 (§6.3), deprecated but read.
    Priority,
    /// RST_STREAM, 0x03 (§6.4).
    RstStream,
    /// SETTINGS, 0x04 (§6.5).
    Settings,
    /// PUSH_PROMISE, 0x05 (§6.6).
    PushPromise,
    /// PING, 0x06 (§6.7).
    Ping,
    /// GOAWAY, 0x07 (§6.8).
    GoAway,
    /// WINDOW_UPDATE, 0x08 (§6.9).
    WindowUpdate,
    /// CONTINUATION, 0x09 (§6.10).
    Continuation,
    /// Any other type: an extension's, discarded unless understood (§5.5).
    Unknown(u8),
}

impl FrameType {
    /// The type of a frame header's type byte.
    #[must_use]
    pub const fn from_byte(byte: u8) -> FrameType {
        match byte {
            0x0 => FrameType::Data,
            0x1 => FrameType::Headers,
            0x2 => FrameType::Priority,
            0x3 => FrameType::RstStream,
            0x4 => FrameType::Settings,
            0x5 => FrameType::PushPromise,
            0x6 => FrameType::Ping,
            0x7 => FrameType::GoAway,
            0x8 => FrameType::WindowUpdate,
            0x9 => FrameType::Continuation,
            other => FrameType::Unknown(other),
        }
    }

    /// Its type byte.
    #[must_use]
    pub const fn byte(self) -> u8 {
        match self {
            FrameType::Data => 0x0,
            FrameType::Headers => 0x1,
            FrameType::Priority => 0x2,
            FrameType::RstStream => 0x3,
            FrameType::Settings => 0x4,
            FrameType::PushPromise => 0x5,
            FrameType::Ping => 0x6,
            FrameType::GoAway => 0x7,
            FrameType::WindowUpdate => 0x8,
            FrameType::Continuation => 0x9,
            FrameType::Unknown(other) => other,
        }
    }
}

/// The flags this crate reads and writes (RFC 9113 §6). A flag a type does
/// not define is ignored (§4.1).
pub mod flags {
    /// DATA, HEADERS: the stream's last frame from its sender.
    pub const END_STREAM: u8 = 0x01;
    /// SETTINGS, PING: an acknowledgement.
    pub const ACK: u8 = 0x01;
    /// HEADERS, CONTINUATION: the field block ends here.
    pub const END_HEADERS: u8 = 0x04;
    /// DATA, HEADERS: a pad length and padding are present.
    pub const PADDED: u8 = 0x08;
    /// HEADERS: the priority fields are present.
    pub const PRIORITY: u8 = 0x20;
}

/// An error code (RFC 9113 §7). Codes are 32 bits and extensible: one this
/// crate does not name is still carried, and means nothing special (§7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ErrorCode(pub u32);

impl ErrorCode {
    /// Not an error: a graceful shutdown (0x00).
    pub const NO_ERROR: ErrorCode = ErrorCode(0x0);
    /// An unspecific protocol error (0x01).
    pub const PROTOCOL_ERROR: ErrorCode = ErrorCode(0x1);
    /// An unexpected internal error (0x02).
    pub const INTERNAL_ERROR: ErrorCode = ErrorCode(0x2);
    /// The peer broke flow control (0x03).
    pub const FLOW_CONTROL_ERROR: ErrorCode = ErrorCode(0x3);
    /// SETTINGS were not acknowledged in time (0x04).
    pub const SETTINGS_TIMEOUT: ErrorCode = ErrorCode(0x4);
    /// A frame on a half-closed stream (0x05).
    pub const STREAM_CLOSED: ErrorCode = ErrorCode(0x5);
    /// A frame of a wrong size (0x06).
    pub const FRAME_SIZE_ERROR: ErrorCode = ErrorCode(0x6);
    /// The stream was refused before any processing (0x07).
    pub const REFUSED_STREAM: ErrorCode = ErrorCode(0x7);
    /// The stream is no longer needed (0x08).
    pub const CANCEL: ErrorCode = ErrorCode(0x8);
    /// The field compression context cannot be kept (0x09).
    pub const COMPRESSION_ERROR: ErrorCode = ErrorCode(0x9);
    /// A CONNECT's connection was reset (0x0a).
    pub const CONNECT_ERROR: ErrorCode = ErrorCode(0xa);
    /// The peer is generating excessive load (0x0b).
    pub const ENHANCE_YOUR_CALM: ErrorCode = ErrorCode(0xb);
    /// The transport's security is not enough (0x0c).
    pub const INADEQUATE_SECURITY: ErrorCode = ErrorCode(0xc);
    /// HTTP/1.1 is required instead (0x0d).
    pub const HTTP_1_1_REQUIRED: ErrorCode = ErrorCode(0xd);

    /// Its name in RFC 9113 §7, when it has one.
    #[must_use]
    pub const fn name(self) -> Option<&'static str> {
        Some(match self.0 {
            0x0 => "NO_ERROR",
            0x1 => "PROTOCOL_ERROR",
            0x2 => "INTERNAL_ERROR",
            0x3 => "FLOW_CONTROL_ERROR",
            0x4 => "SETTINGS_TIMEOUT",
            0x5 => "STREAM_CLOSED",
            0x6 => "FRAME_SIZE_ERROR",
            0x7 => "REFUSED_STREAM",
            0x8 => "CANCEL",
            0x9 => "COMPRESSION_ERROR",
            0xa => "CONNECT_ERROR",
            0xb => "ENHANCE_YOUR_CALM",
            0xc => "INADEQUATE_SECURITY",
            0xd => "HTTP_1_1_REQUIRED",
            _ => return None,
        })
    }
}

/// The deprecated priority fields of HEADERS and PRIORITY (RFC 9113 §5.3.2,
/// §6.2, §6.3): read so a PRIORITY can be counted, and otherwise ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority {
    /// The exclusive bit.
    pub exclusive: bool,
    /// The stream depended on.
    pub dependency: StreamId,
    /// The weight, less one.
    pub weight: u8,
}

impl Priority {
    /// The fields of their 5 bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 5]) -> Priority {
        let [a, b, c, d, weight] = bytes;
        let bits = u32::from_be_bytes([a, b, c, d]);
        Priority {
            exclusive: bits & 0x8000_0000 != 0,
            dependency: StreamId::from_wire(bits),
            weight,
        }
    }

    /// Their 5 bytes.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; 5] {
        let mut bits = self.dependency.get();
        if self.exclusive {
            bits |= 0x8000_0000;
        }
        let [a, b, c, d] = bits.to_be_bytes();
        [a, b, c, d, self.weight]
    }
}

/// The identifiers of the settings this crate knows (RFC 9113 §6.5.2, and
/// RFC 8441 §3's `SETTINGS_ENABLE_CONNECT_PROTOCOL`).
pub mod setting {
    /// `SETTINGS_HEADER_TABLE_SIZE`.
    pub const HEADER_TABLE_SIZE: u16 = 0x1;
    /// `SETTINGS_ENABLE_PUSH`.
    pub const ENABLE_PUSH: u16 = 0x2;
    /// `SETTINGS_MAX_CONCURRENT_STREAMS`.
    pub const MAX_CONCURRENT_STREAMS: u16 = 0x3;
    /// `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub const INITIAL_WINDOW_SIZE: u16 = 0x4;
    /// `SETTINGS_MAX_FRAME_SIZE`.
    pub const MAX_FRAME_SIZE: u16 = 0x5;
    /// `SETTINGS_MAX_HEADER_LIST_SIZE`.
    pub const MAX_HEADER_LIST_SIZE: u16 = 0x6;
    /// `SETTINGS_ENABLE_CONNECT_PROTOCOL` (RFC 8441 §3).
    pub const ENABLE_CONNECT_PROTOCOL: u16 = 0x8;
}

/// The values one SETTINGS frame carries (RFC 9113 §6.5). Each is the last
/// value the frame gave for it (§6.5: settings are processed in order, the
/// last one wins); `None` where the frame did not name it. Unknown
/// identifiers are ignored (§6.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Settings {
    /// `SETTINGS_HEADER_TABLE_SIZE`.
    pub header_table_size: Option<u32>,
    /// `SETTINGS_ENABLE_PUSH`.
    pub enable_push: Option<bool>,
    /// `SETTINGS_MAX_CONCURRENT_STREAMS`.
    pub max_concurrent_streams: Option<u32>,
    /// `SETTINGS_INITIAL_WINDOW_SIZE`.
    pub initial_window_size: Option<u32>,
    /// `SETTINGS_MAX_FRAME_SIZE`.
    pub max_frame_size: Option<u32>,
    /// `SETTINGS_MAX_HEADER_LIST_SIZE`.
    pub max_header_list_size: Option<u32>,
    /// `SETTINGS_ENABLE_CONNECT_PROTOCOL` (RFC 8441 §3).
    pub enable_connect_protocol: Option<bool>,
}

impl Settings {
    /// Take one setting, checking its value's range (RFC 9113 §6.5.2,
    /// RFC 8441 §3). A value out of range is a connection error.
    ///
    /// # Errors
    ///
    /// `ENABLE_PUSH` or `ENABLE_CONNECT_PROTOCOL` other than 0 or 1 and
    /// `MAX_FRAME_SIZE` outside 2^14..2^24-1 are `PROTOCOL_ERROR`;
    /// `INITIAL_WINDOW_SIZE` above 2^31-1 is `FLOW_CONTROL_ERROR`.
    pub fn apply(&mut self, id: u16, value: u32) -> Result<(), H2Error> {
        let bad = |code| H2Error::new(code, Scope::Connection, Reason::BadSetting);
        let flag = |value: u32| match value {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(bad(ErrorCode::PROTOCOL_ERROR)),
        };
        match id {
            setting::HEADER_TABLE_SIZE => self.header_table_size = Some(value),
            setting::ENABLE_PUSH => self.enable_push = Some(flag(value)?),
            setting::MAX_CONCURRENT_STREAMS => self.max_concurrent_streams = Some(value),
            setting::INITIAL_WINDOW_SIZE => {
                if value > MAX_WINDOW {
                    return Err(bad(ErrorCode::FLOW_CONTROL_ERROR));
                }
                self.initial_window_size = Some(value);
            }
            setting::MAX_FRAME_SIZE => {
                if !(MIN_MAX_FRAME_SIZE..=MAX_MAX_FRAME_SIZE).contains(&value) {
                    return Err(bad(ErrorCode::PROTOCOL_ERROR));
                }
                self.max_frame_size = Some(value);
            }
            setting::MAX_HEADER_LIST_SIZE => self.max_header_list_size = Some(value),
            setting::ENABLE_CONNECT_PROTOCOL => {
                self.enable_connect_protocol = Some(flag(value)?);
            }
            _ => {}
        }
        Ok(())
    }

    /// The settings as (identifier, value) pairs, in identifier order, the
    /// unnamed ones left out.
    #[must_use]
    pub fn entries(&self) -> [Option<(u16, u32)>; 7] {
        [
            self.header_table_size
                .map(|value| (setting::HEADER_TABLE_SIZE, value)),
            self.enable_push
                .map(|value| (setting::ENABLE_PUSH, u32::from(value))),
            self.max_concurrent_streams
                .map(|value| (setting::MAX_CONCURRENT_STREAMS, value)),
            self.initial_window_size
                .map(|value| (setting::INITIAL_WINDOW_SIZE, value)),
            self.max_frame_size
                .map(|value| (setting::MAX_FRAME_SIZE, value)),
            self.max_header_list_size
                .map(|value| (setting::MAX_HEADER_LIST_SIZE, value)),
            self.enable_connect_protocol
                .map(|value| (setting::ENABLE_CONNECT_PROTOCOL, u32::from(value))),
        ]
    }
}

/// The start of a GOAWAY's debug data, kept for the log: at most
/// [`GoAwayDebug::KEPT`] bytes; the rest is read and dropped (RFC 9113 §6.8
/// gives the data no meaning).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoAwayDebug {
    bytes: [u8; GoAwayDebug::KEPT],
    kept: u8,
    /// The debug data's whole length.
    pub len: u32,
}

impl GoAwayDebug {
    /// How many bytes are kept.
    pub const KEPT: usize = 64;

    /// No debug data.
    pub const EMPTY: GoAwayDebug = GoAwayDebug {
        bytes: [0; GoAwayDebug::KEPT],
        kept: 0,
        len: 0,
    };

    /// Take the next bytes of the debug data.
    pub fn push(&mut self, data: &[u8]) {
        for &byte in data {
            if let Some(slot) = self.bytes.get_mut(usize::from(self.kept)) {
                *slot = byte;
                self.kept = self.kept.saturating_add(1);
            }
        }
        self.len = self
            .len
            .saturating_add(u32::try_from(data.len()).unwrap_or(u32::MAX));
    }

    /// The bytes kept.
    #[must_use]
    pub fn kept(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.kept)).unwrap_or(&[])
    }
}

impl Default for GoAwayDebug {
    fn default() -> Self {
        Self::EMPTY
    }
}
