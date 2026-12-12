//! HTTP semantics after QPACK decompression and before encoding (RFC 9114 §4).

use crate::{Error, Field};
use ferrgate_http1::{
    Authority, Limits,
    syntax::{is_field_byte, is_token, trim_ows},
};
use ferrgate_pathrules::CanonicalPath;

/// Context for field validation. Extended CONNECT is opt-in and must have
/// been permitted by the server's own settings.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Section {
    /// A request's first HEADERS.
    Request {
        /// Whether the server advertised SETTINGS_ENABLE_CONNECT_PROTOCOL.
        extended_connect: bool,
    },
    /// An informational or final response's HEADERS.
    Response {
        /// Whether the associated request used HEAD.
        head: bool,
        /// Whether the associated request used CONNECT.
        connect: bool,
    },
    /// A final trailer section, which cannot carry pseudo-fields.
    Trailers,
}

/// Semantics used for sequencing and DATA accounting. The validated fields
/// retain their order and never-indexed flags.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Metadata {
    /// Response status, absent in requests and trailers.
    pub status: Option<u16>,
    /// Declared length, which can describe a hypothetical GET for HEAD/304.
    pub content_length: Option<u64>,
    /// True for responses without content.
    pub no_content: bool,
    /// CONNECT request or successful CONNECT response. Tunnel data may follow.
    pub tunnel: bool,
}

#[derive(Default)]
struct Head<'a> {
    method: Option<&'a [u8]>,
    scheme: Option<&'a [u8]>,
    path: Option<&'a [u8]>,
    authority: Option<&'a [u8]>,
    host: Option<&'a [u8]>,
    protocol: Option<&'a [u8]>,
    status: Option<&'a [u8]>,
    length: Option<u64>,
    regular: bool,
}

/// Validate a decoded field section. Route policy, such as whether to
/// implement CONNECT at all, stays with the exchange. A syntactically valid
/// CONNECT does not authorize creation of a tunnel.
pub fn validate(section: Section, fields: &[Field]) -> Result<Metadata, Error> {
    let limits = Limits::DEFAULT;
    let (count, bytes) = if section == Section::Trailers {
        (limits.trailer_count, limits.trailer_section)
    } else {
        (limits.header_count, limits.header_section)
    };
    if fields.len() > count {
        return Err(Error::ExcessiveLoad);
    }
    let mut budget = bytes;
    let mut head = Head::default();
    for field in fields {
        budget = budget
            .checked_sub(field.size())
            .ok_or(Error::ExcessiveLoad)?;
        let name = field.name.as_slice();
        let value = field.value.as_slice();
        if value.len().saturating_add(name.len()) > limits.header_field {
            return Err(Error::ExcessiveLoad);
        }
        if !value.iter().copied().all(is_field_byte) || trim_ows(value) != value {
            return Err(Error::Message);
        }
        if name.starts_with(b":") {
            if head.regular || section == Section::Trailers {
                return Err(Error::Message);
            }
            head.pseudo(section, name, value)?;
        } else {
            head.regular = true;
            head.field(section, name, value)?;
        }
    }

    match section {
        Section::Request { extended_connect } => head.request(extended_connect),
        Section::Response {
            head: is_head,
            connect,
        } => head.response(is_head, connect),
        Section::Trailers => Ok(Metadata::default()),
    }
}

fn once<T>(slot: &mut Option<T>, value: T) -> Result<(), Error> {
    if slot.replace(value).is_some() {
        Err(Error::Message)
    } else {
        Ok(())
    }
}

impl<'a> Head<'a> {
    fn pseudo(&mut self, section: Section, name: &[u8], value: &'a [u8]) -> Result<(), Error> {
        if matches!(section, Section::Response { .. }) {
            return if name == b":status" {
                once(&mut self.status, value)
            } else {
                Err(Error::Message)
            };
        }
        let slot = match name {
            b":method" => &mut self.method,
            b":scheme" => &mut self.scheme,
            b":authority" => &mut self.authority,
            b":path" => &mut self.path,
            b":protocol" => &mut self.protocol,
            _ => return Err(Error::Message),
        };
        once(slot, value)
    }

