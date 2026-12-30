//! `fg-http`'s turn on one connection (`docs/PROCESSES.md` §4.1,
//! `docs/PROTOCOLS.md` §2): bytes from the client in, responses out.
//!
//! A request is answered in two halves. [`exchange`] routes the canonical
//! request and answers it as a value, whatever protocol carried it;
//! [`Connection`], HTTP/1.1's codec, reads requests with `ferrgate-http1`'s
//! parser one at a time, writes [`exchange`]'s answers in order, and keeps
//! what is HTTP/1.1's own: pipelining, keep-alive and `Connection: close`.
//! [`multiplex`] maps validated HPACK and QPACK fields to the exchange
//! and its answers back to fields. The stream codecs own DATA accounting,
//! END_STREAM or FIN and the lifetime of each [`StreamId`].
//!
//! The MVP's static route answers `GET` and `HEAD` from the sealed
//! files `fg-files` answers ([`ferrgate_files::Files`]), with the
//! secure headers of `docs/SECURITY.md` §2; any other method is 405 with
//! `Allow`. A request with a body the route will not take is refused with
//! 413 and the connection closed, never by reading the body and dropping it.
//! A refused request is answered with its status and ferrgate's own page,
//! and the connection closes; so does one past `keepalive_requests`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

pub mod endpoint;
/// Closed labels only. No path, query, header or peer data crosses the log channel.
pub fn labels(head: &RequestHead) -> [u8; 2] {
    let method = match head.method.as_str() {
        "GET" => 1,
        "HEAD" => 2,
        _ => 3,
    };
    let route = match head.path.as_ref().map(|p| p.segments()) {
        Some([]) => 1,
        Some([first, ..]) => match first.as_str() {
            "assets" | "status.js" | "status.css" | "style.css" | "index.html" | "status.html" => 2,
            "sample" | "metrics.json" => 3,
            "health.txt" => 4,
            "boot" | "activate" | "acme-ticket" | ".well-known" => 5,
            _ => 6,
        },
        None => 0,
    };
    [method, route]
}
/// Optional bounded per-dispatch log. Producers never wait for the consumer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    enabled: bool,
    records: Vec<(u16, [u8; 2])>,
    lost: u64,
}
impl Access {
    /// Enable before receiving bytes on an appliance connection.
    pub fn enable(&mut self) {
        self.enabled = true;
    }
    /// Record a prepared final reply.
    pub fn push(&mut self, status: u16, labels: [u8; 2]) {
        if !self.enabled {
            return;
        }
        if self.records.len() >= 32 || self.records.try_reserve(1).is_err() {
            self.lost = self.lost.saturating_add(1);
        } else {
            self.records.push((status, labels));
        }
    }
    /// Hand off each reply once and return the overflow count.
    pub fn drain(&mut self, mut emit: impl FnMut(u16, [u8; 2])) -> u64 {
        for (status, labels) in self.records.drain(..) {
            emit(status, labels);
        }
        core::mem::take(&mut self.lost)
    }
}
pub mod exchange;
pub mod fetches;
mod h2;
pub use h2::H2;
mod limit;
mod logbook;
pub use limit::Limiter;
pub use logbook::Logbook;
pub mod h3;
pub mod multiplex;
pub mod proxy_response;

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_files::Files;
use ferrgate_http1::response::{Body, Persist, Policy};
use ferrgate_http1::{Event, HttpDate, Options, RequestHead, RequestParser, Version};
pub use ferrgate_proto::StreamId;

use exchange::{Answer, Payload, Ready};

/// Default per-connection request limit (`limits.keepalive_requests`).
pub const KEEPALIVE_REQUESTS: u32 = 1000;

/// A proxied route's upstream as `fg-http` sees it: `fg-proxy`, over its
/// channel.
pub trait Proxy {
    /// Send `head` and its `body` (empty for none) from the client at `peer`
    /// as request `id`, without waiting: its answer comes later, under `id`,
    /// to [`Connection::proxy_answer`]. Whether it went.
    fn send(
        &self,
        id: StreamId,
        head: &RequestHead,
        body: &[u8],
        peer: &ferrgate_proto::Endpoint,
        tls: bool,
        persist: Persist,
    ) -> bool;
}

