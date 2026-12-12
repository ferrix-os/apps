//! Responses: the status line, `Date`, the framing, and the secure headers
//! by default (`docs/SECURITY.md` §2), with ferrgate's own minimal error
//! pages (`docs/ROUTING.md` §5.6).
//!
//! The secure headers are computed per response from one validated policy
//! and apply to every status, so a header never silently disappears on an
//! error page. On a TLS listener every response gets
//! `Strict-Transport-Security`, `X-Content-Type-Options`, `X-Frame-Options`
//! and `Referrer-Policy`; a static route's responses also get
//! `Permissions-Policy`, `Cross-Origin-Opener-Policy`,
//! `Cross-Origin-Resource-Policy`, and on HTML `Content-Security-Policy`. On
//! a cleartext listener only `X-Content-Type-Options` is added, which every
//! response carries. A proxied response keeps the upstream's own value of a
//! header it set; ferrgate adds only what is missing. No response carries
//! `Server`, `X-XSS-Protection` or `Public-Key-Pins`.

use alloc::vec::Vec;

use crate::date::HttpDate;
use crate::head::Field;
use crate::refusal::Refusal;
use crate::syntax::{is_field_byte, is_token};
use crate::upstream::decimal;

/// Where a response comes from, for the headers it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A static route: ferrgate's own content.
    Static,
    /// A proxied route: the upstream's content, whose own headers stand.
    Proxied,
    /// ferrgate itself: an error page or a redirect.
    Own,
}

/// What a response is, for the headers it gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context {
    /// Whether it goes out on a TLS listener.
    pub tls: bool,
    /// Where it comes from.
    pub origin: Origin,
    /// Whether its body is HTML.
    pub html: bool,
}

/// `Strict-Transport-Security`'s settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hsts {
    /// `max-age`, in seconds.
    pub max_age: u64,
    /// `includeSubDomains`.
    pub include_subdomains: bool,
    /// `preload`, only when configured.
    pub preload: bool,
}

/// The secure headers' values: `docs/SECURITY.md` §2's defaults, which a
/// route's `headers` middleware may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// `Strict-Transport-Security`, on TLS responses; `None` sends none.
    pub hsts: Option<Hsts>,
    /// `Content-Security-Policy`, on HTML from static routes and ferrgate's
    /// own pages.
    pub csp: &'static str,
    /// `X-Frame-Options`.
    pub frame_options: &'static str,
    /// `Referrer-Policy`.
    pub referrer_policy: &'static str,
    /// `Permissions-Policy`, on static routes.
    pub permissions_policy: &'static str,
    /// `Cross-Origin-Opener-Policy`, on static routes.
    pub opener_policy: &'static str,
    /// `Cross-Origin-Resource-Policy`, on static routes.
    pub resource_policy: &'static str,
}

impl Policy {
    /// `docs/SECURITY.md` §2's defaults.
    pub const DEFAULT: Policy = Policy {
        hsts: Some(Hsts {
            max_age: 31_536_000,
            include_subdomains: true,
            preload: false,
        }),
        csp: "default-src 'self'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'",
        frame_options: "DENY",
        referrer_policy: "strict-origin-when-cross-origin",
        permissions_policy: "camera=(), microphone=(), geolocation=()",
        opener_policy: "same-origin",
        resource_policy: "same-site",
    };
}

impl Default for Policy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Fields no response of ferrgate's carries, whoever set them: the
/// upstream's identity and the headers browsers have dropped.
pub const NEVER_SENT: &[&str] = &[
    "server",
    "x-powered-by",
    "x-xss-protection",
    "public-key-pins",
    "public-key-pins-report-only",
];

/// A response head being built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status.
    pub status: u16,
    /// The fields, in order: no framing field, which [`Response::write`]
    /// adds from its body.
    pub fields: Vec<Field>,
}

/// How a response's body is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    /// None: `HEAD`, 204, 304, or an interim response. No framing field.
    None,
    /// This many bytes: `Content-Length`.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
}

impl Response {
    /// A response of `status` with no fields yet.
    #[must_use]
    pub const fn new(status: u16) -> Response {
        Response {
            status,
            fields: Vec::new(),
        }
    }

