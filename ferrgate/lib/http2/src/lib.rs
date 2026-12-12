//! ferrgate's HTTP/2 frame layer (RFC 9113; `docs/PROTOCOLS.md` §1, §3).
//!
//! Written from RFC 9113's text alone. This crate is the layer under the
//! streams: it turns a client's bytes into frames and a server's frames into
//! bytes, and holds the rules that need no stream state.
//!
//! * [`FrameReader`] is a sans-IO decoder: a value fed bytes and asked for
//!   [`Event`]s, as `ferrgate-http1`'s parser is. It recognises the client's
//!   connection preface (RFC 9113 §3.4), then reads frames (§4.1), checking
//!   each frame's length against our `SETTINGS_MAX_FRAME_SIZE` from its
//!   9-byte header, **before** any of its payload is taken (§4.2). Every
//!   frame type of §6 is validated: its stream id, its length, its padding
//!   and its values. Payloads are never buffered: DATA and field block
//!   fragments are handed out as slices of the input as they arrive, and the
//!   fixed control payloads go through a few bytes of scratch.
//! * **The header-block guard.** HEADERS and its CONTINUATIONs are one unit
//!   (§4.3, §6.10): no other frame between them, CONTINUATION on the same
//!   stream, at most [`Limits::continuation_frames`] of them, and the block's
//!   bytes counted against [`Limits::max_header_block`] at each frame's
//!   header, before its bytes are taken. Nothing waits for `END_HEADERS`:
//!   that is the CONTINUATION flood's defence (`docs/PROTOCOLS.md` §3.3).
//! * [`budget`] holds the flood budgets of `docs/PROTOCOLS.md` §3.4: fixed
//!   memory sliding-window counters, the clock passed in.
//! * [`FrameWriter`] serialises what a server sends, into the caller's
//!   `Vec<u8>`.
//!
//! An error is an [`H2Error`]: the RFC 9113 §7 [`ErrorCode`], its [`Scope`]
//! (the connection, or one stream) and a [`Reason`] whose code the access log
//! records (`h2.frame_too_large`, `h2.rapid_reset`, ...). A connection error
//! ends the reader; a stream error is reported and reading goes on.
//!
//! [`streams`] tracks stream state and flow control above the reader. HPACK
//! field block fragments are opaque bytes here.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used))]

extern crate alloc;

pub mod budget;
pub mod error;
pub mod frame;
pub mod limits;
pub mod reader;
pub mod streams;
pub mod writer;

pub mod check;

pub use budget::{Budget, Budgets, Exceeded, Kind, Meter};
pub use error::{H2Error, Reason, Scope};
pub use frame::{ErrorCode, FrameType, GoAwayDebug, Priority, Settings, StreamId};
pub use limits::Limits;
pub use reader::{Event, FrameReader, PREFACE};
pub use writer::{FrameWriter, WriteError};

#[cfg(test)]
mod tests;
