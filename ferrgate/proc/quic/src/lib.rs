//! Bounded QUIC v1 and HTTP/3 datagram engine for direct file responses.
//! The caller owns UDP, time, admission, the site generation and timers.
//! A packet nobody acknowledged is sent again, as its frames in a new packet,
//! after a timeout that doubles ([`Connection::tick`]). There is no congestion
//! control: what one connection may have in flight is bounded instead.
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
extern crate alloc;
#[cfg(test)]
mod interop;
mod packet;
mod params;
mod retry;
mod streams;
pub use retry::Listener;

use alloc::{boxed::Box, vec, vec::Vec};
use core::net::SocketAddrV4;
use ferrgate_http::Site;
use ferrgate_http1::HttpDate;
use ferrgate_quic::{
    Level, Packet,
    frames::{self, Frame},
    put,
};
use packet::Space;
use rustls::{
    CipherSuite, Side, SupportedCipherSuite,
    quic::{KeyChange, ServerConnection, Space as TlsSpace, Version},
};
use streams::Streams;

/// Terminal failures. Drop the association on error.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Invalid or disallowed wire data.
    Framing,
    /// Invalid transport parameters or TLS configuration.
    Parameter,
    /// Handshake or protection failure.
    Crypto,
    /// Stream protocol or unsupported exchange.
    Http,
    /// HTTP/3 control stream failure.
    Control(ferrgate_http3::Error),
    /// HTTP/3 request failure.
    Request(ferrgate_http::h3::Error),
    /// Packet, stream or flow budget exhausted.
    Limit,
    /// Peer closed the connection.
    Closed,
    /// Stream reset or cancellation by the peer.
    Cancelled,
    /// Connection closed with an error code.
    PeerError,
}
impl From<ferrgate_quic::Error> for Error {
    fn from(_: ferrgate_quic::Error) -> Self {
        Self::Framing
    }
}

/// A single authenticated path. Do not reuse across listeners or site generations.
pub struct Connection {
    peer: SocketAddrV4,
    local: [u8; 16],
    client: Vec<u8>,
    retry: Vec<u8>,
    tls: ServerConnection,
    initial: Space,
    handshake: Space,
    app: Space,
    writing: Level,
    ready: bool,
    streams: Streams,
    outgoing: Vec<Vec<u8>>,
    unacknowledged: Vec<Sent>,
    repeated: u64,
}

/// A packet's frames, kept until the peer has them.
struct Sent {
    level: Level,
    number: u64,
    frame: Vec<u8>,
    /// When it goes again, once the caller has said the time.
    due: Option<u64>,
    tries: u32,
}

/// How long the first acknowledgement may take, milliseconds; each try
/// doubles it. A connection ends at the last one unanswered.
const PATIENCE: u64 = 300;
const TRIES: u32 = 6;

/// Address validation result.
pub enum Admission {
    /// Ignore invalid traffic without sending anything.
    Drop,
    /// Send this datagram and retain no peer state.
    Retry(Vec<u8>),
    /// Pass the entire first datagram to [Connection::receive].
    Accepted(Box<Connection>),
}

impl Listener {
    /// Check the first datagram, using monotonic milliseconds for token expiry.
    pub fn accept(
        &self,
        peer: SocketAddrV4,
        now: u64,
        mut datagram: &[u8],
    ) -> Result<Admission, Error> {
        if !(1200..=1472).contains(&datagram.len()) {
            return Ok(Admission::Drop);
        }
        let Ok(p) = Packet::parse(&mut datagram) else {
            return Ok(Admission::Drop);
        };
        if p.level != Level::Initial || p.dst.len() < 8 {
            return Ok(Admission::Drop);
        }
        if p.token.is_empty() {
            return self.retry(peer, now, &p).map(Admission::Retry);
        }
        let Some(original) = self.validate(peer, now, &p) else {
            return Ok(Admission::Drop);
        };
        let local = self.cid()?;
        let parameters = params::server(&original, p.dst, &local)?;
        let tls = ServerConnection::new(self.config.clone(), Version::V1, parameters)
            .map_err(|_| Error::Crypto)?;
        let keys = self
            .config
            .crypto_provider()
            .cipher_suites
            .iter()
            .find_map(|s| match s {
                SupportedCipherSuite::Tls13(s)
                    if s.common.suite == CipherSuite::TLS13_AES_128_GCM_SHA256 =>
                {
                    s.quic_suite()
                }
                _ => None,
            })
            .ok_or(Error::Crypto)?
            .keys(p.dst, Side::Server, Version::V1);
        Ok(Admission::Accepted(Box::new(Connection {
            peer,
            local,
            client: p.src.to_vec(),
            retry: p.dst.to_vec(),
            tls,
            initial: Space::new(Some(keys)),
            handshake: Space::new(None),
            app: Space::new(None),
            writing: Level::Initial,
            ready: false,
            streams: Streams::default(),
            outgoing: Vec::new(),
            unacknowledged: Vec::new(),
            repeated: 0,
        })))
    }
}