    /// Whether it has a field named `name` (lower case).
    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.fields.iter().any(|field| field.name == name)
    }

    /// Add a field.
    ///
    /// # Errors
    ///
    /// [`Refusal::BadFieldName`] or [`Refusal::BadFieldValue`] for a name
    /// that is not a token or a value with CR, LF, NUL or another control:
    /// nothing a caller adds can split the head. [`Refusal::Exhausted`] when
    /// memory is short.
    pub fn add(&mut self, name: &str, value: &[u8]) -> Result<(), Refusal> {
        if !is_token(name.as_bytes()) {
            return Err(Refusal::BadFieldName);
        }
        if !value.iter().all(|&byte| is_field_byte(byte)) {
            return Err(Refusal::BadFieldValue);
        }
        let mut field = Field {
            name: alloc::string::String::new(),
            value: Vec::new(),
        };
        field
            .name
            .try_reserve(name.len())
            .map_err(|_| Refusal::Exhausted)?;
        field.name.push_str(name);
        field.name.make_ascii_lowercase();
        field
            .value
            .try_reserve(value.len())
            .map_err(|_| Refusal::Exhausted)?;
        field.value.extend_from_slice(value);
        self.fields.try_reserve(1).map_err(|_| Refusal::Exhausted)?;
        self.fields.push(field);
        Ok(())
    }

    /// Add `name` only when the response has none.
    fn add_missing(&mut self, name: &str, value: &[u8]) -> Result<(), Refusal> {
        if self.has(name) {
            return Ok(());
        }
        self.add(name, value)
    }

    /// Remove [`NEVER_SENT`]'s fields, and add the secure headers `policy`
    /// gives a response of this `context` that it does not have.
    ///
    /// # Errors
    ///
    /// [`Refusal::Exhausted`] when memory is short.
    pub fn secure(&mut self, policy: &Policy, context: Context) -> Result<(), Refusal> {
        self.fields
            .retain(|field| !NEVER_SENT.contains(&field.name.as_str()));
        self.add_missing("x-content-type-options", b"nosniff")?;
        if !context.tls {
            return Ok(());
        }
        if let Some(hsts) = policy.hsts {
            let mut value = Vec::new();
            value.try_reserve(64).map_err(|_| Refusal::Exhausted)?;
            value.extend_from_slice(b"max-age=");
            let mut digits = [0_u8; 20];
            value.extend_from_slice(decimal(hsts.max_age, &mut digits));
            if hsts.include_subdomains {
                value.extend_from_slice(b"; includeSubDomains");
            }
            if hsts.preload {
                value.extend_from_slice(b"; preload");
            }
            self.add_missing("strict-transport-security", &value)?;
        }
        self.add_missing("x-frame-options", policy.frame_options.as_bytes())?;
        self.add_missing("referrer-policy", policy.referrer_policy.as_bytes())?;
        let own = matches!(context.origin, Origin::Static | Origin::Own);
        if own && context.html {
            self.add_missing("content-security-policy", policy.csp.as_bytes())?;
        }
        if context.origin == Origin::Static {
            self.add_missing("permissions-policy", policy.permissions_policy.as_bytes())?;
            self.add_missing(
                "cross-origin-opener-policy",
                policy.opener_policy.as_bytes(),
            )?;
            self.add_missing(
                "cross-origin-resource-policy",
                policy.resource_policy.as_bytes(),
            )?;
        }
        Ok(())
    }

    /// Write the head: the status line, `Date`, its fields, the framing for
    /// `body`, and `Connection: close` when the connection ends after it
    /// (or `Connection: keep-alive` to an HTTP/1.0 client that keeps it).
    ///
    /// # Errors
    ///
    /// [`Refusal::Exhausted`] when memory is short.
    pub fn write(
        &self,
        date: &HttpDate,
        body: Body,
        connection: Persist,
        out: &mut Vec<u8>,
    ) -> Result<(), Refusal> {
        let mut writer = Out { out };
        writer.put(b"HTTP/1.1 ")?;
        let mut digits = [0_u8; 20];
        writer.put(decimal(u64::from(self.status), &mut digits))?;
        writer.put(b" ")?;
        writer.put(reason(self.status).as_bytes())?;
        writer.put(b"\r\n")?;
        // Without a clock it can trust, no Date at all (RFC 9110 §6.6.1).
        if date.known() {
            writer.field(b"date", date.as_bytes())?;
        }
        for field in &self.fields {
            writer.field(field.name.as_bytes(), &field.value)?;
        }
        match body {
            Body::None => {}
            Body::Length(length) => {
                writer.field(b"content-length", decimal(length, &mut digits))?;
            }
            Body::Chunked => writer.field(b"transfer-encoding", b"chunked")?,
        }
        match connection {
            Persist::Close => writer.field(b"connection", b"close")?,
            Persist::KeepAlive10 => writer.field(b"connection", b"keep-alive")?,
            Persist::KeepAlive => {}
        }
        writer.put(b"\r\n")
    }
}

