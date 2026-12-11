//! One request's way through the upstream and back to the client: the
//! response re-written for the client, the per-phase timeouts
//! (`docs/PROTOCOLS.md` §7), and the errors (`docs/ROUTING.md` §5.6).
//!
//! The client's response is ferrgate's: its status line, `Date` and framing
//! are written by `ferrgate-http1`'s response writer, its fields the
//! upstream's end-to-end ones without `Server` and `X-Powered-By`, the
//! secure headers added where the upstream set none. The body goes on with
//! `Content-Length` when the upstream gave one, else chunked (to an HTTP/1.0
//! client, to the close).
//!
//! Before the client has a head: a refused response is 502, a timeout 504,
//! each ferrgate's own page. After it, the client's connection is closed:
//! a response cannot be taken back.

use alloc::vec::Vec;

use ferrgate_http1::HttpDate;
use ferrgate_http1::response::{self, Body, Context, Origin, Persist, Policy, Response};

use crate::response::{BodyFraming, Event, ResponseParser, UpstreamHead, UpstreamRefusal};

/// The timeouts of `docs/PROTOCOLS.md` §7 an exchange keeps, in ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Upstream connect: 5 s from the attempt.
    pub connect: u64,
    /// Upstream first byte: 30 s from the request's end.
    pub first_byte: u64,
    /// Upstream idle while streaming: 60 s from the last byte.
    pub idle: u64,
}

impl Timeouts {
    /// The defaults.
    pub const DEFAULT: Timeouts = Timeouts {
        connect: 5_000,
        first_byte: 30_000,
        idle: 60_000,
    };
}

/// Which wait an exchange is in, for its deadline and the metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    /// For the upstream connection.
    Connect,
    /// For the request to be written (no deadline of the proxy's own: the
    /// client's body timeouts are fg-http's).
    Request,
    /// For the response's first byte.
    FirstByte,
    /// For the next byte of the response.
    Idle,
    /// Nothing: the exchange is over.
    Over,
}

/// The client's side of the exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientSide {
    /// Whether the client's connection is TLS.
    pub tls: bool,
    /// Whether the client spoke HTTP/1.0.
    pub http10: bool,
    /// Whether the client's request was `HEAD`.
    pub head_request: bool,
    /// What the client's connection does after this response, as fg-http
    /// decided from the request.
    pub persist: Persist,
    /// The secure headers' policy.
    pub policy: Policy,
}

/// What an exchange's step came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Going on.
    Continue,
    /// The response is complete. `reusable` for the upstream connection;
    /// `close_client` when the client's connection closes after it.
    Done {
        /// Whether the upstream connection goes back to the pool.
        reusable: bool,
        /// Whether the client's connection closes after the bytes written.
        close_client: bool,
    },
    /// The exchange failed: the upstream connection is closed. When the
    /// client had a head already, its connection is closed too
    /// (`close_client`); else an error page was written.
    Failed {
        /// The status written (502 or 504), or 0 when none could be.
        status: u16,
        /// Whether the client's connection closes now.
        close_client: bool,
        /// Why, for the log.
        why: Why,
    },
}

/// Why an exchange failed, for the log's reason code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The upstream's response was refused.
    Refused(UpstreamRefusal),
    /// A timeout, in this wait.
    Timeout(Wait),
    /// The upstream connection could not be made.
    Connect,
}

/// How the body goes to the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientBody {
    /// As it comes: a `Content-Length` was written, or no body.
    Plain,
    /// Chunked by ferrgate.
    Chunked,
    /// To the close (an HTTP/1.0 client).
    Close,
}

/// One proxied request's response side.
#[derive(Debug, Clone)]
pub struct Exchange {
    parser: ResponseParser,
    client: ClientSide,
    timeouts: Timeouts,
    wait: Wait,
    deadline: u64,
    body: Option<ClientBody>,
}

impl Exchange {
    /// An exchange waiting for its upstream connection since `now_ms`.
    #[must_use]
    pub fn new(
        client: ClientSide,
        limits: ferrgate_http1::Limits,
        timeouts: Timeouts,
        now_ms: u64,
    ) -> Exchange {
        Exchange {
            parser: ResponseParser::new(client.head_request, limits),
            client,
            timeouts,
            wait: Wait::Connect,
            deadline: now_ms.saturating_add(timeouts.connect),
            body: None,
        }
    }

    /// The wait it is in.
    #[must_use]
    pub const fn wait(&self) -> Wait {
        self.wait
    }

    /// When its wait times out, in ms; `None` when it has no deadline.
    #[must_use]
    pub const fn deadline(&self) -> Option<u64> {
        match self.wait {
            Wait::Request | Wait::Over => None,
            _ => Some(self.deadline),
        }
    }

    /// The upstream connection is open (or an idle one was taken).
    pub fn connected(&mut self) {
        if self.wait == Wait::Connect {
            self.wait = Wait::Request;
        }
    }

    /// The request, body and all, has been written to the upstream at
    /// `now_ms`: the first-byte wait starts.
    pub fn request_sent(&mut self, now_ms: u64) {
        if matches!(self.wait, Wait::Connect | Wait::Request) {
            self.wait = Wait::FirstByte;
            self.deadline = now_ms.saturating_add(self.timeouts.first_byte);
        }
    }

    /// The upstream connection could not be made: 502.
    pub fn connect_failed(&mut self, date: &HttpDate, out: &mut Vec<u8>) -> Outcome {
        self.fail(Why::Connect, date, out)
    }

