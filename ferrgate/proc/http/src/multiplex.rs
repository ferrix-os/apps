//! HTTP/2 and HTTP/3 fields at the [`crate::exchange`] boundary.
//!
//! The HTTP/3 field validator implements the common RFC 9113 §8.2–8.3
//! and RFC 9114 §4.2–4.3 checks. The two codecs deliver the same [`Field`]
//! type. Build a canonical head directly from the validated values. There
//! is no intermediate HTTP/1 request line, status line or header block.
//!
//! A [`RequestHead`] is for local routing and the HTTP/1.1 upstream writer.
//! It has no compression flags. A future compressed upstream must keep
//! the original never-indexed flags separately, including across cookie
//! joining. Every application-supplied response field is sent as a
//! never-indexed literal. Only fields generated here may enter a table.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use ferrgate_hpack::Field;
use ferrgate_http1::{
    Authority, Field as Header, Form, Framing, HttpDate, Limits, Method, RequestHead, Version,
    response::NEVER_SENT,
};
use ferrgate_http3::{Error, Section, validate};
use ferrgate_pathrules::CanonicalPath;

use crate::exchange::Ready;

/// Map a complete request field section to the exchange. The status on
/// failure is for the codec, which also enforces its stream error rules.
///
/// A missing Content-Length maps to [`Framing::None`]. The stream can
/// still carry DATA. Before forwarding, check a declared length against
/// the actual body, and supply the gathered length for a body without a
/// declaration. `version` describes the upstream form, never the wire.
pub fn request(fields: &[Field]) -> Result<RequestHead, u16> {
    let section = Section::Request {
        extended_connect: false,
    };
    let meta = validate(section, fields).map_err(status)?;
    let method = match value(fields, b":method").ok_or(400_u16)? {
        b"GET" => Method::Get,
        b"HEAD" => Method::Head,
        b"POST" => Method::Post,
        b"PUT" => Method::Put,
        b"PATCH" => Method::Patch,
        b"DELETE" => Method::Delete,
        b"OPTIONS" => Method::Options,
        b"TRACE" | b"CONNECT" => return Err(501),
        raw => Method::Other(text(raw)?),
    };
    // These are TLS listeners. The upstream scheme and forwarding
    // metadata must always describe the same request as the client.
    if value(fields, b":scheme") != Some(b"https".as_slice()) {
        return Err(400);
    }
    let raw = value(fields, b":authority")
        .or_else(|| value(fields, b"host"))
        .ok_or(400_u16)?;
    let authority = Authority::parse(raw).map_err(|why| why.status())?;
    if let Some(ip) = authority
        .host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        && ip.parse::<core::net::Ipv6Addr>().is_err()
    {
        return Err(400);
    }
    let target = value(fields, b":path").ok_or(400_u16)?;
    let (form, path, query) = if target == b"*" {
        (Form::Asterisk, None, None)
    } else {
        let mut parts = target.splitn(2, |&b| b == b'?');
        let path = CanonicalPath::parse(parts.next().ok_or(400_u16)?, &Default::default())
            .map_err(|_| 400_u16)?;
        (
            Form::Origin,
            Some(path),
            parts.next().map(text).transpose()?,
        )
    };
    if value(fields, b"content-length").is_some_and(|s| s.len() > 18) {
        return Err(400);
    }
    if meta
        .content_length
        .is_some_and(|n| n > Limits::DEFAULT.body)
    {
        return Err(413);
    }
    let mut head = RequestHead {
        method,
        version: Version::Http11,
        form,
        path,
        query,
        authority,
        fields: Vec::new(),
        framing: meta.content_length.map_or(Framing::None, Framing::Length),
        persist: true,
        expect_continue: false,
        te_trailers: false,
    };
    head.fields.try_reserve(fields.len()).map_err(|_| 503_u16)?;
    for field in fields {
        match field.name.as_slice() {
            [b':', ..]
            | b"host"
            | b"content-length"
            | b"trailer"
            | b"http2-settings"
            | b"proxy-authenticate"
            | b"proxy-authorization" => (),
            b"expect" => {
                if head.expect_continue || !field.value.eq_ignore_ascii_case(b"100-continue") {
                    return Err(417);
                }
                head.expect_continue = true;
            }
            b"te" => head.te_trailers = true,
            b"cookie" => cookie(&mut head.fields, &field.value)?,
            name => head.fields.push(Header {
                name: text(name)?,
                value: field.value.clone(),
            }),
        }
    }
    Ok(head)
}

