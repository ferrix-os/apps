//! A mapped VMO, on a kernel's target.

use core::sync::atomic::AtomicU64;

use ferrix_rt::Kernel;
use ferrix_rt::native::pending::Protection;
use ferrix_rt::native::vmo::{self, Vmo};

use crate::{PAGE, size_for};

/// Why a region could not be had.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The size is not one a ring has.
    Size,
    /// The kernel refused the VMO or its mapping.
    Kernel,
}

/// A VMO mapped into this process, for the process's life: its words.
pub struct Region {
    vmo: Vmo<Kernel>,
    words: &'static [AtomicU64],
}

impl Region {
    /// A new VMO for a ring of `capacity`, mapped.
    ///
    /// # Errors
    ///
    /// [`Error::Size`] or [`Error::Kernel`].
    pub fn create(capacity: usize) -> Result<Region, Error> {
        let bytes = size_for(capacity).ok_or(Error::Size)?;
        let made = vmo::create(Kernel, bytes).map_err(|_| Error::Kernel)?;
        Region::map(made, bytes)
    }

    /// Map `vmo`, of `bytes` (whole pages), as a peer's ring.
    ///
    /// # Errors
    ///
    /// [`Error::Size`] or [`Error::Kernel`].
    pub fn map(vmo: Vmo<Kernel>, bytes: usize) -> Result<Region, Error> {
        if bytes == 0 || bytes.checked_rem(PAGE) != Some(0) {
            return Err(Error::Size);
        }
        let at = vmo
            .map(None, bytes, Protection::ReadWrite, 0)
            .map_err(|_| Error::Kernel)?;
        let count = bytes.checked_div(8).ok_or(Error::Size)?;
        // SAFETY: the kernel mapped `bytes` bytes at `at`, page-aligned, read
        // and write, for this process's life (a mapping outlives its handle,
        // and this one is never unmapped); `AtomicU64` has `u64`'s size and
        // alignment and every bit pattern is one; this process reaches the
        // memory only through these atomics, and the peer's writes to it are
        // atomic too or are values read, never references.
        let words = unsafe { core::slice::from_raw_parts(at as *const AtomicU64, count) };
        Ok(Region { vmo, words })
    }

    /// Map `vmo`'s first `bytes` (whole pages) read-only: a sealed data
    /// file, whose rights allow no writing.
    ///
    /// # Errors
    ///
    /// [`Error::Size`] or [`Error::Kernel`].
    pub fn map_read(vmo: &Vmo<Kernel>, bytes: usize) -> Result<&'static [u8], Error> {
        if bytes == 0 || bytes.checked_rem(PAGE) != Some(0) {
            return Err(Error::Size);
        }
        let at = vmo
            .map(None, bytes, Protection::Read, 0)
            .map_err(|_| Error::Kernel)?;
        // SAFETY: the kernel mapped `bytes` bytes at `at` read-only for this
        // process's life (never unmapped); the VMO is sealed, so nothing
        // writes them while this slice lives.
        Ok(unsafe { core::slice::from_raw_parts(at as *const u8, bytes) })
    }

    /// Its words, for [`ferrgate_ring::Shared`].
    #[must_use]
    pub const fn words(&self) -> &'static [AtomicU64] {
        self.words
    }

    /// The VMO, to hand a duplicate to the peer.
    #[must_use]
    pub const fn vmo(&self) -> &Vmo<Kernel> {
        &self.vmo
    }
}
