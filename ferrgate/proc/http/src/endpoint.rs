//! `fg-http`'s side of the rings (`docs/PROCESSES.md` §4.2): the plaintext
//! of each connection arrives from `fg-tls` (or a cleartext listener's
//! `fg-net`) as records, after an [`Message::Opened`]; each connection's
//! requests are answered by its [`Connection`], and the responses go back as
//! records, cut to the ring's largest. A connection `fg-http` closes ends
//! with an end record and a [`Message::Close`].

use crate::h2::H2;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ferrgate_http1::{HttpDate, Options};
use ferrgate_proto::{Alpn, Message, StreamId};
use ferrgate_ring::{Kind, MOST_PAYLOAD};

use crate::{After, Connection, Site};

/// The most connections one `fg-http` holds.
pub const MOST_CONNECTIONS: usize = 4096;
/// What all HTTP/2 connections may hold for their streams together: the unit
/// has 32 MiB for everything.
const MOST_BUFFERED: usize = 12 << 20;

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
enum Codec {
    Http1(Box<Connection>),
    H2(Box<H2>),
}

struct Open {
    http: Codec,
    tls: bool,
    alpn: Alpn,
    peer: ferrgate_proto::Endpoint,
    sni: ferrgate_proto::Name,
    redirect: bool,
}

/// Take what `codec` has answered since last asked into `replies`.
fn count(replies: &mut [u64; 6], codec: &mut Codec) {
    let ([good, bad], [client, missing, failed, unavailable]) = match codec {
        Codec::Http1(http) => (http.take_results(), http.take_detail()),
        Codec::H2(http) => http.take_counts(),
    };
    let given = [good, bad, client, missing, failed, unavailable];
    for (total, given) in replies.iter_mut().zip(given) {
        *total = total.saturating_add(given);
    }
}

/// `fg-http`'s connections, as the rings carry them.
pub struct Endpoint {
    h2: Vec<bool>,
    streams: u32,
    window: u32,
    now_ms: u64,
    options: Options,
    connections: BTreeMap<u32, Open>,
    /// Whether each listener, by the plan's index, redirects to https.
    redirects: Vec<bool>,
    /// Replies given: below status 400 and from it; of the latter those below
    /// 500, the 404s, the 500s and the 503s.
    replies: [u64; 6],
    /// What the HTTP/2 connections hold for their streams.
    buffered: usize,
    /// Requests given up while an upstream worked on them.
    gone: Vec<StreamId>,
}

impl Endpoint {
    /// No connection yet; each will read requests as `options` says.
    #[must_use]
    pub const fn new(options: Options) -> Endpoint {
        Endpoint {
            options,
            h2: Vec::new(),
            streams: 0,
            window: 0,
            now_ms: 0,
            connections: BTreeMap::new(),
            redirects: Vec::new(),
            replies: [0; 6],
            buffered: 0,
            gone: Vec::new(),
        }
    }

    /// The same, with the listeners that redirect every request to https,
    /// by the plan's index.
    #[must_use]
    pub fn with_redirects(mut self, redirects: Vec<bool>) -> Endpoint {
        self.redirects = redirects;
        self
    }

    /// Enable HTTP/2 on the selected TLS links only. The caller supplies
    /// the plan's concurrent stream limit and connection receive window.
    #[must_use]
    pub fn with_h2(mut self, listeners: Vec<bool>, streams: u32, window: u32) -> Self {
        self.h2 = listeners;
        self.streams = streams;
        self.window = window;
        self
    }

    /// The requests given up since last asked while an upstream worked on them:
    /// nobody waits for their answers any more.
    pub fn take_gone(&mut self) -> Vec<StreamId> {
        core::mem::take(&mut self.gone)
    }

    /// Before `connection` does anything: how much it may hold.
    fn make_room(&mut self, connection: u32) {
        if let Some(Open {
            http: Codec::H2(http),
            ..
        }) = self.connections.get_mut(&connection)
        {
            self.buffered = self.buffered.saturating_sub(http.buffered());
            http.set_room(MOST_BUFFERED.saturating_sub(self.buffered));
        }
    }

    /// After it: what it holds now, and what it gave up.
    fn settle(&mut self, connection: u32) {
        if let Some(Open {
            http: Codec::H2(http),
            ..
        }) = self.connections.get_mut(&connection)
        {
            self.buffered = self.buffered.saturating_add(http.buffered());
            let gone = http.take_gone().into_iter();
            self.gone
                .extend(gone.map(|stream| StreamId { connection, stream }));
        }
    }

    /// Forget `connection`, which [`Self::settle`] counted.
    fn forget(&mut self, connection: u32) {
        let Some(open) = self.connections.remove(&connection) else {
            return;
        };
        let streams: Vec<u32> = match &open.http {
            Codec::Http1(http) => http.upstream().into_iter().collect(),
            Codec::H2(http) => {
                self.buffered = self.buffered.saturating_sub(http.buffered());
                http.upstream().collect()
            }
        };
        self.gone.extend(
            streams
                .into_iter()
                .map(|stream| StreamId { connection, stream }),
        );
    }

    /// Set the monotonic time for the next turn's flood budgets.
    pub fn set_time(&mut self, now_ms: u64) {
        self.now_ms = self.now_ms.max(now_ms);
    }

