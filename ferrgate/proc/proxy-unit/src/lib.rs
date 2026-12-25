//! `fg-proxy` as a unit of the service (`docs/PROCESSES.md` §4.1, §4.2):
//! `fg-http` hands it a request for a proxied route on their channel, and
//! it answers with the client's whole response, made by d11t's
//! `ferrgate-proxy` from the upstream's. Its upstream connections are
//! `fg-net`'s, asked for on the `sock` link and to the plan's upstreams
//! alone.
//!
//! The channel's wire, each side reading the other's bytes as hostile:
//!
//! ```text
//! request  0x50, its id (u64, fg-http's `StreamId`: connection and stream),
//!          flags (1 TLS, 2 HEAD,
//!          4 HTTP/1.0), persist (0 keep-alive,
//!          1 HTTP/1.0 keep-alive, 2 close), the peer's address (16) and
//!          whether it is IPv6 (1), the listener's port (u16), the host's
//!          length (u8) and the host, then the request: its head written
//!          again by ferrgate from fg-http's canonical reading, never the
//!          client's bytes, then its body, gathered whole by fg-http and
//!          framed by its length
//! answer   0x51, the request's id (u64), flags (1 close the client), the
//!          response's length (u32)
//! chunk    0x52, the request's id (u64), then up to CHUNK bytes of the
//!          response
//! cancel   0x53, the id (u64) of a request whose client is gone: no answer
//!          is wanted, and one already on its way is dropped
//! ```
//!
//! Requests are concurrent: fg-http sends each and goes on with its other
//! connections, and fg-proxy answers each when its upstream has; one
//! answer's messages are written together, never interleaved with another's.
//!
//! ```text
//! ```
//!
//! `fg-proxy` reads the request again with the strict parser: a compromised
//! `fg-http` can send it nothing a client could not.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ferrgate_http1::response::{Persist, Policy};
use ferrgate_http1::{Event, Framing, Options, RequestHead, RequestParser};
use ferrgate_proxy::exchange::ClientSide;
use ferrgate_proxy::forward::Client;
use ferrgate_proxy::request::{BodyWriter, Upstream, write_head};

/// The most response bytes in one chunk message.
pub const CHUNK: usize = 60_000;
/// The longest response `fg-http` takes back.
pub const MOST_RESPONSE: u32 = 16_777_216;
/// The longest request message.
pub const MOST_REQUEST: usize = 65_536;

const REQUEST: u8 = 0x50;
const ANSWER: u8 = 0x51;
const BODY: u8 = 0x52;
const CANCEL: u8 = 0x53;

/// A message that is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused;

/// A request for the upstream, as `fg-http` hands it over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Its id, which its answer carries.
    pub id: u64,
    /// Who the client is.
    pub client: Client,
    /// How the client's connection is answered.
    pub side: ClientSide,
    /// The request, written by ferrgate.
    pub bytes: Vec<u8>,
}

/// `fg-http`'s side: nobody waits for request `id`'s answer any more.
#[must_use]
pub fn cancel(id: u64) -> Vec<u8> {
    let mut out = alloc::vec![CANCEL];
    out.extend_from_slice(&id.to_le_bytes());
    out
}

/// The request a message gives up, if that is what it does.
#[must_use]
pub fn read_cancel(message: &[u8]) -> Option<u64> {
    let id = message.strip_prefix(&[CANCEL])?.try_into().ok()?;
    Some(u64::from_le_bytes(id))
}

/// `fg-http`'s side: the request message for `head` and its whole `body`
/// (empty for none) from the client at `peer`.
///
/// # Errors
///
/// [`Refused`] for a request that cannot be written.
pub fn request(
    id: u64,
    head: &RequestHead,
    body: &[u8],
    peer: &ferrgate_proto::Endpoint,
    tls: bool,
    persist: Persist,
) -> Result<Vec<u8>, Refused> {
    let host = &head.authority.host;
    let mut out = Vec::new();
    out.push(REQUEST);
    out.extend_from_slice(&id.to_le_bytes());
    out.push(
        u8::from(tls)
            | u8::from(head.method == ferrgate_http1::Method::Head).wrapping_shl(1)
            | u8::from(head.version == ferrgate_http1::Version::Http10).wrapping_shl(2),
    );
    out.push(match persist {
        Persist::KeepAlive => 0,
        Persist::KeepAlive10 => 1,
        Persist::Close => 2,
    });
    out.extend_from_slice(&peer.address);
    out.push(u8::from(peer.v6));
    out.extend_from_slice(&(if tls { 443_u16 } else { 80 }).to_le_bytes());
    out.push(u8::try_from(host.len()).map_err(|_| Refused)?);
    out.extend_from_slice(host.as_bytes());
    let authority = alloc::format!("{}", head.authority);
    // The body, gathered whole by fg-http, goes with its length.
    let framing = if body.is_empty() {
        Framing::None
    } else {
        Framing::Length(u64::try_from(body.len()).map_err(|_| Refused)?)
    };
    ferrgate_http1::upstream::write_head(head, &authority, &[], framing, &mut out)
        .map_err(|_| Refused)?;
    out.extend_from_slice(body);
    if out.len() > MOST_REQUEST {
        return Err(Refused);
    }
    Ok(out)
}

