//! A request's answer, whichever protocol carried it (`docs/ROUTING.md` §2,
//! `docs/PROTOCOLS.md` §1 rule 5).
//!
//! A request reaches this module as one canonical [`RequestHead`], read by
//! HTTP/1.1's parser today and by HTTP/2's and HTTP/3's later, and leaves it
//! as an [`Answer`]: a response as a value ([`Ready`]), or the news that it
//! went to `fg-proxy` and its answer comes later under its [`StreamId`].
//! Nothing here writes a byte of any protocol: the HTTP/1.1 codec
//! ([`crate::Connection`]) writes a [`Ready`] as a status line and fields,
//! and an HTTP/2 or HTTP/3 codec writes the same value as `HEADERS` and
//! `DATA` frames. So routing, the secure headers, the middlewares and every
//! target answer one way on every protocol, and a protocol's codec keeps
//! only what is its own: framing, ordering, and what ends a connection.

use alloc::vec::Vec;

use ferrgate_files::{Accepts, Encoding, Fetch, Fetched};
use ferrgate_http1::response::{self, Context, Origin, Persist, Response};
use ferrgate_http1::{Framing, Method, Refusal, RequestHead};
use ferrgate_proto::StreamId;

use crate::{MOST_BODY, Route, Site, Target};

/// What becomes of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// A response to write now.
    Ready(Ready),
    /// A proxied route's request: its body is gathered to its end (at most
    /// [`MOST_BODY`]), then given to [`proxy`]. `route` is its router's place
    /// in the site's routes.
    Gather {
        /// The router.
        route: usize,
    },
    /// Awaiting a file from the channel under this ticket.
    Fetching(FileRequest),
    /// Sent to `fg-proxy`; its answer comes back under the request's
    /// [`StreamId`].
    Proxied,
    /// No answer could be made (memory is short): end the request's
    /// connection, or its stream.
    Failed,
}

/// State retained while the file service answers. The ticket also
/// distinguishes a previous connection that used the same stream key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileRequest {
    /// Unique on the files link.
    pub ticket: u64,
    route: usize,
    head_only: bool,
}

/// A response as a value: any protocol's codec writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    /// The status and fields, the secure headers and the route's own
    /// fields set; no framing field, which the codec adds.
    pub response: Response,
    /// The body.
    pub body: Payload,
    /// A `HEAD` request: the head as for `GET`, the body not sent.
    pub head_only: bool,
    /// The request was refused: HTTP/1.1 closes the connection after it,
    /// since what follows on the connection cannot be trusted to be read as
    /// the client meant. A multiplexed protocol ends the stream alone.
    pub refused: bool,
}

/// A response's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    /// None at all, not even a zero length: 304 (RFC 9110 §15.4.5).
    None,
    /// These bytes; a redirect's are empty, framed as a zero length.
    Bytes(Vec<u8>),
}

impl Payload {
    /// Its length, for the codec's framing; none for [`Payload::None`].
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        match self {
            Payload::None => None,
            Payload::Bytes(bytes) => Some(u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
        }
    }
}

/// Begin answering `head`: route it and answer it, or say its body is
/// wanted first ([`Answer::Gather`]).
#[must_use]
pub fn begin(head: &RequestHead, site: &Site<'_>) -> Answer {
    start(head, site, None)
}

pub(crate) fn start(head: &RequestHead, site: &Site<'_>, id: Option<StreamId>) -> Answer {
    let answer = answered(head, site, id);
    if let Some(log) = site.log {
        match &answer {
            Answer::Ready(ready) => {
                log.answered(head, site.peer.as_ref(), ready.response.status, sent(ready))
            }
            Answer::Fetching(request) => log.waits(request.ticket, head, site.peer.as_ref()),
            Answer::Gather { .. } | Answer::Proxied | Answer::Failed => {}
        }
    }
    answer
}

/// How many bytes of body `ready` sends.
fn sent(ready: &Ready) -> usize {
    match &ready.body {
        Payload::Bytes(bytes) if !ready.head_only => bytes.len(),
        _ => 0,
    }
}

fn answered(head: &RequestHead, site: &Site<'_>, id: Option<StreamId>) -> Answer {
    let (at, route) = match routed(head, site) {
        Ok(routed) => routed,
        Err(answer) => return answer,
    };
    let answer = match route.target {
        Target::Files => files(head, route, site, at, id),
        Target::Proxy(_) => {
            if let Framing::Length(length) = head.framing
                && !usize::try_from(length).is_ok_and(|length| length <= MOST_BODY)
            {
                return refusal(413, site, false);
            }
            return Answer::Gather { route: at };
        }
        Target::Redirect { to, permanent } => {
            let path = head
                .path
                .as_ref()
                .map(|path| path.encode())
                .unwrap_or_default();
            let location = alloc::format!("{to}{path}");
            let status = if permanent { 308 } else { 307 };
            ready(redirect(status, &location, site))
        }
    };
    with_fields(answer, route.headers)
}