impl Connection {
    /// Number of response streams completed by this connection.
    pub fn replies(&self) -> usize {
        self.streams.replies
    }
    /// Completed streams that returned HTTP 4xx or 5xx.
    pub fn failed_replies(&self) -> u64 {
        self.streams.errors
    }
    /// Access records for completed streams.
    pub fn access(&mut self) -> &mut ferrgate_http::Access {
        &mut self.streams.access
    }
    /// Drain counts for 4xx, 404, 500 and 503.
    pub fn take_detail(&mut self) -> [u64; 4] {
        core::mem::take(&mut self.streams.detail)
    }
    fn space(&mut self, level: Level) -> &mut Space {
        match level {
            Level::Initial => &mut self.initial,
            Level::Handshake => &mut self.handshake,
            Level::Application => &mut self.app,
        }
    }
    fn send(&mut self, level: Level, frame: Vec<u8>) -> Result<(), Error> {
        if self.outgoing.len() >= 128 || self.unacknowledged.len() >= 256 {
            return Err(Error::Limit);
        }
        let space = match level {
            Level::Initial => &mut self.initial,
            Level::Handshake => &mut self.handshake,
            Level::Application => &mut self.app,
        };
        // An acknowledgement alone is never acknowledged.
        if frame.first() != Some(&2) {
            self.unacknowledged.push(Sent {
                level,
                number: space.sent,
                frame: frame.clone(),
                due: None,
                tries: 0,
            });
        }
        self.outgoing
            .push(space.seal(level, &self.client, &self.local, frame)?);
        Ok(())
    }

    /// Give the packets sent since the last call their time, and return the
    /// datagrams to send again. Call it after [`Self::receive`]'s datagrams
    /// went out, and at [`Self::due`].
    ///
    /// # Errors
    ///
    /// The peer is gone: it acknowledged nothing through every try.
    pub fn tick(&mut self, now: u64) -> Result<Vec<Vec<u8>>, Error> {
        let mut again = Vec::new();
        let mut waiting = Vec::new();
        for mut sent in core::mem::take(&mut self.unacknowledged) {
            let space = match sent.level {
                Level::Initial => &mut self.initial,
                Level::Handshake => &mut self.handshake,
                Level::Application => &mut self.app,
            };
            // A level whose keys are gone is settled.
            if space.keys.is_none() {
                continue;
            }
            if sent.due.is_some_and(|due| due <= now) {
                sent.tries += 1;
                if sent.tries >= TRIES {
                    return Err(Error::Closed);
                }
                sent.number = space.sent;
                again.push(space.seal(
                    sent.level,
                    &self.client,
                    &self.local,
                    sent.frame.clone(),
                )?);
                sent.due = None;
                self.repeated += 1;
            }
            let _ = sent.due.get_or_insert(now + (PATIENCE << sent.tries));
            waiting.push(sent);
        }
        self.unacknowledged = waiting;
        Ok(again)
    }

    /// When [`Self::tick`] has something to send again.
    #[must_use]
    pub fn due(&self) -> Option<u64> {
        self.unacknowledged.iter().filter_map(|sent| sent.due).min()
    }

