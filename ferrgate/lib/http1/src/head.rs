//! A request head, read whole once the scanner has found its end, into the
//! one canonical form everything after it reads (`docs/PROTOCOLS.md` §1 rule
//! 5, §2.1-§2.3).

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_pathrules::{CanonicalPath, is_query_byte};

use crate::host::Authority;
use crate::limits::{AliasNames, Options, Scheme};
use crate::refusal::Refusal;
use crate::syntax::{is_field_byte, is_ows, is_token, list, trim_ows};

/// A request's method. `TRACE` and `CONNECT` are refused before one is made.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Method {
    /// `GET`.
    Get,
    /// `HEAD`.
    Head,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `PATCH`.
    Patch,
    /// `DELETE`.
    Delete,
    /// `OPTIONS`.
    Options,
    /// Any other token: a route allows it by name or answers 405.
    Other(String),
}

impl Method {
    /// The method as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Method::Get => "GET",
            Method::Head => "HEAD",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
            Method::Options => "OPTIONS",
            Method::Other(name) => name,
        }
    }

    /// Read a method token: methods are case-sensitive (RFC 9110 §9.1).
    fn parse(token: &[u8], most: usize) -> Result<Method, Refusal> {
        if !is_token(token) || token.len() > most {
            return Err(Refusal::BadMethod);
        }
        Ok(match token {
            b"GET" => Method::Get,
            b"HEAD" => Method::Head,
            b"POST" => Method::Post,
            b"PUT" => Method::Put,
            b"PATCH" => Method::Patch,
            b"DELETE" => Method::Delete,
            b"OPTIONS" => Method::Options,
            b"TRACE" | b"CONNECT" => return Err(Refusal::MethodNotImplemented),
            other => Method::Other(text(other)?),
        })
    }
}

/// The protocol version of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Version {
    /// HTTP/1.0.
    Http10,
    /// HTTP/1.1.
    Http11,
}

/// The form the request target was written in (RFC 9112 §3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Form {
    /// `/path?query`.
    Origin,
    /// `http://host/path?query`, whose authority is `Host`'s.
    Absolute,
    /// `*`, with `OPTIONS`.
    Asterisk,
}

/// How a request's body is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Framing {
    /// No body: no `Content-Length` and no `Transfer-Encoding`.
    None,
    /// `Content-Length`: this many bytes.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
}

/// One end-to-end field: its name lower case, its value trimmed of
/// whitespace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Field {
    /// The name, lower case.
    pub name: String,
    /// The value, without leading or trailing whitespace.
    pub value: Vec<u8>,
}

/// A request head in its canonical form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHead {
    /// The method.
    pub method: Method,
    /// The version.
    pub version: Version,
    /// The target's form.
    pub form: Form,
    /// The path, decoded and checked; `None` for `*`.
    pub path: Option<CanonicalPath>,
    /// The query, raw and checked, without its `?`.
    pub query: Option<String>,
    /// The host it is for: `Host`, or the listener's default for HTTP/1.0.
    pub authority: Authority,
    /// The end-to-end fields, in order: no `Host`, no framing field, no
    /// `Expect`, no hop-by-hop field and none that `Connection` named.
    pub fields: Vec<Field>,
    /// The body's framing.
    pub framing: Framing,
    /// Whether the connection stays open after this request's response.
    pub persist: bool,
    /// Whether the client waits for `100 Continue` before its body.
    pub expect_continue: bool,
    /// Whether `TE` offered `trailers`.
    pub te_trailers: bool,
}

impl RequestHead {
    /// The first end-to-end field named `name` (lower case).
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .map(|field| field.value.as_slice())
    }
}

/// The hop-by-hop fields, removed before routing (`docs/PROTOCOLS.md` §2.3),
/// and those ferrgate reads itself and never passes on.
const NOT_PASSED: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
    "proxy-authenticate",
    "proxy-authorization",
    "http2-settings",
    "host",
    "content-length",
    "expect",
];

/// Fields `Connection` may not name: the framing fields, `Host`, and those
/// ferrgate sets for an upstream. Naming one is the trick of making a proxy
/// drop the field a backend trusts.
const PROTECTED: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "forwarded",
    "x-real-ip",
    "via",
];

/// The prefix of the forwarded fields ferrgate sets, which `Connection` may
/// not name either.
const PROTECTED_PREFIX: &str = "x-forwarded-";

