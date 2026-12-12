//! `fg-http`'s side of the rings (`docs/PROCESSES.md` §4.2): the plaintext
//! of each connection arrives from `fg-tls` (or a cleartext listener's
//! `fg-net`) as records, after an [`Message::Opened`]; each connection's
//! requests are answered by its [`Connection`], and the responses go back as
//! records, cut to the ring's largest. A connection `fg-http` closes ends
//! with an end record and a [`Message::Close`].

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ferrgate_http1::{HttpDate, Options};
use ferrgate_proto::{Alpn, Message, StreamId};
use ferrgate_ring::{Kind, MOST_PAYLOAD};

use crate::{After, Connection, Site};

/// The most connections one `fg-http` holds.
pub const MOST_CONNECTIONS: usize = 4096;

/// What `fg-http` says back for a record.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Records for the ring back.
    pub records: Vec<(u32, Kind, Vec<u8>)>,
    /// Control messages back.
    pub control: Vec<Message>,
    /// Connections closed unserved, and why, for the log.
    pub refused: Vec<(u32, &'static str)>,
}

/// An open connection: its requests, and what its `Opened` said.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Open {
    http: Connection,
    tls: bool,
    alpn: Alpn,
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
}

impl Endpoint {
    /// No connection yet; each will read requests as `options` says.
    #[must_use]
    pub const fn new(options: Options) -> Endpoint {
        Endpoint {
            options,
            connections: BTreeMap::new(),
            redirects: Vec::new(),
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

    /// The protocol `connection` opened with, while it is open.
    #[must_use]
    pub fn alpn(&self, connection: u32) -> Option<Alpn> {
        self.connections.get(&connection).map(|open| open.alpn)
    }

    /// A control message from the ring's other end: `Opened` opens a
    /// connection; `Closed` forgets one. Past [`MOST_CONNECTIONS`], or for
    /// an id already open, it is refused with a reset. One that settled
    /// `h2` is ended cleanly, unserved: fg-http speaks HTTP/1.1 alone, and a
    /// valid plan offers no `h2` until it speaks HTTP/2 (fgconf's
    /// `SERVED`), so this is a guard, not a path.
    pub fn control(&mut self, message: &Message) -> Answer {
        let mut answer = Answer::default();
        match *message {
            Message::Opened {
                connection,
                listener,
                tls,
                alpn,
                peer,
                sni,
            } => {
                if alpn == Alpn::H2 {
                    answer.records.push((connection, Kind::End, Vec::new()));
                    answer.control.push(Message::Close {
                        connection,
                        graceful: true,
                    });
                    answer.refused.push((connection, "h2.not_served"));
                } else if self.connections.len() >= MOST_CONNECTIONS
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
                            alpn,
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
            // Bytes of a connection never opened: the peer is wrong.
            answer.control.push(Message::Close {
                connection,
                graceful: false,
            });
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
            // A UDP datagram on a stream's connection: the peer is wrong,
            // and the connection is dropped.
            Kind::Datagram => {
                answer.records.push((connection, Kind::Reset, Vec::new()));
                answer.control.push(Message::Close {
                    connection,
                    graceful: false,
                });
                self.connections.remove(&connection);
            }
        }
        answer
    }

    /// `fg-proxy`'s answer to request `id`: written on its connection, and
    /// the connection's held bytes read after it. An answer to a request the
    /// connection no longer awaits is dropped.
    pub fn answered(
        &mut self,
        id: StreamId,
        bytes: &[u8],
        close: bool,
        site: &Site<'_>,
        date: &HttpDate,
    ) -> Answer {
        let mut answer = Answer::default();
        let connection = id.connection;
        let Some(open) = self.connections.get_mut(&connection) else {
            return answer;
        };
        let mut out = Vec::new();
        let here = here(open, connection, site);
        let after = open
            .http
            .proxy_answer(id.stream, bytes, close, &here, date, &mut out);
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
