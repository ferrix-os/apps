//! A ring's shared memory between two of ferrgate's processes
//! (`docs/PROCESSES.md` §4.3): a VMO the reader makes and maps, whose handle
//! goes to the writer over their channel, which maps it too and holds it
//! with `VMO_HOLD` so the reader cannot decommit it under it (BTRFSD BD.2).
//! Both see it as atomic words ([`ferrgate_ring::Shared`]): a peer writing
//! while we read is a value read, never undefined behaviour.
//!
//! On the host, [`size_for`] is what is tested; the mapping is the kernel's
//! targets' only.

#![cfg_attr(not(test), no_std)]
#![deny(clippy::arithmetic_side_effects)]

#[cfg(target_os = "none")]
mod mapped;
#[cfg(target_os = "none")]
pub use mapped::{Error, Region};

/// A page.
pub const PAGE: usize = 4096;

/// The bytes a ring of `capacity` needs, whole pages: its header and data.
#[must_use]
pub fn size_for(capacity: usize) -> Option<usize> {
    ferrgate_ring::HEADER
        .checked_add(capacity)?
        .checked_next_multiple_of(PAGE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_takes_whole_pages() {
        assert_eq!(size_for(4096), Some(8192));
        assert_eq!(size_for(65536), Some(69632));
        assert_eq!(size_for(usize::MAX), None);
    }
}