/// Bytes read in order, each length checked.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], Refused> {
        let (head, rest) = self.0.split_at_checked(length).ok_or(Refused)?;
        self.0 = rest;
        Ok(head)
    }

    fn byte(&mut self) -> Result<u8, Refused> {
        self.take(1)?.first().copied().ok_or(Refused)
    }
}

/// `fg-proxy`'s side: the request message read. The client is never a
/// trusted proxy: that is the plan's to say, not `fg-http`'s.
///
/// # Errors
///
/// [`Refused`] for anything that is not a request message.
pub fn read_request(bytes: &[u8]) -> Result<Request, Refused> {
    if bytes.len() > MOST_REQUEST {
        return Err(Refused);
    }
    let mut input = In(bytes);
    if input.byte()? != REQUEST {
        return Err(Refused);
    }
    let id: [u8; 8] = input.take(8)?.try_into().map_err(|_| Refused)?;
    let flags = input.byte()?;
    if flags > 7 {
        return Err(Refused);
    }
    let persist = match input.byte()? {
        0 => Persist::KeepAlive,
        1 => Persist::KeepAlive10,
        2 => Persist::Close,
        _ => return Err(Refused),
    };
    let address: [u8; 16] = input.take(16)?.try_into().map_err(|_| Refused)?;
    let address = match input.byte()? {
        0 => {
            let [a, b, c, d, rest @ ..] = address;
            if rest.iter().any(|&byte| byte != 0) {
                return Err(Refused);
            }
            IpAddr::V4(Ipv4Addr::new(a, b, c, d))
        }
        1 => IpAddr::V6(Ipv6Addr::from(address)),
        _ => return Err(Refused),
    };
    let port: [u8; 2] = input.take(2)?.try_into().map_err(|_| Refused)?;
    let length = usize::from(input.byte()?);
    let host = core::str::from_utf8(input.take(length)?).map_err(|_| Refused)?;
    let tls = flags & 1 != 0;
    Ok(Request {
        id: u64::from_le_bytes(id),
        client: Client {
            address,
            tls,
            host: String::from(host),
            port: u16::from_le_bytes(port),
            trusted: false,
        },
        side: ClientSide {
            tls,
            http10: flags & 4 != 0,
            head_request: flags & 2 != 0,
            persist,
            policy: Policy::DEFAULT,
        },
        bytes: input.0.to_vec(),
    })
}

/// Why a request does not go up: the status the client gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status(pub u16);

/// The upstream request for `request`: its head written by
/// `ferrgate-proxy` from the request read again strictly, the forwarding
/// fields ferrgate's own, its body re-framed.
///
/// # Errors
///
/// The status for a request that does not read, or does not write.
pub fn upstream_request(request: &Request, upstream: &Upstream) -> Result<Vec<u8>, Status> {
    let (head, body) = read_again(&request.bytes)?;
    let mut out = Vec::new();
    let framing = write_head(&head, upstream, &request.client, &mut out)
        .map_err(|refusal| Status(refusal.status()))?;
    if framing != Framing::None {
        let mut writer = BodyWriter::new(framing);
        writer
            .data(&body, &mut out)
            .and_then(|()| writer.end(&mut out))
            .map_err(|_| Status(400))?;
    }
    Ok(out)
}

