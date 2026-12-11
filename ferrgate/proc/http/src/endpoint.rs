//! `fg-http`'s side of the rings (`docs/PROCESSES.md` §4.2): the plaintext
//! of each connection arrives from `fg-tls` (or a cleartext listener's
//! `fg-net`) as records, after an [`Message::Opened`]; each connection's
//! requests are answered by its [`Connection`], and the responses go back as
//! records, cut to the ring's largest. A connection `fg-http` closes ends
//! with an end record and a [`Message::Close`].

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ferrgate_http1::{HttpDate, Options};
use ferrgate_proto::Message;
use ferrgate_ring::{Kind, MOST_PAYLOAD};

use crate::{After, Connection, Site};

/// The most connections one `fg-http` holds.
pub const MOST_CONNECTIONS: usize = 4096;
/// The most records kept for connections whose `Opened` has not been read
/// yet, and their most bytes (finding FG-F2): fg-tls writes the `Opened` on
/// the link and then the plaintext on the ring, and a turn can read the ring
/// first. Past either, the oldest is dropped and its connection reset.
pub const MOST_EARLY: usize = 256;
/// The most bytes kept so.
pub const MOST_EARLY_BYTES: usize = 1_048_576;

/// What `fg-http` says back for a record.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Records for the ring back.
    pub records: Vec<(u32, Kind, Vec<u8>)>,
    /// Control messages back.
    pub control: Vec<Message>,
}

/// An open connection: its requests, and what its `Opened` said.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Open {
    http: Connection,
    tls: bool,
    peer: ferrgate_proto::Endpoint,
    sni: ferrgate_proto::Name,
    redirect: bool,
}

/// `fg-http`'s connections, as the rings carry them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    options: Options,
    connections: BTreeMap<u32, Open>,
    /// Whether each listener, by the plan's index, redirects to https.
    redirects: Vec<bool>,
    /// Records that came before their connection's `Opened`.
    early: Vec<(u32, Kind, Vec<u8>)>,
    early_bytes: usize,
}

impl Endpoint {
    /// No connection yet; each will read requests as `options` says.
    #[must_use]
    pub const fn new(options: Options) -> Endpoint {
        Endpoint {
            options,
            connections: BTreeMap::new(),
            redirects: Vec::new(),
            early: Vec::new(),
            early_bytes: 0,
        }
    }

    /// The same, with the listeners that redirect every request to https,
    /// by the plan's index.
    #[must_use]
    pub fn with_redirects(mut self, redirects: Vec<bool>) -> Endpoint {
        self.redirects = redirects;
        self
    }

    /// How many connections are open.
    #[must_use]
    pub fn open(&self) -> usize {
        self.connections.len()
    }

    /// How many records wait for their connection's `Opened`.
    #[must_use]
    pub fn early(&self) -> usize {
        self.early.len()
    }

    /// The records kept for `connection`, taken out in order.
    fn take_early(&mut self, connection: u32) -> Vec<(Kind, Vec<u8>)> {
        if !self.early.iter().any(|(id, _, _)| *id == connection) {
            return Vec::new();
        }
        let mut mine = Vec::new();
        let mut kept = Vec::new();
        for (id, kind, payload) in core::mem::take(&mut self.early) {
            if id == connection {
                self.early_bytes = self.early_bytes.saturating_sub(payload.len());
                mine.push((kind, payload));
            } else {
                kept.push((id, kind, payload));
            }
        }
        self.early = kept;
        mine
    }

    /// A control message from the ring's other end: `Opened` opens a
    /// connection, and the records that came before it are read now;
    /// `Closed` forgets one. Past [`MOST_CONNECTIONS`], or for an id already
    /// open, it is refused with a reset.
    pub fn control_with(&mut self, message: &Message, site: &Site<'_>, date: &HttpDate) -> Answer {
        let mut answer = self.control(message);
        if let Message::Opened { connection, .. } = *message
            && self.connections.contains_key(&connection)
        {
            for (kind, payload) in self.take_early(connection) {
                let more = self.record(connection, kind, &payload, site, date);
                answer.records.extend(more.records);
                answer.control.extend(more.control);
            }
        }
        if let Message::Closed { connection, .. } = *message {
            let _ = self.take_early(connection);
        }
        answer
    }