/// Where a router sends its requests.
#[derive(Clone, Copy)]
pub enum Target<'a> {
    /// The static service: `fg-files`.
    Files,
    /// A proxy service: `fg-proxy`.
    Proxy(&'a dyn Proxy),
    /// A redirect service: `to` and the request's path.
    Redirect {
        /// Scheme and host.
        to: &'a str,
        /// 308, else 307.
        permanent: bool,
    },
}

/// A router of the plan, as `fg-http` follows it (`docs/ROUTING.md` §2):
/// the hosts and the path prefix it matches, its middlewares, its target.
#[derive(Clone, Copy)]
pub struct Route<'a> {
    /// The hosts: exact names or one leading wildcard label.
    pub hosts: &'a [String],
    /// The path prefix, by segment; empty for every path.
    pub prefix: &'a [String],
    /// A `strip_prefix` middleware's segments, removed before the target.
    pub strip: &'a [String],
    /// A `headers` middleware's fields, set on its responses.
    pub headers: &'a [(String, String)],
    /// Where its requests go.
    pub target: Target<'a>,
}

impl Route<'_> {
    /// Whether it matches `host` and `path`.
    fn matches(&self, host: &str, path: &[String]) -> bool {
        self.hosts
            .iter()
            .any(|pattern| pattern == host || ferrgate_fgconf::plan::covers(pattern, host))
            && path.starts_with(self.prefix)
    }
}

/// What a static site serves, and how.
#[derive(Clone, Copy)]
pub struct Site<'a> {
    /// Where its files come from: `fg-files` over its channel, or a bundle
    /// in this process.
    pub files: &'a dyn Files,
    /// Whether the connection is TLS: the secure headers it gets.
    pub tls: bool,
    /// The secure headers' values.
    pub policy: Policy,
    /// Whether hidden names are served.
    pub hidden: bool,
    /// The plan's routers, in their order; none at all serves the files to
    /// every host.
    pub routes: &'a [Route<'a>],
    /// The client, once its connection is open.
    pub peer: Option<ferrgate_proto::Endpoint>,
    /// The name the client's TLS handshake asked for, once it is open.
    pub sni: Option<ferrgate_proto::Name>,
    /// Whether the connection's listener redirects every request to https.
    pub redirect: bool,
    /// The connection's id: with a request's stream, the [`StreamId`] a
    /// proxied answer comes back under.
    pub connection: u32,
    /// How many requests each client may send, if there is a limit.
    pub limiter: Option<&'a Limiter>,
    /// Where the requests answered are noted, if anywhere.
    pub log: Option<&'a Logbook>,
}

/// Whether the connection goes on after a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum After {
    /// It stays open for more.
    Open,
    /// Close it once the responses are written: a refusal, `close`, or the
    /// request limit.
    Close,
}

/// One HTTP/1.1 connection's requests: HTTP/1.1's codec over [`exchange`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    parser: RequestParser,
    /// Requests read so far; the latest one's stream number on this
    /// connection, so its [`StreamId`] is `(connection, answered)`.
    answered: u32,
    request_limit: u32,
    /// Optional access events for the owning transport.
    pub access: Access,
    labels: [u8; 2],
    results: [u64; 2],
    detail: [u64; 4],
    closed: bool,
    /// A proxied request waiting for the rest of its body.
    pending: Option<Pending>,
    /// A proxied request sent, its answer not yet back: the connection's
    /// next bytes wait in `held`, so answers keep their requests' order.
    awaiting: Option<Awaiting>,
    file: Option<(exchange::FileRequest, Persist)>,
    held: Vec<u8>,
}

/// A proxied request whose answer is awaited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Awaiting {
    /// Its stream number on this connection: an answer under another is
    /// not its own.
    stream: u32,
    /// Its router, by its place in the site's routes.
    route: usize,
    persist: Persist,
}

/// The longest request body carried to a proxied route: buffered whole,
/// 413 past it.
pub const MOST_BODY: usize = 32_768;

/// A proxied request whose body is still coming.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pending {
    head: RequestHead,
    /// Its router, by its place in the site's routes.
    route: usize,
    body: Vec<u8>,
    persist: Persist,
}

impl Connection {
    /// The stream an upstream works on, if any.
    pub(crate) fn upstream(&self) -> Option<u32> {
        self.awaiting.map(|awaiting| awaiting.stream)
    }

