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

/// What `fg-http` says back for a record.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Records for the ring back.
    pub records: Vec<(u32, Kind, Vec<u8>)>,
    /// Control messages back.
    pub control: Vec<Message>,
}

/// `fg-http`'s connections, as the rings carry them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    options: Options,
    connections: BTreeMap<u32, (Connection, bool, ferrgate_proto::Endpoint)>,
}

impl Endpoint {
    /// No connection yet; each will read requests as `options` says.
    #[must_use]
    pub const fn new(options: Options) -> Endpoint {
        Endpoint {
            options,
            connections: BTreeMap::new(),
        }
    }

    /// How many connections are open.
    #[must_use]
    pub fn open(&self) -> usize {
        self.connections.len()
    }

    /// A control message from the ring's other end: `Opened` opens a
    /// connection; `Closed` forgets one. Past [`MOST_CONNECTIONS`], or for
    /// an id already open, it is refused with a reset.
    pub fn control(&mut self, message: &Message) -> Answer {
        let mut answer = Answer::default();
        match *message {
            Message::Opened {
                connection,
                tls,
                peer,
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
                    self.connections.insert(
                        connection,
                        (Connection::new(self.options.clone()), tls, peer),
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
        let Some((http, tls, peer)) = self.connections.get_mut(&connection) else {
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
                let here = Site {
                    tls: *tls,
                    peer: Some(*peer),
                    ..*site
                };
                let after = http.receive(payload, &here, date, &mut out);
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
            Kind::End | Kind::Reset => {
                self.connections.remove(&connection);
            }
        }
        answer
    }
}
