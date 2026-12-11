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

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use ferrgate_proto::{Alpn, Endpoint, Message, Name};
use ferrgate_ring::Kind;
use ferrgate_stage::{Out, Record, Stage};
use ferrgate_tls::conn::{Phase, TlsConnection};
use rustls::ServerConfig;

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

/// How long a handshake may take, milliseconds: a client that has not
/// finished it by then is closed, so half-open handshakes free their places
/// (apart from the keep-alive idle timeout of a connection that has).
pub const HANDSHAKE_MS: u64 = 10_000;

/// How long a record may wait for its connection's `Accepted`: fg-net
/// writes the `Accepted` on the link and then the connection's records on
/// the ring, and this process reads the link before the ring, so a turn can
/// find a record whose `Accepted` it has not read yet (finding FG-F2). It is
/// kept until the `Accepted` comes, and reset past this.
pub const EARLY_MS: u64 = 2_000;
/// The most records kept waiting so, and their most bytes in all.
pub const MOST_EARLY: usize = 256;
/// The most bytes of records kept waiting.
pub const MOST_EARLY_BYTES: usize = 1_048_576;

/// `fg-tls`'s stage: one server configuration, its connections.
pub struct TlsStage {
    config: Arc<ServerConfig>,
    flows: BTreeMap<u32, Flow>,
    /// Handshakes finished since the log last took them.
    pub handshakes: Vec<Handshake>,
    /// Handshakes refused since the log last took them: the connection and
    /// rustls's reason.
    pub refused: Vec<(u32, String)>,
    /// The latest time given, milliseconds.
    now: u64,
    /// Records that came before their connection's `Accepted`: each with
    /// when it came (`EARLY_MS`).
    early: Vec<(u64, u32, Kind, Vec<u8>)>,
    early_bytes: usize,
}

impl core::fmt::Debug for TlsStage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TlsStage")
            .field("connections", &self.flows.len())
            .finish_non_exhaustive()
    }
}

impl TlsStage {
    /// The records kept for `connection` before its `Accepted`, in order.
    fn replay(&mut self, connection: u32, out: &mut Out) {
        if !self.early.iter().any(|(_, id, _, _)| *id == connection) {
            return;
        }
        let mut kept = Vec::new();
        let mut mine = Vec::new();
        for entry in core::mem::take(&mut self.early) {
            if entry.1 == connection {
                mine.push(entry);
            } else {
                kept.push(entry);
            }
        }
        self.early = kept;
        for (_, _, kind, payload) in mine {
            self.early_bytes = self.early_bytes.saturating_sub(payload.len());
            self.network_record(
                Record {
                    connection,
                    kind,
                    payload: &payload,
                },
                out,
            );
        }
    }

    /// How many records wait for their connection's `Accepted`.
    #[must_use]
    pub fn early(&self) -> usize {
        self.early.len()
    }

    /// A stage serving `config`.
    #[must_use]
    pub const fn new(config: Arc<ServerConfig>) -> TlsStage {
        TlsStage {
            config,
            flows: BTreeMap::new(),
            handshakes: Vec::new(),
            refused: Vec::new(),
            now: 0,
            early: Vec::new(),
            early_bytes: 0,
        }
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
                alpn: if alpn == ferrgate_tls::ALPN_HTTP1 {
                    Alpn::Http11
                } else {
                    Alpn::None
                },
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
        match TlsConnection::new(Arc::clone(&self.config)) {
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
                self.replay(connection, out);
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
            // Its `Accepted` may not have been read yet: kept a while.
            let fits = self.early.len() < MOST_EARLY
                && self.early_bytes.saturating_add(record.payload.len()) <= MOST_EARLY_BYTES;
            let mut payload = Vec::new();
            if fits && payload.try_reserve_exact(record.payload.len()).is_ok() {
                payload.extend_from_slice(record.payload);
                self.early_bytes = self.early_bytes.saturating_add(payload.len());
                self.early
                    .push((self.now, connection, record.kind, payload));
            } else {
                out.to_network.push((connection, Kind::Reset, Vec::new()));
            }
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
        }
        self.after(connection, out);
    }

    fn forget(&mut self, connection: u32) {
        self.flows.remove(&connection);
    }

    fn tick(&mut self, now_ms: u64, out: &mut Out) {
        self.now = self.now.max(now_ms);
        let now = self.now;
        // Records whose `Accepted` never came: reset.
        let mut gone = Vec::new();
        self.early.retain(|(came, connection, _, payload)| {
            let keep = now.saturating_sub(*came) < EARLY_MS;
            if !keep {
                gone.push((*connection, payload.len()));
            }
            keep
        });
        for (connection, bytes) in gone {
            self.early_bytes = self.early_bytes.saturating_sub(bytes);
            if !out
                .to_network
                .iter()
                .any(|(id, kind, _)| *id == connection && *kind == Kind::Reset)
            {
                out.to_network.push((connection, Kind::Reset, Vec::new()));
            }
        }
        let late: Vec<u32> = self
            .flows
            .iter()
            .filter(|(_, flow)| !flow.opened && now.saturating_sub(flow.since) >= HANDSHAKE_MS)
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
