//! `Host`, and an absolute-form target's authority (RFC 9110 §7.2, RFC 3986
//! §3.2): a host and an optional port, never a userinfo.
//!
//! A name is lower-cased and loses one trailing dot; it must be letters,
//! digits and hyphens in labels of 1 to 63 bytes, at most 253 in all, which
//! takes IPv4 literals and IDNs in their A-label form only. An IPv6 literal
//! is in brackets. A port is 1 to 5 digits, at most 65535.

use alloc::string::String;
use core::fmt;

use crate::refusal::Refusal;

/// A host and an optional port.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Authority {
    /// The host, lower case, with no trailing dot; an IPv6 literal with its
    /// brackets.
    pub host: String,
    /// The port, when one was given.
    pub port: Option<u16>,
}

/// The longest name: 253 bytes.
const NAME_MAX: usize = 253;
/// The longest label: 63 bytes.
const LABEL_MAX: usize = 63;
/// The longest IPv6 literal inside its brackets.
const IPV6_MAX: usize = 45;

impl Authority {
    /// Read `bytes`, a `Host` value or an authority.
    ///
    /// # Errors
    ///
    /// [`Refusal::BadHost`] for anything that is not a host and an optional
    /// port.
    pub fn parse(bytes: &[u8]) -> Result<Authority, Refusal> {
        let (host, port) = if let Some(inner) = bytes.strip_prefix(b"[") {
            let close = inner
                .iter()
                .position(|&byte| byte == b']')
                .ok_or(Refusal::BadHost)?;
            let literal = inner.get(..close).ok_or(Refusal::BadHost)?;
            let after = inner
                .get(close.saturating_add(1)..)
                .ok_or(Refusal::BadHost)?;
            (ipv6(literal)?, after)
        } else {
            let colon = bytes
                .iter()
                .position(|&byte| byte == b':')
                .unwrap_or(bytes.len());
            let name = bytes.get(..colon).ok_or(Refusal::BadHost)?;
            let after = bytes.get(colon..).ok_or(Refusal::BadHost)?;
            (reg_name(name)?, after)
        };
        let port = match port {
            [] => None,
            [b':', digits @ ..] => Some(parse_port(digits)?),
            _ => return Err(Refusal::BadHost),
        };
        Ok(Authority { host, port })
    }

    /// The port, or `default` when none was given.
    #[must_use]
    pub fn port_or(&self, default: u16) -> u16 {
        self.port.unwrap_or(default)
    }

    /// Whether it names the same host and port as `other`, a missing port
    /// being `default`.
    #[must_use]
    pub fn same_as(&self, other: &Authority, default: u16) -> bool {
        self.host == other.host && self.port_or(default) == other.port_or(default)
    }
}

impl fmt::Display for Authority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

/// A port: 1 to 5 digits, at most 65535.
fn parse_port(digits: &[u8]) -> Result<u16, Refusal> {
    if digits.is_empty() || digits.len() > 5 {
        return Err(Refusal::BadHost);
    }
    let mut value: u32 = 0;
    for &digit in digits {
        if !digit.is_ascii_digit() {
            return Err(Refusal::BadHost);
        }
        value = value
            .saturating_mul(10)
            .saturating_add(u32::from(digit.wrapping_sub(b'0')));
    }
    u16::try_from(value).map_err(|_| Refusal::BadHost)
}

/// A registered name or an IPv4 literal, lower case, one trailing dot gone.
fn reg_name(bytes: &[u8]) -> Result<String, Refusal> {
    let name = bytes.strip_suffix(b".").unwrap_or(bytes);
    if name.is_empty() || name.len() > NAME_MAX {
        return Err(Refusal::BadHost);
    }
    for label in name.split(|&byte| byte == b'.') {
        let good = !label.is_empty()
            && label.len() <= LABEL_MAX
            && label
                .iter()
                .all(|&byte| byte.is_ascii_alphanumeric() || byte == b'-')
            && label.first() != Some(&b'-')
            && label.last() != Some(&b'-');
        if !good {
            return Err(Refusal::BadHost);
        }
    }
    let mut host = String::new();
    host.try_reserve(name.len())
        .map_err(|_| Refusal::Exhausted)?;
    for &byte in name {
        host.push(char::from(byte.to_ascii_lowercase()));
    }
    Ok(host)
}

/// An IPv6 literal, its brackets put back, lower case.
fn ipv6(literal: &[u8]) -> Result<String, Refusal> {
    let good = literal.len() >= 2
        && literal.len() <= IPV6_MAX
        && literal.contains(&b':')
        && literal
            .iter()
            .all(|&byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.');
    if !good {
        return Err(Refusal::BadHost);
    }
    let mut host = String::new();
    host.try_reserve(literal.len().saturating_add(2))
        .map_err(|_| Refusal::Exhausted)?;
    host.push('[');
    for &byte in literal {
        host.push(char::from(byte.to_ascii_lowercase()));
    }
    host.push(']');
    Ok(host)
}
