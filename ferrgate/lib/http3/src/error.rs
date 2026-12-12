//! Errors reported by this static-table, push-free HTTP/3 profile.

/// A reason to stop reading. Use [`Error::stream_only`] to determine scope.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// A duplicate critical stream or a client push stream.
    StreamCreation,
    /// FIN or RESET on a known critical stream.
    CriticalClosed,
    /// A forbidden frame type, location or sequence.
    Unexpected,
    /// Truncated frame or malformed frame payload.
    Frame,
    /// A bounded input or frame budget was exhausted.
    ExcessiveLoad,
    /// An invalid identifier, including an increase in GOAWAY.
    Id,
    /// Duplicate, forbidden or invalid setting.
    Settings,
    /// The peer's first control frame was not SETTINGS.
    MissingSettings,
    /// The request stream closed without a request.
    Incomplete,
    /// Invalid HTTP fields or message framing.
    Message,
    /// A QPACK section or instruction error.
    Qpack(ferrgate_qpack::Error),
}

impl Error {
    /// Only message errors and incomplete requests reset one stream.
    #[must_use]
    pub const fn stream_only(self) -> bool {
        matches!(self, Self::Incomplete | Self::Message)
    }

    /// The application error number for the QUIC transport (RFC 9114 §8.1).
    #[must_use]
    pub const fn code(self) -> u64 {
        match self {
            Self::StreamCreation => 0x103,
            Self::CriticalClosed => 0x104,
            Self::Unexpected => 0x105,
            Self::Frame => 0x106,
            Self::ExcessiveLoad => 0x107,
            Self::Id => 0x108,
            Self::Settings => 0x109,
            Self::MissingSettings => 0x10a,
            Self::Incomplete => 0x10d,
            Self::Message => 0x10e,
            Self::Qpack(error) => match error.connection_error() {
                Some(code) => code,
                None => 0x107,
            },
        }
    }

    /// Stable access log reason.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::StreamCreation => "h3.stream_creation",
            Self::CriticalClosed => "h3.closed_critical_stream",
            Self::Unexpected => "h3.frame_unexpected",
            Self::Frame => "h3.frame_error",
            Self::ExcessiveLoad => "h3.excessive_load",
            Self::Id => "h3.id_error",
            Self::Settings => "h3.settings_error",
            Self::MissingSettings => "h3.missing_settings",
            Self::Incomplete => "h3.request_incomplete",
            Self::Message => "h3.message_error",
            Self::Qpack(error) => error.code(),
        }
    }
}

impl From<ferrgate_qpack::Error> for Error {
    fn from(error: ferrgate_qpack::Error) -> Self {
        match error {
            ferrgate_qpack::Error::SectionTooLarge => Self::ExcessiveLoad,
            _ => Self::Qpack(error),
        }
    }
}
