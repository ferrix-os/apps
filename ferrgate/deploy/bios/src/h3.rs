//! Same-process rings preserve fg-net's UDP path and listener checks.
use alloc::{boxed::Box, collections::BTreeMap, sync::Arc, vec, vec::Vec};
use core::net::SocketAddrV4;
use ferrgate_http::Site;
use ferrgate_http1::{HttpDate, response::Policy};
use ferrgate_net::Net;
use ferrgate_proto::Name;
use ferrgate_provider_a::PROVIDER;
use ferrgate_quic_unit::{Admission, Connection, Listener};
use ferrgate_ring::{Bytes, Endpoint, HEADER, MOST_PAYLOAD, Reader, Writer, decode_datagram};
use ferrgate_tls_unit::identity::RANDOM;

pub struct H3 {
    listener: Listener,
    peers: BTreeMap<SocketAddrV4, (u64, Box<Connection>)>,
    memory: Vec<u8>,
    reader: Reader,
    writer: Writer,
    buffer: Box<[u8; MOST_PAYLOAD]>,
    /// The listener's place in fg-net's plan, once a datagram named it.
    place: u32,
    pub received: u64,
    pub sent: u64,
    pub errors: u64,
    pub replies: u64,
    pub failed: u64,
    pub detail: [u64; 4],
}
impl H3 {
    pub fn new(mut config: Arc<rustls::ServerConfig>) -> Result<Self, i32> {
        Arc::get_mut(&mut config).ok_or(31)?.alpn_protocols = vec![b"h3".to_vec()];
        let listener = Listener::new(config, &RANDOM, &PROVIDER).map_err(|_| 32)?;
        let mut memory = vec![0; 65536 + HEADER];
        let mut ring = Bytes(&mut memory);
        let reader = Reader::create(&mut ring, 65536).map_err(|_| 33)?;
        let writer = Writer::attach(&ring).map_err(|_| 34)?;
        Ok(Self {
            listener,
            peers: BTreeMap::new(),
            memory,
            reader,
            writer,
            buffer: vec![0; MOST_PAYLOAD]
                .into_boxed_slice()
                .try_into()
                .map_err(|_| 35)?,
            place: 0,
            received: 0,
            sent: 0,
            errors: 0,
            replies: 0,
            failed: 0,
            detail: [0; 4],
        })
    }
    pub fn deadline(&self) -> Option<u64> {
        self.peers
            .values()
            .map(|(expiry, conn)| conn.due().map_or(*expiry, |due| due.min(*expiry)))
            .min()
    }
    pub fn step(
        &mut self,
        net: &mut Net,
        t: u64,
        site: &Site<'_>,
        date: HttpDate,
        report: &super::Wire,
        log: &mut super::logging::Log,
    ) -> Result<bool, i32> {
        // What nobody acknowledged goes again; a peer that is gone is let go.
        let mut again = Vec::new();
        self.peers.retain(|peer, (expiry, conn)| {
            *expiry > t
                && (conn.due().is_none_or(|due| due > t)
                    || conn
                        .tick(t)
                        .map(|frames| again.push((*peer, frames)))
                        .is_ok())
        });
        let site = Site {
            routes: &[],
            tls: true,
            policy: Policy {
                hsts: None,
                ..Policy::DEFAULT
            },
            sni: Name::new(b"live.ferrix-os.org"),
            connection: 1,
            ..*site
        };
        let mut ring = Bytes(&mut self.memory);
        for (peer, frames) in again {
            let endpoint = Endpoint::V4 {
                address: peer.ip().octets(),
                port: peer.port(),
            };
            for frame in frames {
                if !self
                    .writer
                    .send_datagram(&mut ring, self.place, &endpoint, &frame)
                    .map_err(|_| 38)?
                {
                    break;
                }
                net.from_quic(&mut self.reader, &mut ring, &mut self.buffer, t)
                    .map_err(|_| 39)?;
                self.sent += 1;
            }
        }
        for _ in 0..12 {
            if !net
                .to_quic(&mut self.writer, &mut ring, &mut self.buffer, t)
                .map_err(|_| 36)?
            {
                return Ok(false);
            }
            let Some(record) = self
                .reader
                .receive(&mut ring, &mut self.buffer)
                .map_err(|_| 37)?
            else {
                continue;
            };
            let Ok((endpoint, body)) = decode_datagram(&self.buffer[..record.length]) else {
                continue;
            };
            let Endpoint::V4 { address, port } = endpoint else {
                continue;
            };
            let peer = SocketAddrV4::new(address.into(), port);
            self.received += 1;
            self.place = record.connection;
            let mut frames = Vec::new();
            let conn = if let Some((expiry, c)) = self.peers.remove(&peer) {
                Some((expiry, c))
            } else if self.peers.len() < 8
                && self.peers.keys().filter(|p| p.ip() == peer.ip()).count() < 4
            {
                match self.listener.accept(peer, t, body) {
                    Ok(Admission::Retry(packet)) => {
                        frames.push(packet);
                        None
                    }
                    Ok(Admission::Accepted(c)) => Some((t + 30_000, c)),
                    Err(_) => {
                        log.event(2, 2, 1);
                        None
                    }
                    _ => None,
                }
            } else {
                None
            };
            if let Some((expiry, mut conn)) = conn {
                let old = conn.replies();
                let failed = conn.failed_replies();
                conn.access().enable();
                let result = conn
                    .receive(peer, body, &site, date)
                    .and_then(|mut frames| {
                        frames.extend(conn.tick(t)?);
                        Ok(frames)
                    });
                log.drain(2, conn.access());
                self.replies += conn.replies().saturating_sub(old) as u64;
                self.failed += conn.failed_replies().saturating_sub(failed);
                for (sum, n) in self.detail.iter_mut().zip(conn.take_detail()) {
                    *sum = sum.saturating_add(n);
                }
                match result {
                    Ok(out) => {
                        frames = out;
                        self.peers.insert(
                            peer,
                            (
                                if frames.is_empty() {
                                    expiry
                                } else {
                                    t + 30_000
                                },
                                conn,
                            ),
                        );
                    }
                    Err(ferrgate_quic_unit::Error::Closed) => log.event(2, 15, 1),
                    Err(ferrgate_quic_unit::Error::Cancelled) => log.event(2, 16, 1),
                    Err(why) => {
                        log.event(2, 2, 1);
                        self.errors += 1;
                        if self.errors <= 8 {
                            let _ = report.write(alloc::format!("QUIC {why:?}").as_bytes());
                        }
                    }
                }
            }
            for frame in frames {
                if !self
                    .writer
                    .send_datagram(&mut ring, record.connection, &endpoint, &frame)
                    .map_err(|_| 38)?
                {
                    break;
                }
                net.from_quic(&mut self.reader, &mut ring, &mut self.buffer, t)
                    .map_err(|_| 39)?;
                self.sent += 1;
            }
        }
        Ok(true)
    }
}