    /// How many packets went more than once.
    #[must_use]
    pub const fn repeated(&self) -> u64 {
        self.repeated
    }
    fn crypto(
        &mut self,
        level: Level,
        offset: u64,
        data: &[u8],
        site: &Site<'_>,
    ) -> Result<(), Error> {
        let bytes = self
            .space(level)
            .crypto
            .insert(offset, data, false)
            .map_err(|_| Error::Framing)?;
        if bytes.is_empty() {
            return Ok(());
        }
        let tls_space = match level {
            Level::Initial => TlsSpace::Initial,
            Level::Handshake => TlsSpace::Handshake,
            Level::Application => TlsSpace::ApplicationData,
        };
        self.tls
            .read_hs_in_space(&bytes, tls_space)
            .map_err(|_| Error::Crypto)?;
        loop {
            let mut out = Vec::new();
            let change = self.tls.write_hs(&mut out);
            for chunk in out.chunks(1024) {
                let mut frame = vec![6];
                let s = self.space(self.writing);
                put(&mut frame, s.offset)?;
                put(&mut frame, chunk.len() as u64)?;
                s.offset += chunk.len() as u64;
                frame.extend_from_slice(chunk);
                self.send(self.writing, frame)?;
            }
            match change {
                Some(KeyChange::Handshake { keys }) => {
                    self.handshake.keys = Some(keys);
                    self.writing = Level::Handshake;
                }
                Some(KeyChange::OneRtt { keys, .. }) => {
                    self.app.keys = Some(keys);
                    self.writing = Level::Application;
                }
                None => break,
            }
        }
        if !self.tls.is_handshaking() && !self.ready {
            if self.tls.alpn_protocol() != Some(b"h3")
                || self.tls.server_name().map(str::as_bytes)
                    != Some(site.sni.as_ref().ok_or(Error::Http)?.as_bytes())
            {
                return Err(Error::Crypto);
            }
            self.streams.credit = params::Credit::parse(
                self.tls
                    .quic_transport_parameters()
                    .ok_or(Error::Parameter)?,
                &self.client,
            )?;
            self.ready = true;
            self.send(Level::Application, vec![0x1e])?;
            for frame in self.streams.control()? {
                self.send(Level::Application, frame)?
            }
        }
        Ok(())
    }
    /// Process one datagram. Supply the same immutable direct site, with an
    /// updated Date, for the entire lifetime of this connection.
    pub fn receive(
        &mut self,
        peer: SocketAddrV4,
        mut input: &[u8],
        site: &Site<'_>,
        date: HttpDate,
    ) -> Result<Vec<Vec<u8>>, Error> {
        if peer != self.peer || input.len() > 1472 {
            return Ok(Vec::new());
        }
        if !site.tls || !site.routes.is_empty() {
            return Err(Error::Http);
        }
        let size = input.len();
        while !input.is_empty() {
            let Ok(p) = Packet::parse(&mut input) else {
                break;
            };
            let level = p.level;
            if p.dst != self.local && !(level == Level::Initial && p.dst == self.retry) {
                continue;
            }
            if level != Level::Application && p.src != self.client {
                continue;
            }
            if level == Level::Initial && size < 1200 || level == Level::Application && !self.ready
            {
                continue;
            }
            let Some((pn, bytes)) = self.space(level).open(&p)? else {
                continue;
            };
            let ack = self.process(level, &bytes, site, date)?;
            if ack {
                let mut frame = vec![2];
                put(&mut frame, pn)?;
                frame.extend([0, 0, 0]);
                self.send(level, frame)?;
            }
            if level == Level::Handshake {
                self.initial.keys = None
            }
            if self.ready {
                self.handshake.keys = None
            }
        }
        Ok(core::mem::take(&mut self.outgoing))
    }
    fn process(
        &mut self,
        level: Level,
        mut clear: &[u8],
        site: &Site<'_>,
        date: HttpDate,
    ) -> Result<bool, Error> {
        let mut ack = false;
        while let Some(&kind) = clear.first() {
            if matches!(kind, 7 | 30)
                || (level != Level::Application && !matches!(kind, 0..=3 | 6 | 28))
            {
                return Err(Error::Framing);
            }
            let frame = frames::next(&mut clear)?;
            ack |= !matches!(frame, Frame::Padding | Frame::Ack { .. } | Frame::Close);
            match frame {
                Frame::Ack { largest, .. } if largest >= self.space(level).sent => {
                    return Err(Error::Framing);
                }
                Frame::Ack { ranges, .. } => self
                    .unacknowledged
                    .retain(|sent| sent.level != level || !ranges.holds(sent.number)),
                Frame::Crypto { offset, data } => self.crypto(level, offset, data, site)?,
                Frame::Stream {
                    id,
                    offset,
                    fin,
                    data,
                } => {
                    for frame in self.streams.receive(site, date, id, offset, fin, data)? {
                        self.send(level, frame)?
                    }
                }
                Frame::Close => return Err(Error::Closed),
                Frame::FailedClose => return Err(Error::PeerError),
                Frame::MaxData(n) => self.streams.credit.total = self.streams.credit.total.max(n),
                Frame::MaxStreamData { id, limit } => self.streams.increase(id, limit)?,
                Frame::PathChallenge(token) => {
                    let mut response = vec![0x1b];
                    response.extend_from_slice(&token);
                    self.send(level, response)?;
                }
                Frame::Reset { id, final_size } => {
                    for frame in self.streams.reset(id, final_size)? {
                        self.send(level, frame)?;
                    }
                }
                // A reply is whole when it is sent, so there is nothing to
                // stop; without the control stream there is no connection.
                Frame::Stop { id } if id & 3 == 0 => (),
                Frame::Stop { .. } => return Err(Error::Cancelled),
                _ => (),
            }
        }
        Ok(ack)
    }
}
