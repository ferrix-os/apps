//! `ferrgate-proto` (`docs/PROCESSES.md` §4.3): the control messages on the
//! channels between ferrgate's processes. Data goes through `fgring`; these
//! say what the data is and when it starts and ends.
//!
//! Each message is a tag byte and fixed little-endian fields, at most
//! [`MOST`] bytes, with no pointer and no length that is not checked against
//! both the message and a constant bound. [`decode`] takes exactly one whole
//! message: a short one, a long one, an unknown tag, a flag or a name that
//! is not one of its values is refused. Each process treats its peers as
//! hostile: a compromised `fg-http` is the attacker `fg-files` must survive.
//!
//! The connection messages are the boundary around TLS (agreed with the TLS
//! workstream through the coordinator): `fg-net` tells the next process of a
//! connection with [`Message::Accepted`]; `fg-tls` tells `fg-http` of the
//! plaintext stream with [`Message::Opened`]; a cleartext listener's
//! `fg-net` speaks to `fg-http` with the same messages and `tls: false`, so
//! `fg-http` has one interface either way.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

use core::fmt;

/// The longest message, in bytes.
pub const MOST: usize = 320;
/// The longest server name, in bytes.
pub const NAME_MAX: usize = 253;

/// One request's place: its connection (`fg-net`'s id) and its stream on it.
///
/// HTTP/1.1 has one request at a time on a connection, numbered in order
/// from 1; HTTP/2 and HTTP/3 have many at once, each under its own stream id
/// (RFC 9113 §5.1.1, RFC 9000 §2.1). An answer coming back from `fg-proxy`
/// names the request it answers by this, so a connection's requests can be
/// in flight together and an answer to a request that is gone (a reset
/// stream, a closed connection) is known as stale and dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamId {
    /// The connection.
    pub connection: u32,
    /// The request's stream on it.
    pub stream: u32,
}

impl StreamId {
    /// As one number on a wire: the connection in the high half.
    #[must_use]
    pub const fn to_wire(self) -> u64 {
        ((self.connection as u64) << 32) | self.stream as u64
    }

    /// From [`StreamId::to_wire`]'s number. Every number is one.
    #[must_use]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "each half is taken whole: the shift leaves 32 bits, the mask keeps 32"
    )]
    pub const fn from_wire(wire: u64) -> StreamId {
        StreamId {
            connection: (wire >> 32) as u32,
            stream: (wire & 0xffff_ffff) as u32,
        }
    }
}

/// An address and a port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Endpoint {
    /// IPv4 in its first four bytes, the rest zero, or IPv6.
    pub address: [u8; 16],
    /// Whether the address is IPv6.
    pub v6: bool,
    /// The port.
    pub port: u16,
}

/// A server name a client asked for (SNI): lower-case letters, digits,
/// hyphens and dots, at most [`NAME_MAX`] bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Name {
    bytes: [u8; NAME_MAX],
    length: u8,
}

impl Name {
    /// The empty name: no SNI.
    pub const EMPTY: Name = Name {
        bytes: [0; NAME_MAX],
        length: 0,
    };

    /// `text` as a name, if it is one.
    #[must_use]
    pub fn new(text: &[u8]) -> Option<Name> {
        let good = text.len() <= NAME_MAX
            && text
                .iter()
                .all(|&byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.'));
        if !good {
            return None;
        }
        let mut bytes = [0; NAME_MAX];
        bytes.get_mut(..text.len())?.copy_from_slice(text);
        Some(Name {
            bytes,
            length: u8::try_from(text.len()).ok()?,
        })
    }

    /// Its bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.length)).unwrap_or(&[])
    }
}

impl fmt::Debug for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(core::str::from_utf8(self.as_bytes()).unwrap_or("?"))
    }
}

/// The application protocol a TLS handshake settled on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Alpn {
    /// None was offered or chosen: HTTP/1.1 by default.
    None,
    /// `http/1.1`.
    Http11,
    /// `h2`: HTTP/2 over TLS. HTTP/3's `h3` is never one: it is QUIC's, and
    /// never passes through `fg-tls`.
    H2,
}

