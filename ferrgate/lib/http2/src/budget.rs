//! The flood budgets of `docs/PROTOCOLS.md` §3.4: per connection, a counter
//! over a sliding window for each kind of frame an attacker can send cheaply
//! and make ferrgate work for. Past a budget the connection is sent
//! `GOAWAY(ENHANCE_YOUR_CALM)`.
//!
//! Pure logic: the clock is passed in, a monotonic count of milliseconds,
//! and nothing here reads one. Memory is fixed: each window is
//! [`BUCKETS`] buckets of a tenth of its length, so a [`Meter`] is the same
//! size whatever the budgets and however long the connection lives.
//!
//! The window slides by buckets: a charge at `now` counts the charges of the
//! buckets that started in the last window's length, so the span counted is
//! between nine tenths of the window and the whole of it. A budget is never
//! more generous than it says, by more than a tenth of its window's time.

use crate::error::{H2Error, Reason};
use crate::frame::ErrorCode;

/// How many buckets a window is cut into.
pub const BUCKETS: usize = 10;

/// What is counted (`docs/PROTOCOLS.md` §3.4's rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A stream reset by the client before its response began, or reset by
    /// ferrgate for the client's error (Rapid Reset and MadeYouReset).
    RapidReset,
    /// A PING.
    Ping,
    /// A SETTINGS (not an ACK).
    Settings,
    /// A DATA, HEADERS or CONTINUATION frame with nothing in it.
    Empty,
    /// A WINDOW_UPDATE.
    WindowUpdate,
    /// A PRIORITY.
    Priority,
    /// A frame of a type this crate does not know (RFC 9113 §5.5): skipped,
    /// but not for free. ferrgate's own row, beside the table's.
    Unknown,
}

impl Kind {
    /// Every kind, in [`Kind::index`] order.
    pub const ALL: [Kind; KINDS] = [
        Kind::RapidReset,
        Kind::Ping,
        Kind::Settings,
        Kind::Empty,
        Kind::WindowUpdate,
        Kind::Priority,
        Kind::Unknown,
    ];

    /// Its place in [`Kind::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Kind::RapidReset => 0,
            Kind::Ping => 1,
            Kind::Settings => 2,
            Kind::Empty => 3,
            Kind::WindowUpdate => 4,
            Kind::Priority => 5,
            Kind::Unknown => 6,
        }
    }

    /// The reason code of its budget's being exceeded.
    #[must_use]
    pub const fn reason(self) -> Reason {
        match self {
            Kind::RapidReset => Reason::RapidReset,
            Kind::Ping => Reason::PingFlood,
            Kind::Settings => Reason::SettingsFlood,
            Kind::Empty => Reason::EmptyFrames,
            Kind::WindowUpdate => Reason::WindowUpdateFlood,
            Kind::Priority => Reason::PriorityFlood,
            Kind::Unknown => Reason::UnknownFlood,
        }
    }
}

/// How many kinds there are.
pub const KINDS: usize = 7;

/// One budget: at most `count` charges in any `window_ms` milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// The charges allowed in a window.
    pub count: u32,
    /// The window's length, in milliseconds.
    pub window_ms: u64,
}

impl Budget {
    /// `count` per `window_ms`.
    #[must_use]
    pub const fn new(count: u32, window_ms: u64) -> Budget {
        Budget { count, window_ms }
    }

    /// A bucket's length: a tenth of the window, at least 1 ms.
    const fn bucket_ms(self) -> u64 {
        match self.window_ms.checked_div(BUCKETS as u64) {
            Some(0) | None => 1,
            Some(width) => width,
        }
    }
}

/// The budgets of a connection, `docs/PROTOCOLS.md` §3.4's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budgets {
    /// Rapid Reset and MadeYouReset: 100 per 10 s.
    pub rapid_reset: Budget,
    /// PING: 10 a second.
    pub ping: Budget,
    /// SETTINGS: 10 a second.
    pub settings: Budget,
    /// Empty DATA, HEADERS and CONTINUATION: 100 per 10 s.
    pub empty: Budget,
    /// WINDOW_UPDATE: 1,000 per 10 s.
    pub window_update: Budget,
    /// PRIORITY: 1,000 per 10 s.
    pub priority: Budget,
    /// Unknown frame types: 1,000 per 10 s (ferrgate's own choice).
    pub unknown: Budget,
}

impl Budgets {
    /// The defaults.
    pub const DEFAULT: Budgets = Budgets {
        rapid_reset: Budget::new(100, 10_000),
        ping: Budget::new(10, 1_000),
        settings: Budget::new(10, 1_000),
        empty: Budget::new(100, 10_000),
        window_update: Budget::new(1_000, 10_000),
        priority: Budget::new(1_000, 10_000),
        unknown: Budget::new(1_000, 10_000),
    };

