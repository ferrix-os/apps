//! `fg-tls` as a unit of the service: d11t's [`TlsConnection`] (`ferrgate-tls`)
//! as the child skeleton's [`Stage`] (`ferrgate-stage`), between `fg-net`'s
//! rings, which carry ciphertext, and `fg-http`'s, which carry plaintext.
//!
//! * A connection `fg-net` accepted ([`Message::Accepted`]) gets a
//!   connection of its own under the listener's server configuration.
//! * Its ciphertext goes into rustls; what rustls answers goes back to
//!   `fg-net`. Once the handshake is done, `fg-http` is told of the
//!   connection with [`Message::Opened`], `tls` true and the server name and
//!   protocol the handshake settled, and only then gets its plaintext.
//! * `fg-http`'s answers are encrypted; its end of a connection is a
//!   `close_notify`, then the end of the network side's stream.
//! * A handshake rustls refuses (a classical-only client among them: the
//!   configuration takes `X25519MLKEM768` alone) is its alert to the client,
//!   then the end; `fg-http` never hears of it.
//!
//! [`TlsStage::handshakes`] keeps what each finished handshake settled, for
//! the process's log.

#![no_std]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;
#[cfg(target_os = "none")]
pub mod identity;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use ferrgate_pace::{Pace, Rate};
use ferrgate_proto::{Alpn, Endpoint, Message, Name};
use ferrgate_ring::Kind;
use ferrgate_stage::{Out, Record, Stage};
use ferrgate_tls::conn::{Phase, TlsConnection};
use rustls::ServerConfig;

/// The most addresses whose handshakes are paced apart.
const PACED: usize = 4_096;

/// What a finished handshake settled, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handshake {
    /// The connection.
    pub connection: u32,
    /// The key exchange group, as rustls names it.
    pub group: String,
    /// The suite.
    pub suite: String,
    /// The server name the client asked for.
    pub name: String,
    /// The protocol settled.
    pub alpn: String,
    /// Whether the client came back to an earlier session.
    pub resumed: bool,
}

/// The DER of each `CERTIFICATE` block in `text`, in order: a chain as its
/// public file holds it, leaf first.
#[must_use]
pub fn certificates(text: &str) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("-----BEGIN CERTIFICATE-----") {
        let block = rest.get(at..).unwrap_or("");
        let end = block
            .find("-----END CERTIFICATE-----")
            .map_or(block.len(), |end| end.saturating_add(25));
        out.push(pem(block.get(..end).unwrap_or("")));
        rest = block.get(end..).unwrap_or("");
    }
    out
}

/// The DER of the first PEM block in `text`: the chain the unit is given.
#[must_use]
pub fn pem(text: &str) -> Vec<u8> {
    let mut bits = 0_u32;
    let mut count = 0_u32;
    let mut out = Vec::new();
    let body = text
        .lines()
        .skip_while(|line| !line.starts_with("-----BEGIN"))
        .skip(1)
        .take_while(|line| !line.starts_with("-----END"));
    for byte in body.flat_map(str::bytes) {
        let value = match byte {
            b'A'..=b'Z' => byte.wrapping_sub(b'A'),
            b'a'..=b'z' => byte.wrapping_sub(b'a').wrapping_add(26),
            b'0'..=b'9' => byte.wrapping_sub(b'0').wrapping_add(52),
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits.wrapping_shl(6) | u32::from(value);
        count = count.saturating_add(6);
        if count >= 8 {
            count = count.saturating_sub(8);
            out.push(u8::try_from(bits.wrapping_shr(count) & 0xff).unwrap_or(0));
        }
    }
    out
}

/// The protocol a handshake settled, as `fg-http` is told it: `h2`,
/// `http/1.1`, or none (no ALPN: HTTP/1.1 too). rustls settles only what the
/// configuration offered, so anything else is none.
#[must_use]
pub fn alpn_of(settled: &[u8]) -> Alpn {
    if settled == ferrgate_tls::ALPN_H2 {
        Alpn::H2
    } else if settled == ferrgate_tls::ALPN_HTTP1 {
        Alpn::Http11
    } else {
        Alpn::None
    }
}

/// One connection.
struct Flow {
    tls: TlsConnection,
    listener: u16,
    peer: Endpoint,
    /// `fg-http` was told of it.
    opened: bool,
    /// When it was accepted, milliseconds.
    since: u64,
}

/// The configurations follow the plan's listener order, including empty
/// entries for ports that never send connections to this process.
pub struct TlsStage {
    configs: Vec<Option<Arc<ServerConfig>>>,
    handshake_ms: u64,
    flows: BTreeMap<u32, Flow>,
    /// Handshakes finished since the log last took them.
    pub handshakes: Vec<Handshake>,
    /// Handshakes refused since the log last took them: the connection and
    /// rustls's reason.
    pub refused: Vec<(u32, String)>,
    /// The latest time given, milliseconds.
    now: u64,
    /// How often each address may begin a handshake, if limited.
    pace: Option<Pace>,
}

impl core::fmt::Debug for TlsStage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TlsStage")
            .field("connections", &self.flows.len())
            .finish_non_exhaustive()
    }
}

