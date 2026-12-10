//! Why a request is refused: a status and a reason code the access log
//! records. A refused request closes its connection; nothing after it is
//! read.

use core::fmt;

/// Why a request is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A LF not after a CR.
    BareLf,
    /// A CR not before a LF.
    BareCr,
    /// An empty line where the request line should be.
    EmptyRequestLine,
    /// The request line is longer than its limit (414).
    RequestLineTooLong,
    /// A field line is longer than its limit (431).
    FieldTooLong,
    /// The header section is larger than its limit (431).
    SectionTooLarge,
    /// More field lines than the limit (431).
    TooManyFields,
    /// The request line is not `method SP target SP version`.
    BadRequestLine,
    /// The method is not a token of at most the limit's bytes.
    BadMethod,
    /// `TRACE` or `CONNECT` (501).
    MethodNotImplemented,
    /// The version is not `HTTP/` and two digits.
    BadVersion,
    /// A version ferrgate does not speak, or HTTP/1.0 turned off (505).
    VersionNotSupported,
    /// The request target is longer than its limit (414).
    TargetTooLong,
    /// A target that is not origin-form, absolute-form or `*`: rootless,
    /// authority-form, or anything else.
    BadTarget,
    /// `*` with a method other than `OPTIONS`.
    AsteriskNotOptions,
    /// An absolute-form target of another scheme than the listener's.
    SchemeMismatch,
    /// The path breaks a path rule.
    Path(ferrgate_pathrules::Refusal),
    /// A query byte that is a control, a space, above 0x7E, or `#`.
    BadQuery,
    /// A field line that begins with a space or a tab: obsolete folding.
    ObsFold,
    /// A field name that is not a token, or no colon.
    BadFieldName,
    /// A field value with CR, LF, NUL or another control byte.
    BadFieldValue,
    /// A field name with `_` or `.`, under `alias_names = "reject"`.
    AliasName,
    /// No `Host` on HTTP/1.1, or on HTTP/1.0 with no default host.
    MissingHost,
    /// `Host` twice.
    DuplicateHost,
    /// A `Host` that is not a host and an optional port.
    BadHost,
    /// An absolute-form target's authority is not `Host`'s.
    HostMismatch,
    /// `Host`'s port is not the listener's.
    HostPort,
    /// `Content-Length` twice.
    DuplicateContentLength,
    /// A `Content-Length` that is not 1 to 18 digits.
    BadContentLength,
    /// `Content-Length` with `Transfer-Encoding`.
    ContentLengthWithTransferEncoding,
    /// `Transfer-Encoding` on HTTP/1.0.
    TransferEncodingOnHttp10,
    /// A `Transfer-Encoding` that is a list, twice, or a variant of
    /// `chunked`'s spelling.
    BadTransferEncoding,
    /// A transfer coding other than `chunked` (501).
    UnknownTransferCoding,
    /// A body larger than the limit (413).
    BodyTooLarge,
    /// An `Expect` other than `100-continue` (417).
    ExpectationFailed,
    /// A `Connection` element that is not a token.
    BadConnection,
    /// `Connection` lists a field ferrgate sets or frames by.
    ConnectionListsProtected,
    /// A chunk size that is not 1 to 16 hex digits.
    BadChunkSize,
    /// A chunk's extensions longer than their limit.
    ChunkExtensionTooLong,
    /// A chunk extension that is not `;name` or `;name=value`.
    BadChunkExtension,
    /// A chunk's data not followed by CRLF.
    BadChunkData,
    /// A trailer field that is not a field line.
    BadTrailer,
    /// Trailers over their limits (431).
    TrailerTooLarge,
    /// Memory for the request could not be had (503).
    Exhausted,
}

impl Refusal {
    /// The status the refusal is answered with.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Refusal::RequestLineTooLong | Refusal::TargetTooLong => 414,
            Refusal::FieldTooLong
            | Refusal::SectionTooLarge
            | Refusal::TooManyFields
            | Refusal::TrailerTooLarge => 431,
            Refusal::MethodNotImplemented | Refusal::UnknownTransferCoding => 501,
            Refusal::VersionNotSupported => 505,
            Refusal::BodyTooLarge => 413,
            Refusal::ExpectationFailed => 417,
            Refusal::Exhausted => 503,
            _ => 400,
        }
    }

    /// Its reason code, as the access log records it.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Refusal::BareLf => "bare-lf",
            Refusal::BareCr => "bare-cr",
            Refusal::EmptyRequestLine => "empty-request-line",
            Refusal::RequestLineTooLong => "request-line-too-long",
            Refusal::FieldTooLong => "field-too-long",
            Refusal::SectionTooLarge => "header-section-too-large",
            Refusal::TooManyFields => "too-many-fields",
            Refusal::BadRequestLine => "bad-request-line",
            Refusal::BadMethod => "bad-method",
            Refusal::MethodNotImplemented => "method-not-implemented",
            Refusal::BadVersion => "bad-version",
            Refusal::VersionNotSupported => "version-not-supported",
            Refusal::TargetTooLong => "target-too-long",
            Refusal::BadTarget => "bad-target",
            Refusal::AsteriskNotOptions => "asterisk-not-options",
            Refusal::SchemeMismatch => "scheme-mismatch",
            Refusal::Path(path) => path.code(),
            Refusal::BadQuery => "bad-query",
            Refusal::ObsFold => "obs-fold",
            Refusal::BadFieldName => "bad-field-name",
            Refusal::BadFieldValue => "bad-field-value",
            Refusal::AliasName => "alias-name",
            Refusal::MissingHost => "missing-host",
            Refusal::DuplicateHost => "duplicate-host",
            Refusal::BadHost => "bad-host",
            Refusal::HostMismatch => "host-mismatch",
            Refusal::HostPort => "host-port",
            Refusal::DuplicateContentLength => "duplicate-content-length",
            Refusal::BadContentLength => "bad-content-length",
            Refusal::ContentLengthWithTransferEncoding => "content-length-with-transfer-encoding",
            Refusal::TransferEncodingOnHttp10 => "transfer-encoding-on-http10",
            Refusal::BadTransferEncoding => "bad-transfer-encoding",
            Refusal::UnknownTransferCoding => "unknown-transfer-coding",
            Refusal::BodyTooLarge => "body-too-large",
            Refusal::ExpectationFailed => "expectation-failed",
            Refusal::BadConnection => "bad-connection",
            Refusal::ConnectionListsProtected => "connection-lists-protected",
            Refusal::BadChunkSize => "bad-chunk-size",
            Refusal::ChunkExtensionTooLong => "chunk-extension-too-long",
            Refusal::BadChunkExtension => "bad-chunk-extension",
            Refusal::BadChunkData => "bad-chunk-data",
            Refusal::BadTrailer => "bad-trailer",
            Refusal::TrailerTooLarge => "trailer-too-large",
            Refusal::Exhausted => "exhausted",
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.status(), self.code())
    }
}