    /// The budget of `kind`.
    #[must_use]
    pub const fn of(&self, kind: Kind) -> Budget {
        match kind {
            Kind::RapidReset => self.rapid_reset,
            Kind::Ping => self.ping,
            Kind::Settings => self.settings,
            Kind::Empty => self.empty,
            Kind::WindowUpdate => self.window_update,
            Kind::Priority => self.priority,
            Kind::Unknown => self.unknown,
        }
    }
}

impl Default for Budgets {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A budget was exceeded: the connection is to be sent
/// `GOAWAY(ENHANCE_YOUR_CALM)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exceeded {
    /// Which.
    pub kind: Kind,
}

impl Exceeded {
    /// The connection error it is.
    #[must_use]
    pub const fn error(self) -> H2Error {
        H2Error::connection(ErrorCode::ENHANCE_YOUR_CALM, self.kind.reason())
    }
}

impl From<Exceeded> for H2Error {
    fn from(exceeded: Exceeded) -> H2Error {
        exceeded.error()
    }
}

/// One sliding window: [`BUCKETS`] counters, each with the bucket number it
/// counts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    counts: [u32; BUCKETS],
    epochs: [u64; BUCKETS],
    /// The latest bucket number seen: a clock that steps back is read as
    /// standing still, so it cannot erase what was counted.
    latest: u64,
}

impl Window {
    /// An empty window.
    pub const EMPTY: Window = Window {
        counts: [0; BUCKETS],
        epochs: [0; BUCKETS],
        latest: 0,
    };

    /// The charges counted in the window ending at `now_ms`.
    #[must_use]
    pub fn count(&self, budget: Budget, now_ms: u64) -> u32 {
        let epoch = self.epoch(budget, now_ms);
        self.sum(epoch)
    }

    /// Count one charge at `now_ms`, unless the window already holds
    /// `budget.count`.
    ///
    /// Whether it was counted: `false` when the budget is spent.
    #[must_use]
    pub fn charge(&mut self, budget: Budget, now_ms: u64) -> bool {
        let epoch = self.epoch(budget, now_ms);
        self.latest = epoch;
        if self.sum(epoch) >= budget.count {
            return false;
        }
        let slot = usize::try_from(epoch.checked_rem(BUCKETS as u64).unwrap_or(0)).unwrap_or(0);
        if let (Some(count), Some(at)) = (self.counts.get_mut(slot), self.epochs.get_mut(slot)) {
            if *at != epoch {
                *at = epoch;
                *count = 0;
            }
            *count = count.saturating_add(1);
        }
        true
    }

    fn epoch(&self, budget: Budget, now_ms: u64) -> u64 {
        let epoch = now_ms.checked_div(budget.bucket_ms()).unwrap_or(0);
        epoch.max(self.latest)
    }

    fn sum(&self, epoch: u64) -> u32 {
        self.counts
            .iter()
            .zip(self.epochs.iter())
            .filter(|&(_, &at)| epoch.saturating_sub(at) < BUCKETS as u64)
            .fold(0u32, |sum, (&count, _)| sum.saturating_add(count))
    }
}

impl Default for Window {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// A connection's flood meter: a [`Window`] per [`Kind`], held to its
/// [`Budgets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Meter {
    budgets: Budgets,
    windows: [Window; KINDS],
}

impl Meter {
    /// A meter with nothing counted.
    #[must_use]
    pub const fn new(budgets: Budgets) -> Meter {
        Meter {
            budgets,
            windows: [Window::EMPTY; KINDS],
        }
    }

    /// Its budgets.
    #[must_use]
    pub const fn budgets(&self) -> &Budgets {
        &self.budgets
    }

    /// Charge one `kind` at `now_ms`.
    ///
    /// # Errors
    ///
    /// [`Exceeded`] when `kind`'s budget is spent in the window ending at
    /// `now_ms`; the charge is not counted.
    pub fn charge(&mut self, kind: Kind, now_ms: u64) -> Result<(), Exceeded> {
        let budget = self.budgets.of(kind);
        let counted = self
            .windows
            .get_mut(kind.index())
            .is_some_and(|window| window.charge(budget, now_ms));
        if counted {
            Ok(())
        } else {
            Err(Exceeded { kind })
        }
    }

    /// The charges of `kind` in the window ending at `now_ms`.
    #[must_use]
    pub fn count(&self, kind: Kind, now_ms: u64) -> u32 {
        let budget = self.budgets.of(kind);
        self.windows
            .get(kind.index())
            .map_or(0, |window| window.count(budget, now_ms))
    }
}

impl Default for Meter {
    fn default() -> Self {
        Self::new(Budgets::DEFAULT)
    }
}
