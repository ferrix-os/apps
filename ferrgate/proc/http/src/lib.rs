//! `fg-http`'s turn on one connection (`docs/PROCESSES.md` §4.1,
//! `docs/PROTOCOLS.md` §2): bytes from the client in, responses out.
//!
//! Requests are read by `ferrgate-http1`'s parser one at a time and answered
//! in order. The MVP's static route answers `GET` and `HEAD` from the sealed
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

use alloc::string::String;
use alloc::vec::Vec;

use ferrgate_files::{Fetch, Fetched, Files};
use ferrgate_http1::response::{self, Body, Context, Origin, Persist, Policy, Response};
use ferrgate_http1::{
    Event, Framing, HttpDate, Method, Options, Refusal, RequestHead, RequestParser, Version,
};

/// The most requests one connection is answered (`limits.keepalive_requests`).
pub const KEEPALIVE_REQUESTS: u32 = 1000;

/// A proxied route's upstream as `fg-http` sees it: `fg-proxy`, over its
/// channel.
pub trait Proxy {
    /// Send `head` and its `body` (empty for none) from the client at `peer`
    /// as request `id`, without waiting: its answer comes later, to
    /// [`Connection::proxy_answer`]. Whether it went.
    fn send(
        &self,
        id: u32,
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
    /// The connection's id: a proxied request's, whose answer comes back
    /// under it.
    pub connection: u32,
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

/// One connection's requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    parser: RequestParser,
    answered: u32,
    closed: bool,
    /// A proxied request waiting for the rest of its body.
    pending: Option<Pending>,
    /// A proxied request sent, its answer not yet back: the connection's
    /// next bytes wait in `held`, so answers keep their requests' order.
    awaiting: Option<Awaiting>,
    held: Vec<u8>,
}

/// A proxied request whose answer is awaited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Awaiting {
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
    /// A connection whose requests are read as `options` says.
    #[must_use]
    pub fn new(options: Options) -> Connection {
        Connection {
            parser: RequestParser::new(options),
            answered: 0,
            closed: false,
            pending: None,
            awaiting: None,
            held: Vec::new(),
        }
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
            if self.awaiting.is_some() {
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
                Event::Refused(refusal) => self.refused(refusal, site, date, out),
            }
        }
        After::Close
    }

    /// Answer one request head.
    fn request(&mut self, head: &RequestHead, site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        self.answered = self.answered.saturating_add(1);
        let persist = if !head.persist || self.answered >= KEEPALIVE_REQUESTS {
            Persist::Close
        } else if head.version == Version::Http10 {
            Persist::KeepAlive10
        } else {
            Persist::KeepAlive
        };
        let start = out.len();
        let route = self.routed(head, site, date, persist, out);
        if let Some((at, route)) = route {
            match route.target {
                Target::Files => self.files(head, route, site, date, persist, out),
                // Its body, if any, first: sent at the request's end.
                Target::Proxy(_) => return self.gather(head, at, site, date, persist, out),
                Target::Redirect { to, permanent } => {
                    let path = head
                        .path
                        .as_ref()
                        .map(|path| path.encode())
                        .unwrap_or_default();
                    let location = alloc::format!("{to}{path}");
                    let status = if permanent { 308 } else { 307 };
                    self.finish(
                        redirect(status, &location, site, date, persist, out),
                        persist,
                    );
                }
            }
            set_fields(out, start, route.headers);
        }
    }

    /// The router for `head`, or the answer when there is none: 421 when
    /// the Host is not the name the TLS handshake asked for, 404 when no
    /// router matches, 308 to https on a redirecting listener. A site with
    /// no routers sends every request to its files.
    fn routed<'s>(
        &mut self,
        head: &RequestHead,
        site: &Site<'s>,
        date: &HttpDate,
        persist: Persist,
        out: &mut Vec<u8>,
    ) -> Option<(usize, Route<'s>)> {
        let head_only = head.method == Method::Head;
        let host = head.authority.host.as_str();
        if site.tls
            && let Some(sni) = site.sni
            && !sni.as_bytes().is_empty()
            && !sni.as_bytes().eq_ignore_ascii_case(host.as_bytes())
        {
            self.finish(error(421, site, date, persist, head_only, out), persist);
            return None;
        }
        let segments = head.path.as_ref().map_or(&[][..], |path| path.segments());
        let route = if site.routes.is_empty() {
            Some((
                usize::MAX,
                Route {
                    hosts: &[],
                    prefix: &[],
                    strip: &[],
                    headers: &[],
                    target: Target::Files,
                },
            ))
        } else {
            site.routes
                .iter()
                .position(|route| route.matches(host, segments))
                .and_then(|at| Some((at, *site.routes.get(at)?)))
        };
        let Some((at, route)) = route else {
            self.finish(error(404, site, date, persist, head_only, out), persist);
            return None;
        };
        if site.redirect && !site.tls {
            // To the router's own host, checked above: never a URL from an
            // unchecked header.
            let path = head
                .path
                .as_ref()
                .map(|path| path.encode())
                .unwrap_or_default();
            let query = head
                .query
                .as_ref()
                .map(|query| alloc::format!("?{query}"))
                .unwrap_or_default();
            let location = alloc::format!("https://{host}{path}{query}");
            self.finish(redirect(308, &location, site, date, persist, out), persist);
            return None;
        }
        Some((at, route))
    }

    /// The static target: the file `fg-files` answers.
    #[allow(
        clippy::too_many_arguments,
        reason = "one request's whole context, as the other targets take it"
    )]
    fn files(
        &mut self,
        head: &RequestHead,
        route: Route<'_>,
        site: &Site<'_>,
        date: &HttpDate,
        persist: Persist,
        out: &mut Vec<u8>,
    ) {
        let head_only = head.method == Method::Head;
        if !matches!(head.method, Method::Get | Method::Head) {
            return self.finish(method_not_allowed(site, date, persist, out), persist);
        }
        if !matches!(head.framing, Framing::None | Framing::Length(0)) {
            return self.refused_status(413, site, date, head_only, out);
        }
        let Some(path) = head
            .path
            .as_ref()
            .and_then(|path| path.strip_prefix(route.strip))
        else {
            return self.finish(error(404, site, date, persist, head_only, out), persist);
        };
        let fetch = Fetch {
            segments: path.segments(),
            directory: path.ends_with_slash(),
            hidden: site.hidden,
            if_none_match: head.field("if-none-match"),
        };
        let written = match site.files.fetch(&fetch) {
            Fetched::Found {
                content_type,
                etag,
                contents,
            } => found(
                &Served {
                    content_type: &content_type,
                    contents: &contents,
                    etag: &etag,
                },
                site,
                date,
                persist,
                head_only,
                out,
            ),
            Fetched::NotModified { etag } => not_modified(&etag, site, date, persist, out),
            Fetched::NotFound => error(404, site, date, persist, head_only, out),
            Fetched::Unavailable => error(503, site, date, persist, head_only, out),
        };
        self.finish(written, persist);
    }

    /// The proxied target: the request and its `body` sent to `fg-proxy`,
    /// its answer awaited; 502 when it could not be sent.
    #[allow(
        clippy::too_many_arguments,
        reason = "one request's whole context, as the other targets take it"
    )]
    fn proxied(
        &mut self,
        head: &RequestHead,
        at: usize,
        route: Route<'_>,
        proxy: &dyn Proxy,
        body: &[u8],
        site: &Site<'_>,
        date: &HttpDate,
        persist: Persist,
        out: &mut Vec<u8>,
    ) {
        let head_only = head.method == Method::Head;
        let mut going = head.clone();
        going.path = head
            .path
            .as_ref()
            .and_then(|path| path.strip_prefix(route.strip));
        if going.path.is_none() {
            return self.finish(error(404, site, date, persist, head_only, out), persist);
        }
        let sent = site.peer.is_some_and(|peer| {
            proxy.send(site.connection, &going, body, &peer, site.tls, persist)
        });
        if sent {
            self.awaiting = Some(Awaiting { route: at, persist });
        } else {
            self.finish(error(502, site, date, persist, head_only, out), persist);
        }
    }

    /// The answer to the proxied request this connection awaits: written,
    /// the route's fields set on it, and the bytes held since read. Whether
    /// the connection goes on.
    pub fn proxy_answer(
        &mut self,
        bytes: &[u8],
        close: bool,
        site: &Site<'_>,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> After {
        let Some(awaiting) = self.awaiting.take() else {
            return if self.closed {
                After::Close
            } else {
                After::Open
            };
        };
        let start = out.len();
        out.extend_from_slice(bytes);
        if let Some(route) = site.routes.get(awaiting.route) {
            set_fields(out, start, route.headers);
        }
        self.finish(
            Ok(()),
            if close {
                Persist::Close
            } else {
                awaiting.persist
            },
        );
        let held = core::mem::take(&mut self.held);
        self.receive(&held, site, date, out)
    }

    /// A proxied request with a body: kept until its end, 413 when it says
    /// it is longer than [`MOST_BODY`].
    fn gather(
        &mut self,
        head: &RequestHead,
        route: usize,
        site: &Site<'_>,
        date: &HttpDate,
        persist: Persist,
        out: &mut Vec<u8>,
    ) {
        if let Framing::Length(length) = head.framing
            && !usize::try_from(length).is_ok_and(|length| length <= MOST_BODY)
        {
            return self.refused_status(413, site, date, false, out);
        }
        self.pending = Some(Pending {
            head: head.clone(),
            route,
            body: Vec::new(),
            persist,
        });
    }

    /// A piece of a proxied request's body; 413 once past [`MOST_BODY`].
    fn body(&mut self, data: &[u8], site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        if pending.body.len().saturating_add(data.len()) > MOST_BODY {
            self.pending = None;
            return self.refused_status(413, site, date, false, out);
        }
        pending.body.extend_from_slice(data);
    }

    /// A request's end: a proxied request with its body goes up.
    fn ended(&mut self, site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let Some(route) = site.routes.get(pending.route).copied() else {
            return self.finish(
                error(502, site, date, pending.persist, false, out),
                pending.persist,
            );
        };
        let Target::Proxy(proxy) = route.target else {
            return;
        };
        self.proxied(
            &pending.head,
            pending.route,
            route,
            proxy,
            &pending.body,
            site,
            date,
            pending.persist,
            out,
        );
    }

    /// After a response: close if it said so or could not be written.
    fn finish(&mut self, written: Result<(), Refusal>, persist: Persist) {
        if written.is_err() || persist == Persist::Close {
            self.closed = true;
        }
    }

    /// Answer a refusal, and close.
    fn refused(&mut self, refusal: Refusal, site: &Site<'_>, date: &HttpDate, out: &mut Vec<u8>) {
        self.refused_status(refusal.status(), site, date, false, out);
    }

    /// Answer `status` with ferrgate's page, and close.
    fn refused_status(
        &mut self,
        status: u16,
        site: &Site<'_>,
        date: &HttpDate,
        head_only: bool,
        out: &mut Vec<u8>,
    ) {
        let _ = error(status, site, date, Persist::Close, head_only, out);
        self.closed = true;
    }
}