/// The most digits of a `Content-Length`.
const LENGTH_DIGITS: usize = 18;

/// ASCII `bytes` as a string.
fn text(bytes: &[u8]) -> Result<String, Refusal> {
    let mut out = String::new();
    out.try_reserve(bytes.len())
        .map_err(|_| Refusal::Exhausted)?;
    for &byte in bytes {
        out.push(char::from(byte));
    }
    Ok(out)
}

/// The lines of a scanned head, without their CRLFs: the scanner has made
/// sure every line ends with CRLF and holds no other CR or LF.
fn lines(head: &[u8]) -> impl Iterator<Item = &[u8]> {
    head.split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

/// Read a whole head, as the scanner delimited it.
///
/// # Errors
///
/// The first rule the head breaks.
pub fn parse_head(head: &[u8], options: &Options) -> Result<RequestHead, Refusal> {
    let mut lines = lines(head);
    let request_line = lines.next().ok_or(Refusal::EmptyRequestLine)?;
    let (method, raw_target, version) = request_line_parts(request_line, options)?;
    let target = Target::parse(raw_target, &method, options)?;
    let mut fields = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some(field) = field_line(line, options.alias_names)? {
            fields.try_reserve(1).map_err(|_| Refusal::Exhausted)?;
            fields.push(field);
        }
    }
    finish(method, version, target, fields, options)
}

/// `method SP request-target SP HTTP-version`, single spaces only.
fn request_line_parts<'a>(
    line: &'a [u8],
    options: &Options,
) -> Result<(Method, &'a [u8], Version), Refusal> {
    let mut parts = line.split(|&byte| byte == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::BadRequestLine);
    };
    if method.is_empty() || target.is_empty() || version.is_empty() {
        return Err(Refusal::BadRequestLine);
    }
    let version = match version {
        b"HTTP/1.1" => Version::Http11,
        b"HTTP/1.0" if options.http10 => Version::Http10,
        [b'H', b'T', b'T', b'P', b'/', major, b'.', minor]
            if major.is_ascii_digit() && minor.is_ascii_digit() =>
        {
            return Err(Refusal::VersionNotSupported);
        }
        _ => return Err(Refusal::BadVersion),
    };
    let method = Method::parse(method, options.limits.method)?;
    if target.len() > options.limits.request_target {
        return Err(Refusal::TargetTooLong);
    }
    Ok((method, target, version))
}

/// The parts of a request target.
struct Target {
    form: Form,
    path: Option<CanonicalPath>,
    query: Option<String>,
    authority: Option<Authority>,
}

impl Target {
    /// Read a request target (RFC 9112 §3.2): origin-form, absolute-form of
    /// the listener's scheme, or `*` with `OPTIONS`.
    fn parse(raw: &[u8], method: &Method, options: &Options) -> Result<Target, Refusal> {
        if raw == b"*" {
            if *method != Method::Options {
                return Err(Refusal::AsteriskNotOptions);
            }
            return Ok(Target {
                form: Form::Asterisk,
                path: None,
                query: None,
                authority: None,
            });
        }
        if raw.first() == Some(&b'/') {
            let (path, query) = path_and_query(raw, options)?;
            return Ok(Target {
                form: Form::Origin,
                path: Some(path),
                query,
                authority: None,
            });
        }
        let (scheme, rest) = if let Some(rest) = strip_ascii_prefix(raw, b"http://") {
            (Scheme::Http, rest)
        } else if let Some(rest) = strip_ascii_prefix(raw, b"https://") {
            (Scheme::Https, rest)
        } else {
            return Err(Refusal::BadTarget);
        };
        if scheme != options.scheme {
            return Err(Refusal::SchemeMismatch);
        }
        let end = rest
            .iter()
            .position(|&byte| byte == b'/' || byte == b'?')
            .unwrap_or(rest.len());
        let authority = rest.get(..end).ok_or(Refusal::BadTarget)?;
        if authority.is_empty() || authority.contains(&b'@') {
            return Err(Refusal::BadTarget);
        }
        let authority = Authority::parse(authority)?;
        let after = rest.get(end..).ok_or(Refusal::BadTarget)?;
        let (path, query) = if after.first() == Some(&b'/') {
            path_and_query(after, options)?
        } else {
            let query = after.strip_prefix(b"?").map(checked_query).transpose()?;
            (CanonicalPath::root(), query)
        };
        Ok(Target {
            form: Form::Absolute,
            path: Some(path),
            query,
            authority: Some(authority),
        })
    }
}