    /// A control message from the ring's other end: `Opened` opens a
    /// connection; `Closed` forgets one. Past [`MOST_CONNECTIONS`], or for
    /// an id already open, it is refused with a reset.
    pub fn control(&mut self, message: &Message) -> Answer {
        let mut answer = Answer::default();
        match *message {
            Message::Opened {
                connection,
                listener,
                tls,
                peer,
                sni,
                ..
            } => {
                if self.connections.len() >= MOST_CONNECTIONS
                    || self.connections.contains_key(&connection)
                {
                    answer.control.push(Message::Close {
                        connection,
                        graceful: false,
                    });
                } else {
                    let redirect = self
                        .redirects
                        .get(usize::from(listener))
                        .copied()
                        .unwrap_or(false);
                    self.connections.insert(
                        connection,
                        Open {
                            http: Connection::new(self.options.clone()),
                            tls,
                            peer,
                            sni,
                            redirect,
                        },
                    );
                }
            }
            Message::Closed { connection, .. } => {
                self.connections.remove(&connection);
            }
            _ => {}
        }
        answer
    }

    /// A record of `connection`'s plaintext.
    pub fn record(
        &mut self,
        connection: u32,
        kind: Kind,
        payload: &[u8],
        site: &Site<'_>,
        date: &HttpDate,
    ) -> Answer {
        let mut answer = Answer::default();
        let Some(open) = self.connections.get_mut(&connection) else {
            // Its `Opened` may not have been read yet: kept, bounded; the
            // oldest past the bound is dropped and its connection reset.
            let mut payload_owned = Vec::new();
            if payload_owned.try_reserve_exact(payload.len()).is_err() {
                answer.control.push(Message::Close {
                    connection,
                    graceful: false,
                });
                return answer;
            }
            payload_owned.extend_from_slice(payload);
            self.early_bytes = self.early_bytes.saturating_add(payload.len());
            self.early.push((connection, kind, payload_owned));
            while self.early.len() > MOST_EARLY || self.early_bytes > MOST_EARLY_BYTES {
                let (gone, _, bytes) = self.early.remove(0);
                self.early_bytes = self.early_bytes.saturating_sub(bytes.len());
                answer.control.push(Message::Close {
                    connection: gone,
                    graceful: false,
                });
            }
            return answer;
        };
        match kind {
            Kind::Data => {
                let mut out = Vec::new();
                let here = here(open, connection, site);
                let after = open.http.receive(payload, &here, date, &mut out);
                for chunk in out.chunks(MOST_PAYLOAD) {
                    answer
                        .records
                        .push((connection, Kind::Data, chunk.to_vec()));
                }
                if after == After::Close {
                    answer.records.push((connection, Kind::End, Vec::new()));
                    answer.control.push(Message::Close {
                        connection,
                        graceful: true,
                    });
                    self.connections.remove(&connection);
                }
            }
            // The client finished sending: so does the server, once what
            // it answered is out, so that every process on the way ends the
            // connection and fg-net frees its place in the address's count
            // (a keep-alive connection a client closed was held for good).
            Kind::End => {
                answer.records.push((connection, Kind::End, Vec::new()));
                self.connections.remove(&connection);
            }
            Kind::Reset => {
                self.connections.remove(&connection);
            }
        }
        answer
    }

    /// `fg-proxy`'s answer to `connection`'s proxied request: written, and
    /// the connection's held bytes read after it.
    pub fn answered(
        &mut self,
        connection: u32,
        bytes: &[u8],
        close: bool,
        site: &Site<'_>,
        date: &HttpDate,
    ) -> Answer {
        let mut answer = Answer::default();
        let Some(open) = self.connections.get_mut(&connection) else {
            return answer;
        };
        let mut out = Vec::new();
        let here = here(open, connection, site);
        let after = open.http.proxy_answer(bytes, close, &here, date, &mut out);
        for chunk in out.chunks(MOST_PAYLOAD) {
            answer
                .records
                .push((connection, Kind::Data, chunk.to_vec()));
        }
        if after == After::Close {
            answer.records.push((connection, Kind::End, Vec::new()));
            answer.control.push(Message::Close {
                connection,
                graceful: true,
            });
            self.connections.remove(&connection);
        }
        answer
    }
}

/// The site as one open connection sees it.
fn here<'a>(open: &Open, connection: u32, site: &Site<'a>) -> Site<'a> {
    Site {
        tls: open.tls,
        peer: Some(open.peer),
        sni: open.tls.then_some(open.sni),
        redirect: open.redirect,
        connection,
        ..*site
    }
}
