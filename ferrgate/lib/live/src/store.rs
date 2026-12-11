//! What a box keeps against rollback (12100 A4 as amended, ledger 12145
//! M1-M3).
//!
//! [`StateStore`] is the one interface between the verifier and whatever
//! keeps the highest accepted values. Until NS-7 (unit-writable storage)
//! there is no store a native unit can write, so the only implementation is
//! [`MemoryStore`]: it lives as long as fg-files does. A restart forgets it,
//! and the floor falls back to the image's [`Baked`] minimums, which are
//! measured (they sit in the plan, so in PCR 9).
//!
//! **Owed (M3):** a persistent `StateStore` over NS-7 unit storage, which
//! also keeps the newest accepted upload so a restart re-verifies and serves
//! it ([`StateStore::kept`]). Owner: ferrgate (d11f), once NS-7 lands. It
//! replaces [`MemoryStore`] and nothing else.
//!
//! **Until then (M1):** revoking a content key means a measured update that
//! raises [`Baked::serial`]: a raised serial held only in memory is lost at
//! the next restart.

use crate::Highest;

/// The image's minimums: the baked-in bundle's version and the lowest
/// delegation serial the image accepts. Both are plan data, so measured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Baked {
    /// The baked-in bundle's version: an upload must be above it.
    pub version: u64,
    /// The lowest delegation serial accepted.
    pub serial: u64,
}

/// What keeps the highest accepted version and delegation serial.
pub trait StateStore {
    /// The highest values accepted so far, or zeros for none.
    fn highest(&self) -> Highest;
    /// Record an accepted upload's values. Called only after the bundle is
    /// staged whole and verified.
    fn record(&mut self, accepted: Highest);
    /// The newest accepted upload kept across a restart, to verify again
    /// before it serves. [`MemoryStore`] keeps none.
    fn kept(&self) -> Option<&[u8]>;
}

/// The store until NS-7: memory only, gone at a restart.
#[derive(Debug, Clone, Copy, Default)]
pub struct MemoryStore {
    highest: Highest,
}

impl StateStore for MemoryStore {
    fn highest(&self) -> Highest {
        self.highest
    }

    fn record(&mut self, accepted: Highest) {
        self.highest = Highest {
            version: self.highest.version.max(accepted.version),
            serial: self.highest.serial.max(accepted.serial),
        };
    }

    fn kept(&self) -> Option<&[u8]> {
        None
    }
}

/// The floor an upload is judged against: the store's values or the
/// image's, whichever is higher.
#[must_use]
pub fn floor(store: &dyn StateStore, baked: Baked) -> Highest {
    let highest = store.highest();
    Highest {
        version: highest.version.max(baked.version),
        serial: highest.serial.max(baked.serial),
    }
}