/// What a response says of its connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Persist {
    /// The connection closes after it.
    Close,
    /// An HTTP/1.1 connection stays open: nothing to say.
    KeepAlive,
    /// An HTTP/1.0 connection stays open, as the client asked.
    KeepAlive10,
}

/// A head being written, every allocation fallible.
struct Out<'a> {
    out: &'a mut Vec<u8>,
}

impl Out<'_> {
    /// Append `bytes`.
    fn put(&mut self, bytes: &[u8]) -> Result<(), Refusal> {
        self.out
            .try_reserve(bytes.len())
            .map_err(|_| Refusal::Exhausted)?;
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    /// Append a field line.
    fn field(&mut self, name: &[u8], value: &[u8]) -> Result<(), Refusal> {
        self.put(name)?;
        self.put(b": ")?;
        self.put(value)?;
        self.put(b"\r\n")
    }
}

/// A status's reason phrase (RFC 9110 §15).
#[must_use]
pub const fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        421 => "Misdirected Request",
        422 => "Unprocessable Content",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

/// ferrgate's own page for `status`: the status and its phrase, nothing
/// else, so no error says an upstream's address or any internal detail.
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn error_page(status: u16, out: &mut Vec<u8>) -> Result<(), Refusal> {
    let mut writer = Out { out };
    let mut digits = [0_u8; 20];
    let code = decimal(u64::from(status), &mut digits);
    let phrase = reason(status).as_bytes();
    writer.put(b"<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>")?;
    writer.put(code)?;
    writer.put(b" ")?;
    writer.put(phrase)?;
    writer.put(b"</title></head><body><h1>")?;
    writer.put(code)?;
    writer.put(b" ")?;
    writer.put(phrase)?;
    writer.put(b"</h1></body></html>\n")
}

/// An error response as a value, for any protocol to write: its head
/// (`content-type`, `cache-control: no-store`, the secure headers for `tls`)
/// and ferrgate's page for `status` as its body. [`error_response`] writes
/// it as HTTP/1.1; HTTP/2 and HTTP/3 write the same value as their frames.
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn error_value(
    status: u16,
    tls: bool,
    policy: &Policy,
) -> Result<(Response, Vec<u8>), Refusal> {
    let mut page = Vec::new();
    error_page(status, &mut page)?;
    let mut response = Response::new(status);
    response.add("content-type", b"text/html; charset=utf-8")?;
    response.add("cache-control", b"no-store")?;
    response.secure(
        policy,
        Context {
            tls,
            origin: Origin::Own,
            html: true,
        },
    )?;
    Ok((response, page))
}

/// A whole error response: ferrgate's page for `status`, the secure headers
/// for its `tls`, and `Connection: close` when `close` (a refused request
/// always closes).
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn error_response(
    status: u16,
    tls: bool,
    policy: &Policy,
    date: &HttpDate,
    connection: Persist,
    head_only: bool,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    let (response, page) = error_value(status, tls, policy)?;
    let length = u64::try_from(page.len()).unwrap_or(u64::MAX);
    response.write(date, Body::Length(length), connection, out)?;
    if head_only {
        return Ok(());
    }
    out.try_reserve(page.len())
        .map_err(|_| Refusal::Exhausted)?;
    out.extend_from_slice(&page);
    Ok(())
}