/// `bytes` after `prefix`, compared without regard to ASCII case.
fn strip_ascii_prefix<'a>(bytes: &'a [u8], prefix: &[u8]) -> Option<&'a [u8]> {
    let head = bytes.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        bytes.get(prefix.len()..)
    } else {
        None
    }
}

/// An origin-form path and its query.
fn path_and_query(
    raw: &[u8],
    options: &Options,
) -> Result<(CanonicalPath, Option<String>), Refusal> {
    let (path, query) = match raw.iter().position(|&byte| byte == b'?') {
        Some(at) => (
            raw.get(..at).ok_or(Refusal::BadTarget)?,
            Some(raw.get(at.saturating_add(1)..).ok_or(Refusal::BadTarget)?),
        ),
        None => (raw, None),
    };
    let path = CanonicalPath::parse(path, &options.path()).map_err(Refusal::Path)?;
    let query = query.map(checked_query).transpose()?;
    Ok((path, query))
}

/// A query, raw: every byte visible ASCII and none of them `#`.
fn checked_query(query: &[u8]) -> Result<String, Refusal> {
    if !query.iter().all(|&byte| is_query_byte(byte)) {
        return Err(Refusal::BadQuery);
    }
    text(query)
}

/// One field line: `name ":" OWS value OWS`. `None` for a field dropped for
/// its name.
fn field_line(line: &[u8], alias: AliasNames) -> Result<Option<Field>, Refusal> {
    if line.first().copied().is_some_and(is_ows) {
        return Err(Refusal::ObsFold);
    }
    let colon = line
        .iter()
        .position(|&byte| byte == b':')
        .ok_or(Refusal::BadFieldName)?;
    let name = line.get(..colon).ok_or(Refusal::BadFieldName)?;
    if !is_token(name) {
        return Err(Refusal::BadFieldName);
    }
    let value = trim_ows(line.get(colon.saturating_add(1)..).unwrap_or(&[]));
    if !value.iter().all(|&byte| is_field_byte(byte)) {
        return Err(Refusal::BadFieldValue);
    }
    if name.iter().any(|&byte| byte == b'_' || byte == b'.') {
        return match alias {
            AliasNames::Reject => Err(Refusal::AliasName),
            AliasNames::Drop => Ok(None),
        };
    }
    let mut lower = String::new();
    lower
        .try_reserve(name.len())
        .map_err(|_| Refusal::Exhausted)?;
    for &byte in name {
        lower.push(char::from(byte.to_ascii_lowercase()));
    }
    let mut owned = Vec::new();
    owned
        .try_reserve(value.len())
        .map_err(|_| Refusal::Exhausted)?;
    owned.extend_from_slice(value);
    Ok(Some(Field {
        name: lower,
        value: owned,
    }))
}

/// The values of every field named `name`.
fn values<'a>(fields: &'a [Field], name: &'a str) -> impl Iterator<Item = &'a [u8]> {
    fields
        .iter()
        .filter(move |field| field.name == name)
        .map(|field| field.value.as_slice())
}

/// The host a request is for.
fn authority(
    fields: &[Field],
    version: Version,
    target: &Target,
    options: &Options,
) -> Result<Authority, Refusal> {
    let mut hosts = values(fields, "host");
    let first = hosts.next();
    if hosts.next().is_some() {
        return Err(Refusal::DuplicateHost);
    }
    let authority = match (first, version) {
        (Some(value), _) => Authority::parse(value)?,
        (None, Version::Http10) => options.default_host.clone().ok_or(Refusal::MissingHost)?,
        (None, Version::Http11) => return Err(Refusal::MissingHost),
    };
    if let Some(named) = &target.authority
        && !named.same_as(&authority, options.scheme.default_port())
    {
        return Err(Refusal::HostMismatch);
    }
    if let (Some(expected), Some(port)) = (options.host_port, authority.port)
        && port != expected
    {
        return Err(Refusal::HostPort);
    }
    Ok(authority)
}