/// Send `head` and its gathered `body` to router `at`'s proxy as request
/// `id`. `persist` is what the client's HTTP/1.1 connection does after it,
/// which `fg-proxy` writes into the response it makes.
#[must_use]
pub fn proxy(
    head: &RequestHead,
    at: usize,
    body: &[u8],
    site: &Site<'_>,
    id: StreamId,
    persist: Persist,
) -> Answer {
    let head_only = head.method == Method::Head;
    let Some(route) = site.routes.get(at).copied() else {
        return error(502, site, head_only);
    };
    let Target::Proxy(proxy) = route.target else {
        return error(502, site, head_only);
    };
    let mut going = head.clone();
    going.path = head
        .path
        .as_ref()
        .and_then(|path| path.strip_prefix(route.strip));
    if going.path.is_none() {
        return error(404, site, head_only);
    }
    let sent = site
        .peer
        .is_some_and(|peer| proxy.send(id, &going, body, &peer, site.tls, persist));
    if sent {
        Answer::Proxied
    } else {
        error(502, site, head_only)
    }
}

/// `status` refused, with ferrgate's page: the request was not read as a
/// whole, so HTTP/1.1 ends the connection after it.
#[must_use]
pub fn refusal(status: u16, site: &Site<'_>, head_only: bool) -> Answer {
    match error(status, site, head_only) {
        Answer::Ready(mut ready) => {
            ready.refused = true;
            Answer::Ready(ready)
        }
        other => other,
    }
}

/// [`refusal`] of a request that never reaches [`begin`], which logs the
/// others. `reason` is a closed list's code, if the codec has one.
pub(crate) fn unread(
    status: u16,
    reason: Option<&str>,
    site: &Site<'_>,
    head_only: bool,
) -> Answer {
    let answer = refusal(status, site, head_only);
    if let (Some(log), Answer::Ready(ready)) = (site.log, &answer) {
        log.refused(site.peer.as_ref(), reason, status, sent(ready));
    }
    answer
}

/// The router for `head`, or the answer when there is none: 421 when the
/// Host is not the name the TLS handshake asked for, 404 when no router
/// matches, 308 to https on a redirecting listener. A site with no routers
/// sends every request to its files.
fn routed<'s>(head: &RequestHead, site: &Site<'s>) -> Result<(usize, Route<'s>), Answer> {
    let head_only = head.method == Method::Head;
    if let (Some(limiter), Some(peer)) = (site.limiter, &site.peer)
        && !limiter.allows(peer)
    {
        return Err(match error(429, site, head_only) {
            Answer::Ready(mut ready) => {
                let _ = ready.response.add("retry-after", b"1");
                Answer::Ready(ready)
            }
            other => other,
        });
    }
    let host = head.authority.host.as_str();
    if site.tls
        && let Some(sni) = site.sni
        && !sni.as_bytes().is_empty()
        && !sni.as_bytes().eq_ignore_ascii_case(host.as_bytes())
    {
        return Err(error(421, site, head_only));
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
        return Err(error(404, site, head_only));
    };
    // A certificate authority asks for its proof in clear (RFC 8555 §8.3), of
    // whoever renews the certificate.
    let proof = matches!(route.target, Target::Proxy(_))
        && segments.starts_with(&[".well-known".into(), "acme-challenge".into()]);
    if site.redirect && !site.tls && !proof {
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
        return Err(ready(redirect(308, &location, site)));
    }
    Ok((at, route))
}

/// The static target: the file `fg-files` answers.
fn files(
    head: &RequestHead,
    route: Route<'_>,
    site: &Site<'_>,
    at: usize,
    id: Option<StreamId>,
) -> Answer {
    let head_only = head.method == Method::Head;
    if !matches!(head.method, Method::Get | Method::Head) {
        return ready(method_not_allowed(site));
    }
    if !matches!(head.framing, Framing::None | Framing::Length(0)) {
        return refusal(413, site, head_only);
    }
    let Some(path) = head
        .path
        .as_ref()
        .and_then(|path| path.strip_prefix(route.strip))
    else {
        return error(404, site, head_only);
    };
    let fetch = Fetch {
        segments: path.segments(),
        directory: path.ends_with_slash(),
        hidden: site.hidden,
        if_none_match: head.field("if-none-match"),
        accepts: head
            .field("accept-encoding")
            .map(Accepts::read)
            .unwrap_or_default(),
    };
    let file = if let Some(id) = id {
        match site.files.start(id.to_wire(), &fetch) {
            ferrgate_files::FetchResult::Queued(ticket) => {
                return Answer::Fetching(FileRequest {
                    ticket,
                    route: at,
                    head_only,
                });
            }
            ferrgate_files::FetchResult::Immediate(file) => file,
        }
    } else {
        site.files.fetch(&fetch)
    };
    file_answer(file, site, head_only)
}

