//! Bounded QUIC v1 and HTTP/3 datagram engine for direct file responses.
//! The caller owns UDP, time, admission, the site generation and timers.
//! What is sent waits for the path's and the peer's room, and goes again when
//! it is lost (`flight.rs`, RFC 9002); the caller keeps time by
//! [`Connection::due`] and [`Connection::tick`].
#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
extern crate alloc;
mod flight;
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
use flight::{Failure, Flight};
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
    flight: Flight,
    now: u64,
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Gone => Self::Closed,
            Failure::Full => Self::Limit,
        }
    }
}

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
            flight: Flight::default(),
            now,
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
    /// Send `frame` when there is room. An acknowledgement goes at once: it
    /// is never acknowledged itself, and is no load.
    fn send(&mut self, level: Level, frame: Vec<u8>) -> Result<(), Error> {
        if frame.first() == Some(&2) {
            if self.outgoing.len() >= 640 {
                return Err(Error::Limit);
            }
            let (_, datagram) = self.seal(level, frame)?;
            self.outgoing.push(datagram);
            return Ok(());
        }
        Ok(self.flight.push(level, frame)?)
    }

    /// `frame` in a packet of `level`, and that packet's number.
    fn seal(&mut self, level: Level, frame: Vec<u8>) -> Result<(u64, Vec<u8>), Error> {
        let space = match level {
            Level::Initial => &mut self.initial,
            Level::Handshake => &mut self.handshake,
            Level::Application => &mut self.app,
        };
        let number = space.sent;
        Ok((number, space.seal(level, &self.client, &self.local, frame)?))
    }

    /// Seal what may go now, and give out every datagram ready.
    fn flush(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        while let Some(next) = self
            .flight
            .take(self.now, |frame| self.streams.admit(frame))
        {
            let (number, datagram) = self.seal(next.level, next.frame.clone())?;
            self.flight.went(self.now, next, number, datagram.len());
            self.outgoing.push(datagram);
        }
        Ok(core::mem::take(&mut self.outgoing))
    }

    /// What time brings: call it at [`Self::due`] and send the datagrams.
    ///
    /// # Errors
    ///
    /// The peer is gone: it acknowledged nothing through every try.
    pub fn tick(&mut self, now: u64) -> Result<Vec<Vec<u8>>, Error> {
        self.now = now;
        self.flight.tick(now)?;
        self.flush()
    }

    /// When [`Self::tick`] has something to send, or to give up.
    #[must_use]
    pub fn due(&self) -> Option<u64> {
        self.flight.due()
    }

    /// How many packets carried what another had before.
    #[must_use]
    pub const fn repeated(&self) -> u64 {
        self.flight.repeated
    }

    /// How often congestion cut the window.
    #[must_use]
    pub const fn cuts(&self) -> u64 {
        self.flight.cuts
    }

    /// How often the peer moved to new 1-RTT keys.
    #[must_use]
    pub const fn updates(&self) -> u64 {
        self.app.updates
    }

    /// The datagram that tells the peer this connection is over, after an
    /// error of [`Self::receive`]'s; none for a peer that closed it.
    pub fn farewell(&mut self) -> Option<Vec<u8>> {
        let level = if self.ready {
            Level::Application
        } else if self.handshake.keys.is_some() {
            Level::Handshake
        } else {
            Level::Initial
        };
        // CONNECTION_CLOSE, PROTOCOL_VIOLATION, no frame's type, no reason.
        self.seal(level, vec![0x1c, 0x0a, 0, 0])
            .ok()
            .map(|(_, datagram)| datagram)
    }

    /// `level` is over: its keys go, and what was on its way with them.
    fn retire(&mut self, level: Level) {
        if self.space(level).keys.take().is_some() {
            self.flight.forget(level);
        }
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
                Some(KeyChange::OneRtt { keys, next }) => {
                    self.app.ready(keys, next);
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
            self.flight.ack_delay = self.streams.credit.longest_delay;
            self.ready = true;
            self.send(Level::Application, vec![0x1e])?;
            for frame in self.streams.control()? {
                self.send(Level::Application, frame)?
            }
        }
        Ok(())
    }
    /// Process one datagram and return those to send. `clock` tells monotonic
    /// milliseconds: a handshake's signature takes time, which is not the
    /// path's. Supply the same immutable direct site, with an
    /// updated Date, for the entire lifetime of this connection.
    pub fn receive(
        &mut self,
        peer: SocketAddrV4,
        clock: &dyn Fn() -> u64,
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
        self.now = clock();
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
                self.retire(Level::Initial);
            }
            if self.ready {
                self.retire(Level::Handshake);
            }
        }
        self.now = clock();
        self.flush()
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
                Frame::Ack {
                    largest,
                    delay,
                    ranges,
                } => {
                    let delay = if level == Level::Application {
                        delay.saturating_mul(1 << self.streams.credit.exponent) / 1000
                    } else {
                        0
                    };
                    self.flight
                        .acknowledged(self.now, level, largest, delay, |number| {
                            ranges.holds(number)
                        });
                }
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