fn value<'a>(fields: &'a [Field], name: &[u8]) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|f| f.name == name)
        .map(|f| f.value.as_slice())
}

fn text(raw: &[u8]) -> Result<String, u16> {
    core::str::from_utf8(raw)
        .map(String::from)
        .map_err(|_| 400_u16)
}

fn status(error: Error) -> u16 {
    if error == Error::ExcessiveLoad {
        431
    } else {
        400
    }
}

// Cookie is the sole list joined here (RFC 9113 §8.2.3, RFC 9114 §4.2.1).
fn cookie(fields: &mut Vec<Header>, bytes: &[u8]) -> Result<(), u16> {
    if let Some(cookie) = fields.iter_mut().find(|f| f.name == "cookie") {
        let more = bytes.len().saturating_add(2);
        if cookie
            .value
            .len()
            .saturating_add(more)
            .saturating_add(b"cookie".len())
            > Limits::DEFAULT.header_field
        {
            return Err(431);
        }
        cookie.value.try_reserve(more).map_err(|_| 503_u16)?;
        cookie.value.extend_from_slice(b"; ");
        cookie.value.extend_from_slice(bytes);
    } else {
        fields.push(Header {
            name: String::from("cookie"),
            value: bytes.to_vec(),
        });
    }
    Ok(())
}

/// Validate a complete trailer section before dropping it. No current
/// router forwards trailers, and they never change a routed head.
pub fn trailers(fields: &[Field]) -> Result<(), u16> {
    validate(Section::Trailers, fields).map_err(status)?;
    if fields.iter().any(|f| {
        matches!(
            f.name.as_slice(),
            b"expect"
                | b"content-type"
                | b"content-encoding"
                | b"content-range"
                | b"proxy-authenticate"
                | b"www-authenticate"
                | b"http2-settings"
        )
    }) {
        return Err(400);
    }
    Ok(())
}

/// Encode a ready response as fields, including its known length for
/// HEAD, and a single Date when the guest clock is available. The codec
/// still suppresses DATA for `head_only` and bodyless statuses. A malformed
/// local answer fails with 500 before any fields leave this function.
pub fn response(ready: &Ready, date: HttpDate) -> Result<Vec<Field>, u16> {
    let answer = &ready.response;
    let mut length = ready.body.length();
    let no_length = answer.status < 200 || matches!(answer.status, 204 | 304);
    if no_length && length.is_some_and(|n| n != 0) {
        return Err(500);
    }

    let mut fields = Vec::new();
    if answer.fields.len() > Limits::DEFAULT.header_count {
        return Err(500);
    }
    fields
        .try_reserve(answer.fields.len().saturating_add(3))
        .map_err(|_| 503_u16)?;
    fields.push(Field::new(":status", answer.status.to_string()));
    if date.known() {
        fields.push(Field::new("date", date.as_bytes().as_slice()));
    }
    let mut budget = Limits::DEFAULT.header_section;
    for header in &answer.fields {
        let name = header.name.as_str();
        // The proxy parser carries a HEAD representation length as
        // metadata. Never allocate a dummy representation or allow a
        // second length, even when both values agree.
        if name == "content-length" && ready.head_only && length.is_none() && !no_length {
            if header.value.is_empty() || !header.value.iter().all(u8::is_ascii_digit) {
                return Err(500);
            }
            length = Some(
                core::str::from_utf8(&header.value)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or(500_u16)?,
            );
            continue;
        }
        // These are generated by the codec or restricted to a hop.
        // An arbitrary route header must not create another framing.
        if name.starts_with(':')
            || matches!(
                name,
                "host"
                    | "date"
                    | "content-length"
                    | "trailer"
                    | "http2-settings"
                    | "proxy-authorization"
                    | "proxy-authenticate"
            )
        {
            return Err(500);
        }
        if NEVER_SENT.contains(&name) {
            continue;
        }
        let size = ferrgate_hpack::field::field_size(name.len(), header.value.len());
        budget = budget.checked_sub(size).ok_or(500_u16)?;
        fields.push(Field {
            name: name.as_bytes().to_vec(),
            value: header.value.clone(),
            never_indexed: true,
        });
    }
    if !no_length && let Some(n) = length {
        fields.push(Field::new("content-length", n.to_string()));
    }
    validate(
        Section::Response {
            head: ready.head_only,
            connect: false,
        },
        &fields,
    )
    .map_err(|_| 500_u16)?;
    Ok(fields)
}

#[cfg(test)]
mod tests;