pub(crate) fn fetched(request: FileRequest, file: Fetched, site: &Site<'_>) -> Answer {
    let headers = site
        .routes
        .get(request.route)
        .map_or(&[][..], |route| route.headers);
    let answer = with_fields(file_answer(file, site, request.head_only), headers);
    if let (Some(log), Answer::Ready(ready)) = (site.log, &answer) {
        log.came(request.ticket, ready.response.status, sent(ready));
    }
    answer
}

fn file_answer(file: Fetched, site: &Site<'_>, head_only: bool) -> Answer {
    let answer = match file {
        Fetched::Found {
            content_type,
            etag,
            encoding,
            contents,
        } => ready(found(&content_type, &etag, encoding, contents, site)),
        Fetched::NotModified { etag } => ready(not_modified(&etag, site)),
        Fetched::NotFound => return error(404, site, head_only),
        Fetched::Unavailable => return error(503, site, head_only),
    };
    match answer {
        Answer::Ready(mut ready) => {
            ready.head_only = head_only;
            Answer::Ready(ready)
        }
        other => other,
    }
}

/// A head and body made, as a [`Ready`] that is not a refusal; or
/// [`Answer::Failed`].
fn ready(made: Result<(Response, Payload), Refusal>) -> Answer {
    match made {
        Ok((response, body)) => Answer::Ready(Ready {
            response,
            body,
            head_only: false,
            refused: false,
        }),
        Err(_) => Answer::Failed,
    }
}

/// A router's `headers` middleware fields, set on its answer. Names and
/// values were checked by `fgconf` (tokens, field bytes); one the response
/// refuses all the same is left out.
fn with_fields(
    answer: Answer,
    fields: &[(alloc::string::String, alloc::string::String)],
) -> Answer {
    match answer {
        Answer::Ready(mut ready) => {
            for (name, value) in fields {
                let _ = ready.response.add(name, value.as_bytes());
            }
            Answer::Ready(ready)
        }
        other => other,
    }
}

/// A file, 200.
fn found(
    content_type: &str,
    etag: &[u8; 34],
    encoding: Encoding,
    contents: Vec<u8>,
    site: &Site<'_>,
) -> Result<(Response, Payload), Refusal> {
    let mut response = Response::new(200);
    response.add("content-type", content_type.as_bytes())?;
    response.add("etag", etag)?;
    response.add("vary", b"accept-encoding")?;
    if let Some(name) = encoding.name() {
        response.add("content-encoding", name.as_bytes())?;
    }
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Static,
            html: content_type.starts_with("text/html"),
        },
    )?;
    Ok((response, Payload::Bytes(contents)))
}

/// 304, with the etag and no body.
fn not_modified(etag: &[u8; 34], site: &Site<'_>) -> Result<(Response, Payload), Refusal> {
    let mut response = Response::new(304);
    response.add("etag", etag)?;
    response.add("vary", b"accept-encoding")?;
    response.secure(
        &site.policy,
        Context {
            tls: site.tls,
            origin: Origin::Static,
            html: false,
        },
    )?;
    Ok((response, Payload::None))
}

/// 405, with `Allow`.
fn method_not_allowed(site: &Site<'_>) -> Result<(Response, Payload), Refusal> {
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
    Ok((response, Payload::Bytes(page)))
}

/// A redirect to `location`, with an empty body.
fn redirect(status: u16, location: &str, site: &Site<'_>) -> Result<(Response, Payload), Refusal> {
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
    Ok((response, Payload::Bytes(Vec::new())))
}

/// ferrgate's page for `status`, not a refusal.
fn error(status: u16, site: &Site<'_>, head_only: bool) -> Answer {
    match response::error_value(status, site.tls, &site.policy) {
        Ok((response, page)) => Answer::Ready(Ready {
            response,
            body: Payload::Bytes(page),
            head_only,
            refused: false,
        }),
        Err(_) => Answer::Failed,
    }
}
