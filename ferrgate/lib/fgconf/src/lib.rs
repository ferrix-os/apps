//! `fgconf` (`docs/CONFIG.md`): ferrgate's configuration, read by `fg-config`
//! alone and by the host's `ferrgate-check` with the same code.
//!
//! * [`toml`]: a TOML v1.0 reader of ferrgate's own, bounded before it
//!   allocates: a file of at most 1 MiB, nesting at most 8, a key at most 128
//!   bytes, a string at most 64 KiB, an array at most 4,096 items; duplicate
//!   keys and tables refused as TOML requires.
//! * [`plan`]: the MVP's schema (`docs/PHASES.md` §2.1) read strictly from a
//!   document (every key known, every type right, every value in range) and
//!   validated whole: references, names, ports in the steered set, routing
//!   ambiguity, secrets refused inline, budgets. Every error is reported,
//!   each with its line and a sentence, and none repeats a secret's value.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

pub mod plan;
pub mod toml;

#[cfg(test)]
mod tests;