    /// Advance HTTP/2 deadlines even if no ring has received any bytes.
    pub fn tick(&mut self, now_ms: u64) -> Answer {
        self.set_time(now_ms);
        let mut answer = Answer::default();
        let ids: Vec<u32> = self.connections.keys().copied().collect();
        for id in ids {
            self.make_room(id);
            let Some(Open {
                http: Codec::H2(http),
                ..
            }) = self.connections.get_mut(&id)
            else {
                continue;
            };
            let mut out = Vec::new();
            let after = http.tick(self.now_ms, &mut out);
            self.settle(id);
            for chunk in out.chunks(MOST_PAYLOAD) {
                answer.records.push((id, Kind::Data, chunk.to_vec()));
            }
            if after == After::Close {
                answer.records.push((id, Kind::End, Vec::new()));
                answer.control.push(Message::Close {
                    connection: id,
                    graceful: true,
                });
                self.forget(id);
            }
        }
        answer
    }

    /// Replies given by all connections so far: below status 400 and from it;
    /// of the latter those below 500, the 404s, the 500s and the 503s. A proxied route's are its upstream's, and not counted.
    #[must_use]
    pub const fn replies(&self) -> [u64; 6] {
        self.replies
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
    /// an id already open, it is refused with a reset. HTTP/2 requires
    /// both TLS and an explicit listener opt-in.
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
                if self.connections.len() >= MOST_CONNECTIONS
                    || self.connections.contains_key(&connection)
                {
                    answer.control.push(Message::Close {
                        connection,
                        graceful: false,
                    });
                    return answer;
                }
                let http = if alpn == Alpn::H2 {
                    let mut out = Vec::new();
                    let enabled = tls && self.h2.get(usize::from(listener)) == Some(&true);
                    let Some(codec) = enabled
                        .then(|| H2::open(self.streams, self.window, self.now_ms, &mut out))
                        .flatten()
                    else {
                        answer.records.push((connection, Kind::End, Vec::new()));
                        answer.control.push(Message::Close {
                            connection,
                            graceful: true,
                        });
                        answer.refused.push((connection, "h2.not_served"));
                        return answer;
                    };
                    answer.records.push((connection, Kind::Data, out));
                    Codec::H2(Box::new(codec))
                } else {
                    Codec::Http1(Box::new(Connection::new(self.options.clone())))
                };
                let redirect = self
                    .redirects
                    .get(usize::from(listener))
                    .copied()
                    .unwrap_or(false);
                self.connections.insert(
                    connection,
                    Open {
                        http,
                        tls,
                        alpn,
                        peer,
                        sni,
                        redirect,
                    },
                );
            }
            Message::Closed { connection, .. } => {
                self.forget(connection);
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
        self.make_room(connection);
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
                let after = match &mut open.http {
                    Codec::Http1(http) => http.receive(payload, &here, date, &mut out),
                    Codec::H2(http) => http.receive(payload, &here, date, self.now_ms, &mut out),
                };
                count(&mut self.replies, &mut open.http);
                self.settle(connection);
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
                    self.forget(connection);
                }
            }
            // The client finished sending: so does the server, once what
            // it answered is out, so that every process on the way ends the
            // connection and fg-net frees its place in the address's count
            // (a keep-alive connection a client closed was held for good).
            Kind::End => {
                self.settle(connection);
                answer.records.push((connection, Kind::End, Vec::new()));
                self.forget(connection);
            }
            Kind::Reset => {
                self.settle(connection);
                self.forget(connection);
            }
            // A UDP datagram on a stream's connection: the peer is wrong,
            // and the connection is dropped.
            Kind::Datagram => {
                self.settle(connection);
                answer.records.push((connection, Kind::Reset, Vec::new()));
                answer.control.push(Message::Close {
                    connection,
                    graceful: false,
                });
                self.forget(connection);
            }
        }
        answer
    }

    /// True only for the precise request still waiting on this ticket.
    #[must_use]
    pub fn waiting_file(&self, id: StreamId, ticket: u64) -> bool {
        self.connections
            .get(&id.connection)
            .is_some_and(|open| match &open.http {
                Codec::Http1(http) => http.waiting_file(id.stream, ticket),
                Codec::H2(http) => http.waiting_file(id.stream, ticket),
            })
    }

    /// A complete file response. Ignore late replies even when connection
    /// and stream numbers have already been reused.
    pub fn fetched(
        &mut self,
        id: StreamId,
        ticket: u64,
        file: ferrgate_files::Fetched,
        site: &Site<'_>,
        date: &HttpDate,
    ) -> Answer {
        if !self.waiting_file(id, ticket) {
            return Answer::default();
        }
        self.complete(id, site, |codec, here, out| match codec {
            Codec::Http1(http) => http.fetched(file, here, date, out),
            Codec::H2(http) => http.fetched(id.stream, file, here, date, out),
        })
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
        self.complete(id, site, |codec, here, out| match codec {
            Codec::Http1(http) => http.proxy_answer(id.stream, bytes, close, here, date, out),
            Codec::H2(http) => http.answered(id.stream, bytes, here, date, out),
        })
    }

    fn complete(
        &mut self,
        id: StreamId,
        site: &Site<'_>,
        finish: impl FnOnce(&mut Codec, &Site<'_>, &mut Vec<u8>) -> After,
    ) -> Answer {
        let mut answer = Answer::default();
        let connection = id.connection;
        self.make_room(connection);
        let Some(open) = self.connections.get_mut(&connection) else {
            return answer;
        };
        let mut out = Vec::new();
        let here = here(open, connection, site);
        let after = finish(&mut open.http, &here, &mut out);
        count(&mut self.replies, &mut open.http);
        self.settle(connection);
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
            self.forget(connection);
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