/// The request's head and body, read with the strict parser.
fn read_again(bytes: &[u8]) -> Result<(RequestHead, Vec<u8>), Status> {
    let mut parser = RequestParser::new(Options::default());
    let mut rest = bytes;
    let mut head = None;
    let mut body = Vec::new();
    loop {
        let (taken, event) = parser.advance(rest);
        match event {
            Event::Head(read) => head = Some(*read),
            Event::Data(data) => body.extend_from_slice(data),
            Event::End => break,
            Event::NeedMore => return Err(Status(400)),
            Event::Refused(refusal) => return Err(Status(refusal.status())),
        }
        rest = rest.get(taken..).unwrap_or_default();
    }
    Ok((head.ok_or(Status(400))?, body))
}

/// The answer's first message: the request's id, whether to close the
/// client, the response's length.
#[must_use]
pub fn answer(id: u64, close_client: bool, length: u32) -> [u8; 14] {
    let [a, b, c, d, e, f, g, h] = id.to_le_bytes();
    let [i, j, k, l] = length.to_le_bytes();
    [
        ANSWER,
        a,
        b,
        c,
        d,
        e,
        f,
        g,
        h,
        u8::from(close_client),
        i,
        j,
        k,
        l,
    ]
}

/// A chunk message of the answer to `id`: `bytes`, at most [`CHUNK`] of
/// them.
#[must_use]
pub fn chunk(id: u64, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len().saturating_add(9));
    out.push(BODY);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(bytes.get(..CHUNK.min(bytes.len())).unwrap_or(bytes));
    out
}

/// The id an answer's message is for: its head's or a chunk's.
#[must_use]
pub fn answer_id(message: &[u8]) -> Option<u64> {
    match message {
        [ANSWER | BODY, a, b, c, d, e, f, g, h, ..] => {
            Some(u64::from_le_bytes([*a, *b, *c, *d, *e, *f, *g, *h]))
        }
        _ => None,
    }
}

/// An answer being read by `fg-http`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// Whether to close the client after it.
    pub close_client: bool,
    length: usize,
    /// The response so far.
    pub bytes: Vec<u8>,
}

impl Reading {
    /// Start from the answer's first message.
    ///
    /// # Errors
    ///
    /// [`Refused`] for anything else, or a length past the bound.
    pub fn head(message: &[u8]) -> Result<Reading, Refused> {
        let [ANSWER, _, _, _, _, _, _, _, _, flags, a, b, c, d] = message else {
            return Err(Refused);
        };
        let length = u32::from_le_bytes([*a, *b, *c, *d]);
        if *flags > 1 || length > MOST_RESPONSE {
            return Err(Refused);
        }
        Ok(Reading {
            close_client: *flags == 1,
            length: usize::try_from(length).map_err(|_| Refused)?,
            bytes: Vec::new(),
        })
    }

    /// Whether the whole response is here.
    #[must_use]
    pub fn whole(&self) -> bool {
        self.bytes.len() == self.length
    }

    /// The next chunk message.
    ///
    /// # Errors
    ///
    /// [`Refused`] for anything else, or more bytes than were said.
    pub fn chunk(&mut self, message: &[u8]) -> Result<(), Refused> {
        let [BODY, _, _, _, _, _, _, _, _, bytes @ ..] = message else {
            return Err(Refused);
        };
        if bytes.len() > CHUNK || self.bytes.len().saturating_add(bytes.len()) > self.length {
            return Err(Refused);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
}

/// What `fg-proxy` does with its plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// Serve the plan's proxy service: its upstream, and the route's `Host`.
    Serve {
        /// The upstream's address and port.
        to: ferrgate_proto::Endpoint,
        /// The upstream request's host.
        route: Upstream,
    },
    /// The plan has no proxied route: nothing to serve. `fg-proxy` stays up,
    /// idle, so a deployment without a proxy route keeps its service (a unit
    /// that ends restarts the whole service).
    Idle,
}

/// The start for the plan's proxy service's upstream (its IPv4 address,
/// port, and whether the client's `Host` goes up), or [`Start::Idle`].
#[must_use]
pub fn start(upstream: Option<([u8; 4], u16, bool)>) -> Start {
    match upstream {
        Some(([a, b, c, d], port, pass_host)) => Start::Serve {
            to: ferrgate_proto::Endpoint {
                address: [a, b, c, d, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                v6: false,
                port,
            },
            route: Upstream {
                host: alloc::format!("{a}.{b}.{c}.{d}:{port}"),
                pass_host,
            },
        },
        None => Start::Idle,
    }
}

#[cfg(test)]
mod tests;
