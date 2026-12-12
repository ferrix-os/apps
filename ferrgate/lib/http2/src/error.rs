//! What goes wrong on a connection: an RFC 9113 §7 error code, its scope
//! (§5.4) and a reason code the access log records (`FG_REASON`,
//! `docs/LOGS-AND-LODE.md`).

use core::fmt;

use crate::frame::{ErrorCode, StreamId};

/// Whom an error ends (RFC 9113 §5.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The connection: GOAWAY with the code, then close (§5.4.1).
    Connection,
    /// One stream: RST_STREAM with the code; the connection goes on
    /// (§5.4.2).
    Stream(StreamId),
}

/// Why a connection or a stream is ended: each a reason code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// No more requests may run at once.
    Concurrency,
    /// Trailing HEADERS did not end the stream or included Content-Length.
    Trailers,
    /// DATA bytes disagree with the declared content length.
    BodyLength,
    /// A flow-control window exceeded its limit.
    FlowControl,
    /// A new request reused a closed or skipped identifier.
    ReusedStream,
    /// The peer already ended its side of this stream.
    ClosedStream,
    /// An invalid identifier or an operation on an idle stream.
    IdleStream,
    /// The first 24 bytes are not the client's preface (§3.4).
    BadPreface,
    /// The preface is not followed by a SETTINGS frame (§3.4).
    PrefaceNotSettings,
    /// A frame longer than our `SETTINGS_MAX_FRAME_SIZE` (§4.2).
    FrameTooLarge,
    /// A frame of a wrong length for its type (§4.2, §6).
    FrameSize,
    /// A frame that must be on a stream is on stream 0.
    StreamZero,
    /// A frame that must be on stream 0 is not.
    StreamNotZero,
    /// A pad length as long as the payload or longer (§6.1, §6.2).
    BadPadding,
    /// Padding bytes that are not zero (§6.1, §6.2).
    PaddingNotZero,
    /// A setting's value out of its range (§6.5.2).
    BadSetting,
    /// PUSH_PROMISE from a client (§8.4).
    PushPromise,
    /// A WINDOW_UPDATE of 0 (§6.9).
    ZeroIncrement,
    /// Another frame inside a field block (§4.3, §6.2, §6.10).
    HeaderBlockInterrupted,
    /// CONTINUATION on another stream than its field block's (§6.10).
    ContinuationStream,
    /// CONTINUATION with no field block open (§6.10).
    UnexpectedContinuation,
    /// More CONTINUATION frames in a block than the limit.
    ContinuationFlood,
    /// A field block larger than the limit.
    HeaderBlockTooLarge,
    /// Streams reset by the client before their response, past the budget.
    RapidReset,
    /// PING past its budget.
    PingFlood,
    /// SETTINGS past its budget.
    SettingsFlood,
    /// Empty DATA, HEADERS or CONTINUATION frames past their budget.
    EmptyFrames,
    /// WINDOW_UPDATE past its budget.
    WindowUpdateFlood,
    /// PRIORITY past its budget.
    PriorityFlood,
    /// Frames of unknown types past their budget.
    UnknownFlood,
}

impl Reason {
    /// Its reason code, as the access log records it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Reason::Concurrency => "h2.concurrency",
            Reason::Trailers => "h2.trailers",
            Reason::BodyLength => "h2.body_length",
            Reason::FlowControl => "h2.flow_control",
            Reason::ReusedStream => "h2.reused_stream",
            Reason::ClosedStream => "h2.closed_stream",
            Reason::IdleStream => "h2.idle_stream",
            Reason::BadPreface => "h2.bad_preface",
            Reason::PrefaceNotSettings => "h2.preface_not_settings",
            Reason::FrameTooLarge => "h2.frame_too_large",
            Reason::FrameSize => "h2.frame_size",
            Reason::StreamZero => "h2.stream_zero",
            Reason::StreamNotZero => "h2.stream_not_zero",
            Reason::BadPadding => "h2.bad_padding",
            Reason::PaddingNotZero => "h2.padding_not_zero",
            Reason::BadSetting => "h2.bad_setting",
            Reason::PushPromise => "h2.push_promise",
            Reason::ZeroIncrement => "h2.zero_increment",
            Reason::HeaderBlockInterrupted => "h2.header_block_interrupted",
            Reason::ContinuationStream => "h2.continuation_stream",
            Reason::UnexpectedContinuation => "h2.unexpected_continuation",
            Reason::ContinuationFlood => "h2.continuation_flood",
            Reason::HeaderBlockTooLarge => "h2.header_block_too_large",
            Reason::RapidReset => "h2.rapid_reset",
            Reason::PingFlood => "h2.ping_flood",
            Reason::SettingsFlood => "h2.settings_flood",
            Reason::EmptyFrames => "h2.empty_frames",
            Reason::WindowUpdateFlood => "h2.window_update_flood",
            Reason::PriorityFlood => "h2.priority_flood",
            Reason::UnknownFlood => "h2.unknown_flood",
        }
    }
}

/// An HTTP/2 error: what to send, whom it ends, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H2Error {
    /// The code GOAWAY or RST_STREAM carries (RFC 9113 §7).
    pub code: ErrorCode,
    /// The connection or one stream.
    pub scope: Scope,
    /// Why, for the log.
    pub reason: Reason,
}

impl H2Error {
    /// An error.
    #[must_use]
    pub const fn new(code: ErrorCode, scope: Scope, reason: Reason) -> H2Error {
        H2Error {
            code,
            scope,
            reason,
        }
    }

    /// A connection error.
    #[must_use]
    pub const fn connection(code: ErrorCode, reason: Reason) -> H2Error {
        H2Error::new(code, Scope::Connection, reason)
    }

    /// A stream error.
    #[must_use]
    pub const fn stream(code: ErrorCode, stream: StreamId, reason: Reason) -> H2Error {
        H2Error::new(code, Scope::Stream(stream), reason)
    }

    /// Whether it ends the connection.
    #[must_use]
    pub const fn is_connection(&self) -> bool {
        matches!(self.scope, Scope::Connection)
    }
}

impl fmt::Display for H2Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.code.name() {
            Some(name) => write!(f, "{name}")?,
            None => write!(f, "0x{:x}", self.code.0)?,
        }
        match self.scope {
            Scope::Connection => write!(f, " connection")?,
            Scope::Stream(stream) => write!(f, " stream {}", stream.get())?,
        }
        write!(f, " {}", self.reason.code())
    }
}
