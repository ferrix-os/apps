//! ferrgate's HTTP/1.1 (RFC 9110, RFC 9112; `docs/PROTOCOLS.md` §1, §2, §7).
//!
//! A sans-IO request parser: a [`RequestParser`] is a value fed bytes and
//! asked for [`Event`]s. It holds no handle and calls no kernel, so the host's
//! tests, Miri and the fuzzers drive every state of it. Its rules
//! (`docs/PROTOCOLS.md` §1):
//!
//! * **Byte-at-a-time correct.** Any split of the input into chunks gives the
//!   same requests, bodies and verdict ([`check`] holds it to that).
//! * **Bounded before allocated.** Every count and length has a limit
//!   ([`Limits`]), checked as the bytes arrive, before they are kept.
//! * **Reject, never repair.** Anything two readers could read differently is
//!   a [`Refusal`]: bare LF or CR, obsolete folding, a space before a colon,
//!   CR, LF or NUL in a value, `Host` missing or twice, `Content-Length`
//!   twice, as a list or with `Transfer-Encoding`, any transfer coding but
//!   `chunked`, `Transfer-Encoding` on HTTP/1.0, a bad chunk, a rootless or
//!   authority-form target, `TRACE`, `CONNECT`, and every path rule of
//!   `ferrgate-pathrules`. The connection closes after a refusal.
//! * **One canonical form inside.** A request head is a [`RequestHead`]: its
//!   path decoded and checked, its header names lower case, the hop-by-hop
//!   fields and those `Connection` lists removed, its framing decided. What
//!   goes upstream is ferrgate's own serialisation of it ([`upstream`]),
//!   never the client's bytes.
//!
//! [`response`] writes responses: the status line, `Date`, the framing, and
//! the secure headers of `docs/SECURITY.md` §2 by default, with ferrgate's
//! own minimal error pages.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

pub mod chunked;
pub mod date;
pub mod head;
pub mod host;
pub mod limits;
pub mod parser;
pub mod refusal;
pub mod response;
pub mod scan;
pub mod syntax;
pub mod upstream;

pub mod check;

pub use date::HttpDate;
pub use head::{Field, Form, Framing, Method, RequestHead, Version};
pub use host::Authority;
pub use limits::{AliasNames, Limits, Options, Scheme};
pub use parser::{Event, RequestParser};
pub use refusal::Refusal;

#[cfg(test)]
mod tests;
