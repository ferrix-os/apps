//! How many requests one client may send (`docs/CONFIG.md` §4,
//! `limits.requests`), over all its connections to this process.

use core::cell::RefCell;

use ferrgate_pace::{Pace, Rate};
use ferrgate_proto::Endpoint;

/// The most clients told apart at once.
const ROOM: usize = 4_096;

/// The limit, and what each client has left of it.
pub struct Limiter {
    pace: RefCell<Pace>,
    /// The time, in milliseconds.
    clock: fn() -> u64,
}

impl core::fmt::Debug for Limiter {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Limiter").finish_non_exhaustive()
    }
}

impl Limiter {
    /// `rate` for every client, by `clock`, in milliseconds.
    #[must_use]
    pub const fn new(rate: Rate, clock: fn() -> u64) -> Limiter {
        Limiter {
            pace: RefCell::new(Pace::new(rate, ROOM)),
            clock,
        }
    }

    /// Whether `peer` may send this request.
    pub(crate) fn allows(&self, peer: &Endpoint) -> bool {
        self.pace
            .try_borrow_mut()
            .is_ok_and(|mut pace| pace.allows(peer.address, peer.v6, (self.clock)()))
    }

    /// How many requests it refused.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.pace.try_borrow().map_or(0, |pace| pace.refused())
    }
}