    /// A connection whose requests are read as `options` says.
    #[must_use]
    pub fn new(options: Options) -> Connection {
        Self::with_request_limit(options, KEEPALIVE_REQUESTS)
    }

    /// Build an HTTP/1 connection with a bounded lifetime in requests.
    /// Clamp to 1..=10,000. A zero value disables reuse.
    #[must_use]
    pub fn with_request_limit(options: Options, max_requests: u32) -> Connection {
        Connection {
            request_limit: max_requests.clamp(1, 10_000),
            parser: RequestParser::new(options),
            answered: 0,
            access: Access::default(),
            labels: [0; 2],
            results: [0; 2],
            detail: [0; 4],
            closed: false,
            pending: None,
            awaiting: None,
            file: None,
            held: Vec::new(),
        }
    }

    /// Drain counts for 4xx, 404, 500 and 503.
    pub fn take_detail(&mut self) -> [u64; 4] {
        core::mem::take(&mut self.detail)
    }
    /// Completed final responses, split at status 400.
    pub fn take_results(&mut self) -> [u64; 2] {
        core::mem::take(&mut self.results)
    }
    /// How many requests it has answered.
    #[must_use]
    pub const fn answered(&self) -> u32 {
        self.answered
    }

    /// Read `input` and append the responses it earns to `out`.
    pub fn receive(
        &mut self,
        input: &[u8],
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let mut rest = input;
        while !self.closed {
            if self.awaiting.is_some() || self.file.is_some() {
                if self.held.len().saturating_add(rest.len()) > 65_536
                    || self.held.try_reserve(rest.len()).is_err()
                {
                    self.closed = true;
                    return After::Close;
                }
                // Pipelined bytes after a proxied request: read once its
                // answer is written.
                self.held.extend_from_slice(rest);
                return After::Open;
            }
            let (taken, event) = self.parser.advance(rest);
            rest = rest.get(taken..).unwrap_or(&[]);
            match event {
                Event::NeedMore => return After::Open,
                Event::Head(head) => self.request(&head, site, date, out),
                // A proxied route's body is gathered to its end; the static
                // route takes none, and one that is not refused is empty.
                Event::Data(data) => self.body(data, site, date, out),
                Event::End => self.ended(site, date, out),
                Event::Refused(refusal) => {
                    let reason = Some(refusal.code());
                    let answer = exchange::unread(refusal.status(), reason, site, false);
                    self.write(answer, Persist::Close, date, out);
                }
            }
        }
        After::Close
    }

    /// Answer one request head.
    fn request(&mut self, head: &RequestHead, site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        self.labels = labels(head);
        self.answered = self.answered.saturating_add(1);
        let persist = if !head.persist || self.answered >= self.request_limit {
            Persist::Close
        } else if head.version == Version::Http10 {
            Persist::KeepAlive10
        } else {
            Persist::KeepAlive
        };
        let id = StreamId {
            connection: site.connection,
            stream: self.answered,
        };
        match exchange::start(head, site, Some(id)) {
            Answer::Fetching(request) => self.file = Some((request, persist)),
            Answer::Gather { route } => {
                self.pending = Some(Pending {
                    head: head.clone(),
                    route,
                    body: Vec::new(),
                    persist,
                });
            }
            answer => self.write(answer, persist, date, out),
        }
    }

    /// Write `answer` to the request read last, its connection going on as
    /// `persist` says unless the answer ends it.
    fn waiting_file(&self, stream: u32, ticket: u64) -> bool {
        self.answered == stream && self.file.is_some_and(|(req, _)| req.ticket == ticket)
    }

    fn fetched(
        &mut self,
        file: ferrgate_files::Fetched,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let Some((request, persist)) = self.file.take() else {
            return After::Open;
        };
        self.write(exchange::fetched(request, file, site), persist, date, out);
        let held = core::mem::take(&mut self.held);
        self.receive(&held, site, date, out)
    }

    fn write(&mut self, answer: Answer, persist: Persist, date: &HttpDate, out: &mut Vec<u8>) {
        match answer {
            Answer::Ready(ready) => {
                let persist = if ready.refused {
                    Persist::Close
                } else {
                    persist
                };
                let written = write_ready(&ready, date, persist, out);
                if written.is_ok() && ready.response.status >= 200 {
                    let status = ready.response.status;
                    self.access.push(status, core::mem::take(&mut self.labels));
                    count_reply(status, &mut self.detail, &mut self.results);
                }
                self.finish(written.is_ok(), persist);
            }
            // The router's place is the pending request's, which sent it.
            Answer::Proxied | Answer::Gather { .. } | Answer::Fetching(_) => {}
            Answer::Failed => self.closed = true,
        }
    }