/// Why a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Why {
    /// The peer closed it cleanly.
    Finished,
    /// The peer reset it.
    Reset,
    /// A timeout of `docs/PROTOCOLS.md` §7.
    Timeout,
    /// A protocol error: a refused request, a bad record.
    Refused,
    /// The process that held it is restarting.
    Restart,
}

/// A control message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(
    clippy::large_enum_variant,
    reason = "a message is a fixed-size value with no allocation: Opened carries its server name inline"
)]
pub enum Message {
    /// A child to `fg-super`: started and ready for its work.
    Ready,
    /// `fg-super` to a child: the watchdog's question.
    Ping {
        /// Echoed in the answer.
        nonce: u64,
    },
    /// A child to `fg-super`: the watchdog's answer.
    Pong {
        /// The question's.
        nonce: u64,
    },
    /// `fg-net` to the next process: a connection was accepted.
    Accepted {
        /// Its id on the rings.
        connection: u32,
        /// The listener it came in on, by the plan's index.
        listener: u16,
        /// The client.
        peer: Endpoint,
        /// The address and port it reached.
        local: Endpoint,
    },
    /// `fg-tls` (or a cleartext listener's `fg-net`) to `fg-http`: the
    /// connection's plaintext stream begins.
    Opened {
        /// Its id on the rings.
        connection: u32,
        /// The listener it came in on.
        listener: u16,
        /// The client.
        peer: Endpoint,
        /// Whether it is TLS.
        tls: bool,
        /// The protocol the handshake chose.
        alpn: Alpn,
        /// The name the client asked for, empty without SNI.
        sni: Name,
    },
    /// Either way: the connection ended, for this reason.
    Closed {
        /// Its id.
        connection: u32,
        /// Why.
        why: Why,
    },
    /// Toward the network: end the connection, cleanly (TLS's close_notify,
    /// then FIN) or at once.
    Close {
        /// Its id.
        connection: u32,
        /// Whether cleanly.
        graceful: bool,
    },
    /// `fg-proxy` to `fg-net`: open a TCP connection to `to`, one of the
    /// plan's upstreams (an outbound connection is a capability, PROCESSES.md
    /// §3.3); its bytes then go on the link's rings under `connection`, the
    /// id `fg-proxy` chose. Anything not in the plan is answered `Closed`
    /// with [`Why::Refused`].
    Connect {
        /// The id the asker gives it.
        connection: u32,
        /// The upstream.
        to: Endpoint,
    },
    /// `fg-net` to `fg-proxy`: the connection is established.
    Connected {
        /// Its id.
        connection: u32,
        /// The address and port it left from.
        local: Endpoint,
    },
    /// A ring's writer to its reader: records were written (the doorbell:
    /// a channel message, which the reader's port wakes on). Nothing else.
    Wake,
    /// The reader of a ring to its writer, with the ring's VMO as the
    /// message's one handle: map it and write into it (`docs/PROCESSES.md`
    /// §4.3, a ring made and charged by its reader).
    Ring {
        /// The ring's data capacity, in bytes.
        capacity: u32,
    },
    /// The reader of a ring to its writer: the connection may put this many
    /// more bytes in the ring.
    Credit {
        /// Its id.
        connection: u32,
        /// How many.
        bytes: u32,
    },
}

/// Why a message is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Empty, or a tag no message has.
    Tag,
    /// Shorter or longer than its tag's message.
    Length,
    /// A flag, an enum or a name that is not one of its values.
    Value,
    /// The buffer is too small to encode into.
    Room,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::Tag => "message tag unknown",
            Refused::Length => "message length wrong",
            Refused::Value => "message value out of range",
            Refused::Room => "message buffer too small",
        })
    }
}