    /// Bytes from the upstream at `now_ms`: the client's bytes appended to
    /// `out`.
    pub fn upstream(
        &mut self,
        input: &[u8],
        now_ms: u64,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Outcome {
        if self.wait == Wait::Over {
            return Outcome::Continue;
        }
        if !input.is_empty() {
            self.wait = Wait::Idle;
            self.deadline = now_ms.saturating_add(self.timeouts.idle);
        }
        let mut rest = input;
        loop {
            let (taken, event) = self.parser.advance(rest);
            match event {
                Event::NeedMore => return Outcome::Continue,
                Event::Interim(_) => {}
                Event::Head(head) => {
                    if let Err(why) = self.client_head(&head, date, out) {
                        return self.fail(why, date, out);
                    }
                }
                Event::Data { start, length } => {
                    let data = rest
                        .get(start..start.saturating_add(length))
                        .unwrap_or_default();
                    self.client_data(data, out);
                }
                Event::End { reusable } => return self.finish(reusable, out),
                Event::Refused(refusal) => return self.fail(Why::Refused(refusal), date, out),
            }
            rest = rest.get(taken..).unwrap_or_default();
        }
    }

    /// The upstream closed its side.
    pub fn upstream_closed(&mut self, date: &HttpDate, out: &mut Vec<u8>) -> Outcome {
        if self.wait == Wait::Over {
            return Outcome::Continue;
        }
        match self.parser.closed() {
            Event::End { reusable } => self.finish(reusable, out),
            Event::Refused(refusal) => self.fail(Why::Refused(refusal), date, out),
            _ => Outcome::Continue,
        }
    }

    /// The time is `now_ms`: a timeout if the wait's deadline has passed.
    pub fn tick(&mut self, now_ms: u64, date: &HttpDate, out: &mut Vec<u8>) -> Outcome {
        match self.deadline() {
            Some(deadline) if now_ms >= deadline => self.fail(Why::Timeout(self.wait), date, out),
            _ => Outcome::Continue,
        }
    }

    /// The client's head for the upstream's.
    fn client_head(
        &mut self,
        head: &UpstreamHead,
        date: &HttpDate,
        out: &mut Vec<u8>,
    ) -> Result<(), Why> {
        let mut response = Response::new(head.status);
        response.fields.clone_from(&head.fields);
        let html = head
            .fields
            .iter()
            .any(|field| field.name == "content-type" && field.value.starts_with(b"text/html"));
        response
            .secure(
                &self.client.policy,
                Context {
                    tls: self.client.tls,
                    origin: Origin::Proxied,
                    html,
                },
            )
            .map_err(|_| Why::Refused(UpstreamRefusal::Exhausted))?;
        let mut persist = self.client.persist;
        let (body, client_body) = match head.framing {
            BodyFraming::None => (
                match (self.client.head_request, head.length) {
                    (true, Some(length)) => Body::Length(length),
                    _ => Body::None,
                },
                ClientBody::Plain,
            ),
            BodyFraming::Length(length) => (Body::Length(length), ClientBody::Plain),
            BodyFraming::Chunked | BodyFraming::Close if !self.client.http10 => {
                (Body::Chunked, ClientBody::Chunked)
            }
            BodyFraming::Chunked | BodyFraming::Close => {
                persist = Persist::Close;
                (Body::None, ClientBody::Close)
            }
        };
        self.client.persist = persist;
        response
            .write(date, body, persist, out)
            .map_err(|_| Why::Refused(UpstreamRefusal::Exhausted))?;
        self.body = Some(client_body);
        Ok(())
    }

    /// Body bytes for the client.
    fn client_data(&mut self, data: &[u8], out: &mut Vec<u8>) {
        if data.is_empty() {
            return;
        }
        match self.body {
            Some(ClientBody::Chunked) => {
                use core::fmt::Write as _;
                let mut size = alloc::string::String::new();
                let _ = write!(size, "{:x}\r\n", data.len());
                out.extend_from_slice(size.as_bytes());
                out.extend_from_slice(data);
                out.extend_from_slice(b"\r\n");
            }
            Some(_) => out.extend_from_slice(data),
            None => {}
        }
    }

    /// The response ended.
    fn finish(&mut self, reusable: bool, out: &mut Vec<u8>) -> Outcome {
        self.wait = Wait::Over;
        if self.body == Some(ClientBody::Chunked) {
            out.extend_from_slice(b"0\r\n\r\n");
        }
        Outcome::Done {
            reusable,
            close_client: self.client.persist == Persist::Close,
        }
    }

    /// The exchange failed: an error page if the client has no head yet.
    fn fail(&mut self, why: Why, date: &HttpDate, out: &mut Vec<u8>) -> Outcome {
        self.wait = Wait::Over;
        if self.body.is_some() {
            return Outcome::Failed {
                status: 0,
                close_client: true,
                why,
            };
        }
        let status = match why {
            Why::Timeout(_) => 504,
            Why::Refused(_) | Why::Connect => 502,
        };
        let written = response::error_response(
            status,
            self.client.tls,
            &self.client.policy,
            date,
            self.client.persist,
            self.client.head_request,
            out,
        );
        Outcome::Failed {
            status: if written.is_ok() { status } else { 0 },
            close_client: written.is_err() || self.client.persist == Persist::Close,
            why,
        }
    }
}
