//! `fg-proxy`'s logic (`docs/ROUTING.md` §5, `docs/PROTOCOLS.md` §2.5,
//! §2.6, §7; PHASES.md §2.1, MVP.7): a reverse proxy to **one** cleartext
//! HTTP/1.1 upstream on a trusted internal network.
//!
//! Sans-IO, like `ferrgate-http1` beneath it: values fed bytes and times,
//! asked for bytes and decisions, so the host's tests and the fuzzers reach
//! every state.
//!
//! * [`forward`]: who the client is. Every incoming `Forwarded`,
//!   `X-Forwarded-*`, `X-Real-IP` and client-certificate header is removed
//!   unless the peer is a trusted proxy; ferrgate sets its own.
//! * [`request`]: the upstream request, written by ferrgate from the
//!   canonical request head (`ferrgate-http1`'s `upstream` form), never the
//!   client's bytes; its body re-framed by ferrgate.
//! * [`response`]: the upstream's response read strictly, with its own
//!   limits: a status line of `HTTP/1.1`, no `1xx` but `100` and `103`, the
//!   framing of RFC 9112 §6.3 with the request side's refusals, no body for
//!   `HEAD`, `204` and `304`; hop-by-hop fields and those `Connection` names
//!   removed. A malformed response is a 502, and its connection is never
//!   reused.
//! * [`exchange`]: one request's way through the upstream and back, with the
//!   per-phase timeouts (connect 5 s, first byte 30 s, idle 60 s by default)
//!   and the client-facing response: ferrgate's head with the upstream's
//!   end-to-end fields, `Server` and `X-Powered-By` gone, the secure headers
//!   added where missing; 502 for a bad answer, 504 for a timeout, ferrgate's
//!   own pages.
//! * [`pool`]: the upstream connections, a keep-alive pool with a cap,
//!   never shared between requests in flight.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

pub mod check;
pub mod exchange;
pub mod forward;
pub mod pool;
pub mod request;
pub mod response;

#[cfg(test)]
mod tests;