/// Each message's tag.
mod tag {
    pub(super) const READY: u8 = 1;
    pub(super) const PING: u8 = 2;
    pub(super) const PONG: u8 = 3;
    pub(super) const ACCEPTED: u8 = 4;
    pub(super) const OPENED: u8 = 5;
    pub(super) const CLOSED: u8 = 6;
    pub(super) const CLOSE: u8 = 7;
    pub(super) const CREDIT: u8 = 8;
    pub(super) const RING: u8 = 9;
    pub(super) const CONNECT: u8 = 10;
    pub(super) const CONNECTED: u8 = 11;
    pub(super) const WAKE: u8 = 12;
}

/// A message being written into a buffer.
struct Out<'a> {
    bytes: &'a mut [u8],
    at: usize,
}

impl Out<'_> {
    fn put(&mut self, field: &[u8]) -> Result<(), Refused> {
        let end = self.at.checked_add(field.len()).ok_or(Refused::Room)?;
        self.bytes
            .get_mut(self.at..end)
            .ok_or(Refused::Room)?
            .copy_from_slice(field);
        self.at = end;
        Ok(())
    }

    fn endpoint(&mut self, endpoint: &Endpoint) -> Result<(), Refused> {
        self.put(&endpoint.address)?;
        self.put(&[u8::from(endpoint.v6)])?;
        self.put(&endpoint.port.to_le_bytes())
    }
}

/// A message being read.
struct In<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> In<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], Refused> {
        let end = self.at.checked_add(length).ok_or(Refused::Length)?;
        let field = self.bytes.get(self.at..end).ok_or(Refused::Length)?;
        self.at = end;
        Ok(field)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], Refused> {
        self.take(N)?.try_into().map_err(|_| Refused::Length)
    }

    fn byte(&mut self) -> Result<u8, Refused> {
        let [byte] = self.array::<1>()?;
        Ok(byte)
    }

    fn flag(&mut self) -> Result<bool, Refused> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Refused::Value),
        }
    }

    fn u16(&mut self) -> Result<u16, Refused> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, Refused> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, Refused> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn endpoint(&mut self) -> Result<Endpoint, Refused> {
        let address = self.array::<16>()?;
        let v6 = self.flag()?;
        let port = self.u16()?;
        if !v6
            && address
                .get(4..)
                .is_some_and(|rest| rest.iter().any(|&byte| byte != 0))
        {
            return Err(Refused::Value);
        }
        Ok(Endpoint { address, v6, port })
    }

    fn end(&self) -> Result<(), Refused> {
        if self.at == self.bytes.len() {
            Ok(())
        } else {
            Err(Refused::Length)
        }
    }
}