    /// The answer to proxied request `stream` of this connection: written,
    /// the route's fields set on it, and the bytes held since read. An
    /// answer to a request this connection does not await is dropped.
    /// Whether the connection goes on.
    pub fn proxy_answer(
        &mut self,
        stream: u32,
        bytes: &[u8],
        close: bool,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let Some(awaiting) = self.awaiting.filter(|awaiting| awaiting.stream == stream) else {
            return if self.closed {
                After::Close
            } else {
                After::Open
            };
        };
        self.awaiting = None;
        let start = out.len();
        out.extend_from_slice(bytes);
        if let Some(route) = site.routes.get(awaiting.route) {
            set_fields(out, start, route.headers);
        }
        self.finish(
            true,
            if close {
                Persist::Close
            } else {
                awaiting.persist
            },
        );
        let held = core::mem::take(&mut self.held);
        self.receive(&held, site, date, out)
    }

    /// A piece of a proxied request's body; 413 once past [`MOST_BODY`].
    fn body(&mut self, data: &[u8], site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        if pending.body.len().saturating_add(data.len()) > MOST_BODY {
            self.pending = None;
            let answer = exchange::refusal(413, site, false);
            return self.write(answer, Persist::Close, date, out);
        }
        pending.body.extend_from_slice(data);
    }

    /// A request's end: a proxied request with its body goes up.
    fn ended(&mut self, site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let id = StreamId {
            connection: site.connection,
            stream: self.answered,
        };
        let answer = exchange::proxy(
            &pending.head,
            pending.route,
            &pending.body,
            site,
            id,
            pending.persist,
        );
        if answer == Answer::Proxied {
            self.awaiting = Some(Awaiting {
                stream: self.answered,
                route: pending.route,
                persist: pending.persist,
            });
        } else {
            self.write(answer, pending.persist, date, out);
        }
    }

    /// After a response: close if it said so or could not be written.
    fn finish(&mut self, written: bool, persist: Persist) {
        if !written || persist == Persist::Close {
            self.closed = true;
        }
    }
}

/// A [`Ready`] answer as HTTP/1.1: its head framed by its body's length (no
/// framing field for none), then the body unless the request was `HEAD`.
fn write_ready(
    ready: &Ready,
    date: &HttpDate,
    persist: Persist,
    out: &mut Vec<u8>,
) -> Result<(), ferrgate_http1::Refusal> {
    let framing = ready.body.length().map_or(Body::None, Body::Length);
    ready.response.write(date, framing, persist, out)?;
    if ready.head_only {
        return Ok(());
    }
    if let Payload::Bytes(bytes) = &ready.body {
        out.try_reserve(bytes.len())
            .map_err(|_| ferrgate_http1::Refusal::Exhausted)?;
        out.extend_from_slice(bytes);
    }
    Ok(())
}

/// A `headers` middleware's fields, set on a proxied answer written from
/// `start`: each after its status line. `fg-proxy` answers with the whole
/// HTTP/1.1 response, so its fields are set in its text. Names and values
/// were checked by `fgconf` (tokens, field bytes).
fn set_fields(out: &mut Vec<u8>, start: usize, fields: &[(String, String)]) {
    let Some(line) = out
        .get(start..)
        .and_then(|written| written.windows(2).position(|two| two == b"\r\n"))
    else {
        return;
    };
    let mut at = start.saturating_add(line).saturating_add(2);
    for (name, value) in fields {
        let field = alloc::format!("{name}: {value}\r\n");
        let _ = out.splice(at..at, field.bytes());
        at = at.saturating_add(field.len());
    }
}

fn count_reply(status: u16, detail: &mut [u64; 4], results: &mut [u64; 2]) {
    for (total, matches) in detail.iter_mut().zip([
        (400..500).contains(&status),
        status == 404,
        status == 500,
        status == 503,
    ]) {
        *total = total.saturating_add(u64::from(matches));
    }
    if let Some(slot) = results.get_mut(usize::from(status >= 400)) {
        *slot = slot.saturating_add(1);
    }
}

#[cfg(test)]
mod tests;