/// A file, 200.
/// A file being answered.
struct Served<'b> {
    content_type: &'b str,
    contents: &'b [u8],
    etag: &'b [u8; 34],
}

fn found(
    file: &Served<'_>,
    site: &Site<'_>,
    date: &HttpDate,
    persist: Persist,
    head_only: bool,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    let mut response = Response::new(200);
    response.add("content-type", file.content_type.as_bytes())?;
    response.add("etag", file.etag)?;
    let html = file.content_type.starts_with("text/html");
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Static,
            html,
        },
    )?;
    let length = u64::try_from(file.contents.len()).unwrap_or(u64::MAX);
    response.write(date, Body::Length(length), persist, out)?;
    if head_only {
        return Ok(());
    }
    out.try_reserve(file.contents.len())
        .map_err(|_| Refusal::Exhausted)?;
    out.extend_from_slice(file.contents);
    Ok(())
}

/// 304, with the etag and no body.
fn not_modified(
    etag: &[u8; 34],
    site: &Site<'_>,
    date: &HttpDate,
    persist: Persist,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    let mut response = Response::new(304);
    response.add("etag", etag)?;
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Static,
            html: false,
        },
    )?;
    response.write(date, Body::None, persist, out)
}

/// 405, with `Allow`.
fn method_not_allowed(
    site: &Site<'_>,
    date: &HttpDate,
    persist: Persist,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    let mut page = Vec::new();
    response::error_page(405, &mut page)?;
    let mut response = Response::new(405);
    response.add("allow", b"GET, HEAD")?;
    response.add("content-type", b"text/html; charset=utf-8")?;
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Own,
            html: true,
        },
    )?;
    let length = u64::try_from(page.len()).unwrap_or(u64::MAX);
    response.write(date, Body::Length(length), persist, out)?;
    out.try_reserve(page.len())
        .map_err(|_| Refusal::Exhausted)?;
    out.extend_from_slice(&page);
    Ok(())
}

/// A redirect to `location`, with no body.
fn redirect(
    status: u16,
    location: &str,
    site: &Site<'_>,
    date: &HttpDate,
    persist: Persist,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    let mut response = Response::new(status);
    response.add("location", location.as_bytes())?;
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Own,
            html: false,
        },
    )?;
    response.write(date, Body::Length(0), persist, out)
}

/// A `headers` middleware's fields, set on the response written from
/// `start`: each after its status line. Names and values were checked by
/// `fgconf` (tokens, field bytes).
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

/// ferrgate's page for `status`.
fn error(
    status: u16,
    site: &Site<'_>,
    date: &HttpDate,
    persist: Persist,
    head_only: bool,
    out: &mut Vec<u8>,
) -> Result<(), Refusal> {
    response::error_response(
        status,
        site.tls,
        &site.policy,
        date,
        persist,
        head_only,
        out,
    )
}

#[cfg(test)]
mod tests;