/// Write `message` into `bytes`: how many bytes it took.
///
/// # Errors
///
/// [`Refused::Room`] when `bytes` is too small ([`MOST`] always does).
pub fn encode(message: &Message, bytes: &mut [u8]) -> Result<usize, Refused> {
    let mut out = Out { bytes, at: 0 };
    match message {
        Message::Ready => out.put(&[tag::READY])?,
        Message::Wake => out.put(&[tag::WAKE])?,
        Message::Ping { nonce } => {
            out.put(&[tag::PING])?;
            out.put(&nonce.to_le_bytes())?;
        }
        Message::Pong { nonce } => {
            out.put(&[tag::PONG])?;
            out.put(&nonce.to_le_bytes())?;
        }
        Message::Accepted {
            connection,
            listener,
            peer,
            local,
        } => {
            out.put(&[tag::ACCEPTED])?;
            out.put(&connection.to_le_bytes())?;
            out.put(&listener.to_le_bytes())?;
            out.endpoint(peer)?;
            out.endpoint(local)?;
        }
        Message::Opened {
            connection,
            listener,
            peer,
            tls,
            alpn,
            sni,
        } => {
            out.put(&[tag::OPENED])?;
            out.put(&connection.to_le_bytes())?;
            out.put(&listener.to_le_bytes())?;
            out.endpoint(peer)?;
            out.put(&[u8::from(*tls)])?;
            out.put(&[match alpn {
                Alpn::None => 0,
                Alpn::Http11 => 1,
                Alpn::H2 => 2,
            }])?;
            out.put(&[sni.length])?;
            out.put(sni.as_bytes())?;
        }
        Message::Closed { connection, why } => {
            out.put(&[tag::CLOSED])?;
            out.put(&connection.to_le_bytes())?;
            out.put(&[match why {
                Why::Finished => 0,
                Why::Reset => 1,
                Why::Timeout => 2,
                Why::Refused => 3,
                Why::Restart => 4,
            }])?;
        }
        Message::Close {
            connection,
            graceful,
        } => {
            out.put(&[tag::CLOSE])?;
            out.put(&connection.to_le_bytes())?;
            out.put(&[u8::from(*graceful)])?;
        }
        Message::Connect { connection, to } => {
            out.put(&[tag::CONNECT])?;
            out.put(&connection.to_le_bytes())?;
            out.endpoint(to)?;
        }
        Message::Connected { connection, local } => {
            out.put(&[tag::CONNECTED])?;
            out.put(&connection.to_le_bytes())?;
            out.endpoint(local)?;
        }
        Message::Ring { capacity } => {
            out.put(&[tag::RING])?;
            out.put(&capacity.to_le_bytes())?;
        }
        Message::Credit { connection, bytes } => {
            out.put(&[tag::CREDIT])?;
            out.put(&connection.to_le_bytes())?;
            out.put(&bytes.to_le_bytes())?;
        }
    }
    Ok(out.at)
}

/// Read exactly one message from `bytes`.
///
/// # Errors
///
/// [`Refused`]: an unknown tag, a wrong length, or a value out of range.
pub fn decode(bytes: &[u8]) -> Result<Message, Refused> {
    if bytes.len() > MOST {
        return Err(Refused::Length);
    }
    let mut input = In { bytes, at: 0 };
    let message = match input.byte().map_err(|_| Refused::Tag)? {
        tag::READY => Message::Ready,
        tag::WAKE => Message::Wake,
        tag::PING => Message::Ping {
            nonce: input.u64()?,
        },
        tag::PONG => Message::Pong {
            nonce: input.u64()?,
        },
        tag::ACCEPTED => Message::Accepted {
            connection: input.u32()?,
            listener: input.u16()?,
            peer: input.endpoint()?,
            local: input.endpoint()?,
        },
        tag::OPENED => {
            let connection = input.u32()?;
            let listener = input.u16()?;
            let peer = input.endpoint()?;
            let tls = input.flag()?;
            let alpn = match input.byte()? {
                0 => Alpn::None,
                1 => Alpn::Http11,
                2 => Alpn::H2,
                _ => return Err(Refused::Value),
            };
            let length = usize::from(input.byte()?);
            let sni = Name::new(input.take(length)?).ok_or(Refused::Value)?;
            Message::Opened {
                connection,
                listener,
                peer,
                tls,
                alpn,
                sni,
            }
        }
        tag::CLOSED => Message::Closed {
            connection: input.u32()?,
            why: match input.byte()? {
                0 => Why::Finished,
                1 => Why::Reset,
                2 => Why::Timeout,
                3 => Why::Refused,
                4 => Why::Restart,
                _ => return Err(Refused::Value),
            },
        },
        tag::CLOSE => Message::Close {
            connection: input.u32()?,
            graceful: input.flag()?,
        },
        tag::CONNECT => Message::Connect {
            connection: input.u32()?,
            to: input.endpoint()?,
        },
        tag::CONNECTED => Message::Connected {
            connection: input.u32()?,
            local: input.endpoint()?,
        },
        tag::RING => Message::Ring {
            capacity: input.u32()?,
        },
        tag::CREDIT => Message::Credit {
            connection: input.u32()?,
            bytes: input.u32()?,
        },
        _ => return Err(Refused::Tag),
    };
    input.end()?;
    Ok(message)
}

#[cfg(test)]
mod tests;