/// A `Content-Length` value: 1 to 18 digits.
fn content_length(value: &[u8]) -> Result<u64, Refusal> {
    if value.is_empty() || value.len() > LENGTH_DIGITS {
        return Err(Refusal::BadContentLength);
    }
    let mut length: u64 = 0;
    for &digit in value {
        if !digit.is_ascii_digit() {
            return Err(Refusal::BadContentLength);
        }
        length = length
            .checked_mul(10)
            .and_then(|length| length.checked_add(u64::from(digit.wrapping_sub(b'0'))))
            .ok_or(Refusal::BadContentLength)?;
    }
    Ok(length)
}

/// The body's framing (RFC 9112 §6.3), the strict branch at every point
/// (`docs/PROTOCOLS.md` §2.2).
fn framing(fields: &[Field], version: Version, options: &Options) -> Result<Framing, Refusal> {
    let mut lengths = values(fields, "content-length");
    let length = lengths.next();
    if lengths.next().is_some() {
        return Err(Refusal::DuplicateContentLength);
    }
    let mut codings = values(fields, "transfer-encoding");
    let coding = codings.next();
    let framing = match (coding, length) {
        (Some(_), _) if version == Version::Http10 => {
            return Err(Refusal::TransferEncodingOnHttp10);
        }
        (Some(_), Some(_)) => return Err(Refusal::ContentLengthWithTransferEncoding),
        (Some(coding), None) => {
            if codings.next().is_some() {
                return Err(Refusal::BadTransferEncoding);
            }
            if coding == b"chunked" {
                Framing::Chunked
            } else if is_token(coding) && !coding.eq_ignore_ascii_case(b"chunked") {
                return Err(Refusal::UnknownTransferCoding);
            } else {
                return Err(Refusal::BadTransferEncoding);
            }
        }
        (None, Some(length)) => Framing::Length(content_length(length)?),
        (None, None) => Framing::None,
    };
    if let Framing::Length(length) = framing
        && length > options.limits.body
    {
        return Err(Refusal::BodyTooLarge);
    }
    Ok(framing)
}

/// The tokens `Connection` lists, lower case.
fn connection_names(fields: &[Field]) -> Result<Vec<String>, Refusal> {
    let mut names = Vec::new();
    for value in values(fields, "connection") {
        for element in list(value) {
            if !is_token(element) {
                return Err(Refusal::BadConnection);
            }
            let mut name = text(element)?;
            name.make_ascii_lowercase();
            if PROTECTED.contains(&name.as_str()) || name.starts_with(PROTECTED_PREFIX) {
                return Err(Refusal::ConnectionListsProtected);
            }
            names.try_reserve(1).map_err(|_| Refusal::Exhausted)?;
            names.push(name);
        }
    }
    Ok(names)
}

/// Whether `Expect: 100-continue` asks for an interim response.
fn expect_continue(fields: &[Field], version: Version) -> Result<bool, Refusal> {
    let mut expects = values(fields, "expect");
    let Some(expect) = expects.next() else {
        return Ok(false);
    };
    // A server ignores it from an HTTP/1.0 client (RFC 9110 §10.1.1).
    if version == Version::Http10 {
        return Ok(false);
    }
    if expects.next().is_some() || !expect.eq_ignore_ascii_case(b"100-continue") {
        return Err(Refusal::ExpectationFailed);
    }
    Ok(true)
}

/// The head's semantics, once its lines are read.
fn finish(
    method: Method,
    version: Version,
    target: Target,
    mut fields: Vec<Field>,
    options: &Options,
) -> Result<RequestHead, Refusal> {
    let authority = authority(&fields, version, &target, options)?;
    let framing = framing(&fields, version, options)?;
    let expect_continue = expect_continue(&fields, version)?;
    let listed = connection_names(&fields)?;
    let close = listed.iter().any(|name| name == "close");
    let keep_alive = listed.iter().any(|name| name == "keep-alive");
    let persist = match version {
        Version::Http11 => !close,
        Version::Http10 => keep_alive && !close,
    };
    let te_trailers = values(&fields, "te")
        .flat_map(list)
        .any(|coding| coding.eq_ignore_ascii_case(b"trailers"));
    fields.retain(|field| {
        !NOT_PASSED.contains(&field.name.as_str()) && !listed.contains(&field.name)
    });
    Ok(RequestHead {
        method,
        version,
        form: target.form,
        path: target.path,
        query: target.query,
        authority,
        fields,
        framing,
        persist,
        expect_continue,
        te_trailers,
    })
}
