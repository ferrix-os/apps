//! The allocator of ferrgate's native processes (`docs/PROCESSES.md` §6.1),
//! the shape of `btrfsd`'s (Ferrix's BTRFSD §4): a request is rounded up to
//! a power-of-two class, a freed object goes on its class's list and is used
//! again, and the whole is bounded, so an allocation past the bound fails
//! (a refusal on the paths that ask fallibly, `try_reserve`) instead of
//! growing. Memory comes first from a static arena in the program's own
//! image, which needs no call and so serves a process however it was
//! started, then from VMOs mapped a chunk at a time.
//!
//! Linking this crate on a kernel's target installs it as the global
//! allocator. One thread only: a process with two needs another.

#![cfg_attr(not(test), no_std)]
#![deny(clippy::arithmetic_side_effects)]

#[cfg(target_os = "none")]
mod global;

#[cfg(target_os = "none")]
pub use global::{Usage, usage};

/// The smallest class, in bytes: room for the free list's link.
pub const SMALLEST: usize = 16;
/// The largest class, in bytes.
pub const LARGEST: usize = 1_048_576;
/// The classes: 16, 32, ... [`LARGEST`].
pub const CLASSES: usize = 17;
/// The static arena, in bytes.
pub const ARENA: usize = 4_194_304;
/// Bytes mapped at a time once the arena is used.
pub const CHUNK: usize = 1_048_576;
/// The most bytes mapped beyond the arena.
pub const MOST_MAPPED: usize = 268_435_456;
/// The largest alignment served: a page.
pub const PAGE: usize = 4096;

/// The class of a request of `size` bytes aligned to `align`: its index and
/// its size. `None` past [`LARGEST`] or [`PAGE`]'s alignment.
#[must_use]
pub fn class_of(size: usize, align: usize) -> Option<(usize, usize)> {
    if align > PAGE {
        return None;
    }
    let rounded = size.max(align).max(SMALLEST).checked_next_power_of_two()?;
    if rounded > LARGEST {
        return None;
    }
    let index = usize::try_from(rounded.trailing_zeros())
        .ok()?
        .checked_sub(4)?;
    Some((index, rounded))
}

/// Where in a chunk an object of `class_size` bytes goes: aligned to its
/// size up to a page, since a chunk is page-aligned.
#[must_use]
pub fn place(next: usize, class_size: usize) -> Option<usize> {
    next.checked_next_multiple_of(class_size.min(PAGE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_up_to_their_class() {
        assert_eq!(class_of(0, 1), Some((0, 16)));
        assert_eq!(class_of(1, 1), Some((0, 16)));
        assert_eq!(class_of(16, 8), Some((0, 16)));
        assert_eq!(class_of(17, 8), Some((1, 32)));
        assert_eq!(class_of(1, 64), Some((2, 64)));
        assert_eq!(class_of(4096, 4096), Some((8, 4096)));
        assert_eq!(class_of(LARGEST, 8), Some((CLASSES - 1, LARGEST)));
        assert_eq!(class_of(LARGEST + 1, 8), None);
        assert_eq!(class_of(8, 8192), None);
        assert_eq!(class_of(usize::MAX, 8), None);
    }

    #[test]
    fn objects_are_placed_aligned() {
        assert_eq!(place(0x1000, 16), Some(0x1000));
        assert_eq!(place(0x1001, 16), Some(0x1010));
        assert_eq!(place(0x1001, LARGEST), Some(0x2000));
        assert_eq!(place(usize::MAX, 16), None);
    }
}