impl TlsStage {
    /// Each TCP TLS listener has its own offer. The handshake deadline
    /// starts at accept, including time spent waiting for the first byte.
    #[must_use]
    pub fn new(configs: Vec<Option<Arc<ServerConfig>>>, handshake_ms: u32) -> TlsStage {
        TlsStage {
            configs,
            handshake_ms: u64::from(handshake_ms),
            flows: BTreeMap::new(),
            handshakes: Vec::new(),
            refused: Vec::new(),
            now: 0,
            pace: None,
        }
    }

    /// Close at once what an address begins past `rate`: a handshake costs a
    /// key exchange here and a signature at the key holder.
    #[must_use]
    pub fn paced(mut self, rate: Option<Rate>) -> TlsStage {
        self.pace = rate.map(|rate| Pace::new(rate, PACED));
        self
    }

    /// How many connections came too often and were closed.
    #[must_use]
    pub fn limited(&self) -> u64 {
        self.pace.as_ref().map_or(0, Pace::refused)
    }

    /// Serve new connections with `configs` from here on; the ones there are
    /// keep what they began with.
    pub fn renew(&mut self, configs: Vec<Option<Arc<ServerConfig>>>) {
        self.configs = configs;
    }

    /// How many connections it holds.
    #[must_use]
    pub fn open(&self) -> usize {
        self.flows.len()
    }

    /// After bytes went into `connection`'s TLS: its ciphertext out, its
    /// news to `fg-http`, its plaintext once open, its end.
    fn after(&mut self, connection: u32, out: &mut Out) {
        let Some(flow) = self.flows.get_mut(&connection) else {
            return;
        };
        out.network(connection, &flow.tls.take_outgoing());
        if !flow.opened && matches!(flow.tls.phase(), Phase::Open | Phase::PeerClosed) {
            flow.opened = true;
            let name = flow.tls.server_name().unwrap_or("");
            let alpn = flow.tls.alpn().unwrap_or(b"");
            out.control_to_application.push(Message::Opened {
                connection,
                listener: flow.listener,
                peer: flow.peer,
                tls: true,
                alpn: alpn_of(alpn),
                sni: Name::new(name.as_bytes()).unwrap_or(Name::EMPTY),
            });
            self.handshakes.push(Handshake {
                connection,
                group: flow
                    .tls
                    .key_exchange_group()
                    .map(|group| alloc::format!("{group:?}"))
                    .unwrap_or_default(),
                suite: flow
                    .tls
                    .cipher_suite()
                    .map(|suite| alloc::format!("{suite:?}"))
                    .unwrap_or_default(),
                name: String::from(name),
                alpn: String::from_utf8_lossy(alpn).into_owned(),
                resumed: flow.tls.resumed(),
            });
        }
        if flow.opened {
            let plaintext = flow.tls.take_plaintext();
            if !plaintext.is_empty() {
                out.application(connection, &plaintext);
            }
        }
        match flow.tls.phase() {
            Phase::Failed(failure) => {
                self.refused
                    .push((connection, alloc::format!("{failure:?}")));
                if flow.opened {
                    out.to_application
                        .push((connection, Kind::Reset, Vec::new()));
                }
                out.to_network.push((connection, Kind::End, Vec::new()));
                self.flows.remove(&connection);
            }
            Phase::Closed => {
                out.to_network.push((connection, Kind::End, Vec::new()));
                self.flows.remove(&connection);
            }
            Phase::Handshaking | Phase::Open | Phase::PeerClosed => {}
        }
    }
}

