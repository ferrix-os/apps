//! Who the client is, as the upstream is told (`docs/ROUTING.md` §5.2).
//!
//! Incoming, every field that claims to say who the client is, or what
//! ferrgate saw of its certificate, is removed: `Forwarded` (RFC 7239),
//! `X-Forwarded-*`, `X-Real-IP`, `X-Client-Cert*`. A client that writes
//! `X-Forwarded-For: 10.0.0.1` is not believed. Only a peer in the listener's
//! `trusted_proxies` keeps `Forwarded` and `X-Forwarded-For`, which ferrgate
//! then appends to; the MVP's configuration names no trusted proxy.
//!
//! Outgoing, ferrgate sets `Forwarded: for=...;proto=...;host=...` and
//! `X-Forwarded-For`, `-Proto`, `-Host` and `-Port`, each from what it knows
//! itself: the connection's peer address, the listener's scheme, the
//! request's `Host`.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::net::IpAddr;

use ferrgate_http1::{Field, Refusal};

/// Whether a field is one ferrgate sets or strips about the client.
#[must_use]
pub fn is_forwarding(name: &str) -> bool {
    matches!(name, "forwarded" | "x-real-ip" | "via")
        || name.starts_with("x-forwarded-")
        || name.starts_with("x-client-cert")
}

/// What ferrgate knows of the client and the request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    /// The connection's peer address.
    pub address: IpAddr,
    /// Whether the client spoke TLS to ferrgate.
    pub tls: bool,
    /// The request's host, as `Host` named it, without its port.
    pub host: String,
    /// The listener's port.
    pub port: u16,
    /// Whether the peer is one of the listener's trusted proxies.
    pub trusted: bool,
}

/// The fields of a request going upstream: the incoming ones without any
/// forwarding field (but a trusted peer's `Forwarded` and `X-Forwarded-For`
/// chains, appended to), then ferrgate's own.
///
/// # Errors
///
/// [`Refusal::Exhausted`] when memory is short.
pub fn upstream_fields(incoming: &[Field], client: &Client) -> Result<Vec<Field>, Refusal> {
    let mut out: Vec<Field> = Vec::new();
    let mut forwarded_chain: Option<Vec<u8>> = None;
    let mut for_chain: Option<Vec<u8>> = None;
    for field in incoming {
        if !is_forwarding(&field.name) {
            out.try_reserve(1).map_err(|_| Refusal::Exhausted)?;
            out.push(field.clone());
            continue;
        }
        if !client.trusted {
            continue;
        }
        let chain = match field.name.as_str() {
            "forwarded" => &mut forwarded_chain,
            "x-forwarded-for" => &mut for_chain,
            _ => continue,
        };
        let joined = chain.get_or_insert_with(Vec::new);
        if !joined.is_empty() {
            joined.extend_from_slice(b", ");
        }
        joined.extend_from_slice(&field.value);
    }
    let address = address_text(client.address);
    let proto = if client.tls { "https" } else { "http" };

    let mut forwarded = forwarded_chain.unwrap_or_default();
    if !forwarded.is_empty() {
        forwarded.extend_from_slice(b", ");
    }
    let mut element = String::new();
    let for_value = match client.address {
        IpAddr::V4(_) => address.clone(),
        // RFC 7239 §6: an IPv6 address in brackets, quoted.
        IpAddr::V6(_) => alloc::format!("\"[{address}]\""),
    };
    let _ = write!(
        element,
        "for={for_value};proto={proto};host={}",
        quoted_if_needed(&client.host)
    );
    forwarded.extend_from_slice(element.as_bytes());

    let mut for_list = for_chain.unwrap_or_default();
    if !for_list.is_empty() {
        for_list.extend_from_slice(b", ");
    }
    for_list.extend_from_slice(address.as_bytes());

    let mut port = String::new();
    let _ = write!(port, "{}", client.port);
    for (name, value) in [
        ("forwarded", forwarded),
        ("x-forwarded-for", for_list),
        ("x-forwarded-proto", proto.as_bytes().to_vec()),
        ("x-forwarded-host", client.host.as_bytes().to_vec()),
        ("x-forwarded-port", port.into_bytes()),
    ] {
        out.try_reserve(1).map_err(|_| Refusal::Exhausted)?;
        out.push(Field {
            name: name.into(),
            value,
        });
    }
    Ok(out)
}

/// An address as text: dotted for IPv4, RFC 5952's form for IPv6.
fn address_text(address: IpAddr) -> String {
    let mut text = String::new();
    let _ = write!(text, "{address}");
    text
}

/// A `Forwarded` value: a token as it is, anything else quoted (RFC 7239
/// §4), as a host with a port is.
fn quoted_if_needed(value: &str) -> String {
    if !value.is_empty() && ferrgate_http1::syntax::is_token(value.as_bytes()) {
        return value.into();
    }
    let mut out = String::from("\"");
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            out.push('\\');
        }
        out.push(character);
    }
    out.push('"');
    out
}
