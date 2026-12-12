//! HTTP/3 stream framing and field validation for ferrgate (RFC 9114).
//!
//! Use one [`Reader`] per request direction and one [`UniStream`] for each
//! incoming client unidirectional stream, with shared [`CriticalStreams`].
//! Fragments are consumed exactly once, including non-minimal QUIC integers.
//! DATA events borrow the caller's bytes and may be split anywhere. HEADERS
//! are released after a complete static QPACK decode and semantic validation.
//! Check [`Reader::finish`] on FIN before treating a message as complete.
//!
//! The transport is responsible for QUIC stream IDs, flow control, timeouts,
//! per-connection flood budgets and mapping errors to connection or stream
//! shutdown. This module has no socket or clock and never enables a listener.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used))]

extern crate alloc;

mod error;
mod fields;
mod reader;
mod settings;
mod streams;
mod varint;
pub mod writer;

pub use error::Error;
pub use ferrgate_qpack::Field;
pub use fields::{Metadata, Section, validate};
pub use reader::{Event, Reader};
pub use settings::Settings;
pub use streams::{CriticalStreams, UniStream};

/// A stream may discard at most 64 KiB of extension frame payloads.
pub const MAX_SKIPPED: u64 = 65_536;

#[cfg(test)]
mod tests;