impl Stage for TlsStage {
    fn accepted(&mut self, accepted: &Message, out: &mut Out) {
        let Message::Accepted {
            connection,
            listener,
            peer,
            ..
        } = *accepted
        else {
            return;
        };
        let now = self.now;
        if let Some(pace) = &mut self.pace
            && !pace.allows(peer.address, peer.v6, now)
        {
            out.control_to_network.push(Message::Close {
                connection,
                graceful: false,
            });
            return;
        }
        let Some(Some(config)) = self.configs.get(usize::from(listener)) else {
            out.control_to_network.push(Message::Close {
                connection,
                graceful: false,
            });
            return;
        };
        match TlsConnection::new(Arc::clone(config)) {
            Ok(tls) => {
                self.flows.insert(
                    connection,
                    Flow {
                        tls,
                        listener,
                        peer,
                        opened: false,
                        since: self.now,
                    },
                );
            }
            Err(_) => out.control_to_network.push(Message::Close {
                connection,
                graceful: false,
            }),
        }
    }

    fn network_record(&mut self, record: Record<'_>, out: &mut Out) {
        let connection = record.connection;
        let Some(flow) = self.flows.get_mut(&connection) else {
            out.to_network.push((connection, Kind::Reset, Vec::new()));
            return;
        };
        match record.kind {
            Kind::Data => flow.tls.receive(record.payload),
            Kind::End => {
                // The client's stream ended: so does the plaintext; before
                // the handshake ended, the connection.
                if !flow.opened {
                    out.to_network.push((connection, Kind::End, Vec::new()));
                    self.flows.remove(&connection);
                    return;
                }
                out.to_application.push((connection, Kind::End, Vec::new()));
            }
            Kind::Reset => {
                if flow.opened {
                    out.to_application
                        .push((connection, Kind::Reset, Vec::new()));
                }
                self.flows.remove(&connection);
                return;
            }
            // A UDP datagram on a TLS stream: fg-net is wrong, and the
            // connection is dropped on both sides.
            Kind::Datagram => {
                out.to_network.push((connection, Kind::Reset, Vec::new()));
                if flow.opened {
                    out.to_application
                        .push((connection, Kind::Reset, Vec::new()));
                }
                self.flows.remove(&connection);
                return;
            }
        }
        self.after(connection, out);
    }

    fn application_record(&mut self, record: Record<'_>, out: &mut Out) {
        let connection = record.connection;
        let Some(flow) = self.flows.get_mut(&connection) else {
            return;
        };
        match record.kind {
            Kind::Data => {
                if flow.tls.send(record.payload).is_err() {
                    out.to_network.push((connection, Kind::Reset, Vec::new()));
                    out.to_application
                        .push((connection, Kind::Reset, Vec::new()));
                    self.flows.remove(&connection);
                    return;
                }
            }
            Kind::End => {
                flow.tls.close();
                let cipher = flow.tls.take_outgoing();
                out.network(connection, &cipher);
                out.to_network.push((connection, Kind::End, Vec::new()));
                self.flows.remove(&connection);
                return;
            }
            Kind::Reset => {
                out.to_network.push((connection, Kind::Reset, Vec::new()));
                self.flows.remove(&connection);
                return;
            }
            // A datagram on a plaintext stream: the application is wrong,
            // and the connection is dropped on both sides.
            Kind::Datagram => {
                out.to_network.push((connection, Kind::Reset, Vec::new()));
                out.to_application
                    .push((connection, Kind::Reset, Vec::new()));
                self.flows.remove(&connection);
                return;
            }
        }
        self.after(connection, out);
    }

    fn forget(&mut self, connection: u32) {
        self.flows.remove(&connection);
    }

    fn tick(&mut self, now_ms: u64, out: &mut Out) {
        self.now = self.now.max(now_ms);
        let now = self.now;
        let late: Vec<u32> = self
            .flows
            .iter()
            .filter(|(_, flow)| !flow.opened && now.saturating_sub(flow.since) >= self.handshake_ms)
            .map(|(&connection, _)| connection)
            .collect();
        for connection in late {
            self.flows.remove(&connection);
            self.refused
                .push((connection, String::from("its handshake took too long")));
            out.to_network.push((connection, Kind::End, Vec::new()));
        }
    }
}

#[cfg(test)]
mod tests;