    fn field(&mut self, section: Section, name: &[u8], value: &'a [u8]) -> Result<(), Error> {
        if !is_token(name)
            || name
                .iter()
                .any(|b| b.is_ascii_uppercase() || matches!(b, b'_' | b'.'))
        {
            return Err(Error::Message);
        }
        match name {
            b"connection" | b"keep-alive" | b"proxy-connection" | b"transfer-encoding"
            | b"upgrade" => Err(Error::Message),
            b"te"
                if !matches!(section, Section::Request { .. })
                    || !value.eq_ignore_ascii_case(b"trailers") =>
            {
                Err(Error::Message)
            }
            b"host"
            | b"content-length"
            | b"trailer"
            | b"authorization"
            | b"proxy-authorization"
            | b"cookie"
            | b"set-cookie"
                if section == Section::Trailers =>
            {
                Err(Error::Message)
            }
            b"host" => once(&mut self.host, value),
            b"content-length" => once(&mut self.length, decimal(value)?),
            _ => Ok(()),
        }
    }

    fn request(&self, extended_connect: bool) -> Result<Metadata, Error> {
        let method = self.method.ok_or(Error::Message)?;
        if !is_token(method) || method.len() > Limits::DEFAULT.method {
            return Err(Error::Message);
        }
        if let (Some(host), Some(authority)) = (self.host, self.authority)
            && host != authority
        {
            return Err(Error::Message);
        }
        let authority = self.authority.or(self.host).ok_or(Error::Message)?;
        let parsed = Authority::parse(authority).map_err(|_| Error::Message)?;
        let tunnel = method == b"CONNECT";
        if tunnel && (self.authority.is_none() || self.length.is_some()) {
            return Err(Error::Message);
        }
        if tunnel && self.protocol.is_none() {
            if self.scheme.is_some() || self.path.is_some() || parsed.port.is_none() {
                return Err(Error::Message);
            }
        } else {
            if let Some(protocol) = self.protocol
                && !(tunnel && extended_connect && is_token(protocol))
            {
                return Err(Error::Message);
            }
            if !matches!(self.scheme, Some(b"http" | b"https")) {
                return Err(Error::Message);
            }
            check_path(method, self.path.ok_or(Error::Message)?)?;
        }
        Ok(Metadata {
            content_length: self.length,
            tunnel,
            ..Metadata::default()
        })
    }

    fn response(&self, head: bool, connect: bool) -> Result<Metadata, Error> {
        let raw = self.status.ok_or(Error::Message)?;
        if raw.len() != 3 {
            return Err(Error::Message);
        }
        let status = u16::try_from(decimal(raw)?).map_err(|_| Error::Message)?;
        if !(100..=599).contains(&status) || status == 101 {
            return Err(Error::Message);
        }
        let tunnel = connect && (200..300).contains(&status);
        if (status < 200 || status == 204 || tunnel) && self.length.is_some() {
            return Err(Error::Message);
        }
        if status == 205 && self.length.is_some_and(|n| n != 0) {
            return Err(Error::Message);
        }
        Ok(Metadata {
            status: Some(status),
            content_length: self.length,
            no_content: head || status < 200 || matches!(status, 204 | 205 | 304),
            tunnel,
        })
    }
}

fn check_path(method: &[u8], raw: &[u8]) -> Result<(), Error> {
    if method == b"OPTIONS" && raw == b"*" {
        return Ok(());
    }
    if raw.len() > Limits::DEFAULT.request_target
        || raw.iter().any(|b| !b.is_ascii_graphic() || *b == b'#')
    {
        return Err(Error::Message);
    }
    let path = raw.split(|b| *b == b'?').next().ok_or(Error::Message)?;
    CanonicalPath::parse(path, &Default::default()).map_err(|_| Error::Message)?;
    Ok(())
}

fn decimal(bytes: &[u8]) -> Result<u64, Error> {
    if bytes.is_empty() {
        return Err(Error::Message);
    }
    bytes.iter().try_fold(0_u64, |total, &byte| {
        if !byte.is_ascii_digit() {
            return Err(Error::Message);
        }
        total
            .checked_mul(10)
            .and_then(|n| n.checked_add(u64::from(byte.wrapping_sub(b'0'))))
            .ok_or(Error::Message)
    })
}
