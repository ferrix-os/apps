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
    /// The client's whole response to `head` from the client at `peer`, and
    /// whether to close the connection after it; `None` when `fg-proxy` did
    /// not answer.
    fn forward(
        &self,
        head: &RequestHead,
        peer: &ferrgate_proto::Endpoint,
        tls: bool,
        persist: Persist,
    ) -> Option<(Vec<u8>, bool)>;
}

/// A proxied route: requests whose path's first segment is `prefix` go to
/// `proxy`.
#[derive(Clone, Copy)]
pub struct Route<'a> {
    /// The path's first segment.
    pub prefix: &'a str,
    /// Where they go.
    pub proxy: &'a dyn Proxy,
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
    /// The proxied route, if the site has one.
    pub proxy: Option<Route<'a>>,
    /// The client, once its connection is open.
    pub peer: Option<ferrgate_proto::Endpoint>,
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
}

impl Connection {
    /// A connection whose requests are read as `options` says.
    #[must_use]
    pub fn new(options: Options) -> Connection {
        Connection {
            parser: RequestParser::new(options),
            answered: 0,
            closed: false,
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
            let (taken, event) = self.parser.advance(rest);
            rest = rest.get(taken..).unwrap_or(&[]);
            match event {
                Event::NeedMore => return After::Open,
                Event::Head(head) => self.request(&head, site, date, out),
                // The static route takes no body; one that is not refused
                // is empty, and its end is the request's.
                Event::Data(_) | Event::End => {}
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
        let head_only = head.method == Method::Head;
        if let Some(route) = site.proxy
            && head.path.as_ref().is_some_and(|path| {
                path.segments()
                    .first()
                    .is_some_and(|first| first.as_str() == route.prefix)
            })
        {
            return self.proxied(head, site, date, persist, head_only, out);
        }
        if !matches!(head.method, Method::Get | Method::Head) {
            return self.finish(method_not_allowed(site, date, persist, out), persist);
        }
        if !matches!(head.framing, Framing::None | Framing::Length(0)) {
            return self.refused_status(413, site, date, head_only, out);
        }
        let Some(path) = &head.path else {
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

    /// After a response: close if it said so or could not be written.
    /// A request on the proxied route: `fg-proxy`'s answer, or 502 when it
    /// gave none. A body is not carried yet: 413, as on the static route.
    fn proxied(
        &mut self,
        head: &RequestHead,
        site: &Site<'_>,
        date: &HttpDate,
        persist: Persist,
        head_only: bool,
        out: &mut Vec<u8>,
    ) {
        if !matches!(head.framing, Framing::None | Framing::Length(0)) {
            return self.refused_status(413, site, date, head_only, out);
        }
        let answered = match (site.proxy, site.peer) {
            (Some(route), Some(peer)) => route.proxy.forward(head, &peer, site.tls, persist),
            _ => None,
        };
        match answered {
            Some((bytes, close)) => {
                out.extend_from_slice(&bytes);
                self.finish(Ok(()), if close { Persist::Close } else { persist });
            }
            None => self.finish(error(502, site, date, persist, head_only, out), persist),
        }
    }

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
