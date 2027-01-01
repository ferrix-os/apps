//! A ferrgate process as a unit of a native service (Ferrix's
//! `docs/microkernel/NATIVE-SERVICES.md` §2, NS-4a): each of `fg-net`,
//! `fg-http`, `fg-files` is a unit row of one service, started by the
//! partition manager from a measured image, and restarted with the whole
//! service when any of them ends, which is the supervision (`docs/PROCESSES.md`
//! §5.2, in its MVP form).
//!
//! A unit's start, as the partition manager writes it on the bootstrap
//! channel: `FXUNIT01`, the start's number (`u32`), the counts of handed
//! files (`u8`) and of channel ends (`u8`), two zero bytes, then for each end
//! its link's name (32 bytes, NUL-padded) and a byte, 0 for the link's
//! `from` end and 1 for its `to`. Its handles, in order: its job, the debug
//! log, the handed files, the ends. [`parse`] reads the bytes, host-tested;
//! [`Unit`] takes the handles, on the kernel's targets.
//!
//! Two units joined by a `channel` link make their fgrings over it
//! ([`join`]): each makes the ring it reads, a VMO of its own, and sends it
//! as a `ferrgate-proto` `Ring` message with the VMO as its one handle; each
//! maps the other's and writes into it (`docs/PROCESSES.md` §4.3: a ring is
//! made and charged by its reader).

#![cfg_attr(not(test), no_std)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

mod bell;
pub mod config;
mod facts;
mod log_ring;
pub use bell::{link_key, link_of};
pub use facts::{
    COMMON, FACTS_BYTES, FACTS_LINK, LOG, MOST_FACTS, decode_facts, decode_for, encode_facts,
    encode_for, encode_log,
};
pub use log_ring::{LOG_LIFETIME, LogRing};
#[cfg(target_os = "none")]
mod native;
#[cfg(target_os = "none")]
pub use native::{
    ASK_EVERY, ASK_MUTE, Bell, Facts, Joined, Unit, asleep, handed_bundle, join, newer, now, plan,
    quic_test_plan, read, ring, sleep, wall_seconds,
};

/// A start's first bytes.
pub const START: [u8; 8] = *b"FXUNIT01";
/// Bytes of a start's head.
pub const HEAD: usize = 16;
/// Bytes one end takes.
pub const END: usize = 33;
/// The most ends a unit is given.
pub const MOST_ENDS: usize = 8;

/// What a start says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The service's start number, from 0.
    pub generation: u32,
    /// How many handed files follow the log.
    pub handed: usize,
    /// Each end's link name and whether it is the link's `to` end.
    pub ends: Vec<(String, u8)>,
}

/// Read a start's bytes, given how many handles came with them: `None`
/// for anything that is not a unit's start, or whose handles are not its
/// job, the log, its handed files and its ends.
#[must_use]
pub fn parse(bytes: &[u8], handles: usize) -> Option<Layout> {
    if bytes.get(..8)? != START {
        return None;
    }
    let generation = u32::from_le_bytes(bytes.get(8..12)?.try_into().ok()?);
    let handed = usize::from(*bytes.get(12)?);
    let count = usize::from(*bytes.get(13)?);
    if count > MOST_ENDS || handles != handed.checked_add(count)?.checked_add(2)? {
        return None;
    }
    let mut ends = Vec::new();
    for at in 0..count {
        let start = HEAD.checked_add(at.checked_mul(END)?)?;
        let entry = bytes.get(start..start.checked_add(END)?)?;
        let (name, side) = entry.split_at(32);
        let name = name.split(|&byte| byte == 0).next()?;
        let name = core::str::from_utf8(name).ok()?;
        // 0 a link's `from` end, 1 its `to` end, 2 the unit's network end
        // (NS-6a: the kernel's pair with netd, kept by the manager).
        let side = *side.first()?;
        if side > 2 {
            return None;
        }
        ends.push((String::from(name), side));
    }
    Some(Layout {
        generation,
        handed,
        ends,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::arithmetic_side_effects, reason = "test fixtures")]

    use super::*;

    fn start(generation: u32, handed: u8, ends: &[(&str, u8)]) -> Vec<u8> {
        let mut bytes = START.to_vec();
        bytes.extend_from_slice(&generation.to_le_bytes());
        bytes.push(handed);
        bytes.push(u8::try_from(ends.len()).unwrap());
        bytes.extend_from_slice(&[0, 0]);
        for (name, side) in ends {
            let mut field = [0_u8; 32];
            field[..name.len()].copy_from_slice(name.as_bytes());
            bytes.extend_from_slice(&field);
            bytes.push(*side);
        }
        bytes
    }

    #[test]
    fn a_units_start_reads() {
        let bytes = start(3, 1, &[("wire", 1), ("plain", 0)]);
        let layout = parse(&bytes, 5).unwrap();
        assert_eq!(layout.generation, 3);
        assert_eq!(layout.handed, 1);
        assert_eq!(
            layout.ends,
            [("wire".to_owned(), 1), ("plain".to_owned(), 0)]
        );
    }

    #[test]
    fn what_is_not_a_start_is_refused() {
        let bytes = start(0, 0, &[("wire", 1)]);
        assert!(parse(&bytes, 2).is_none(), "a handle short");
        assert!(parse(&bytes, 4).is_none(), "a handle over");
        assert!(parse(&bytes[..20], 3).is_none(), "cut short");
        let mut magic = bytes.clone();
        magic[0] = b'X';
        assert!(parse(&magic, 3).is_none());
        let mut side = bytes.clone();
        side[HEAD + 32] = 3;
        assert!(parse(&side, 3).is_none());
        let many: Vec<(&str, u8)> = (0..9).map(|_| ("x", 0)).collect();
        assert!(parse(&start(0, 0, &many), 11).is_none());
    }
}
