//! `fg-super`'s decisions (`docs/PROCESSES.md` §5): which child starts when,
//! what an end costs, and what a log line may hold. A value with no handle
//! and no clock of its own, so the host's tests drive every state of it; the
//! program (`main.rs`) does the system calls.
//!
//! * [`Kind`]: the MVP's children (`docs/PHASES.md` §2.1): `fg-config`, which
//!   runs once and ends, then `fg-net`, `fg-files`, `fg-proxy`, `fg-http` and
//!   `fg-tls`, in the order of `docs/PROCESSES.md` §5.1 (listeners open last,
//!   so nothing is accepted before its path exists).
//! * [`Supervisor`]: each child's restart policy, the one init and `devmgr`
//!   share (`ferrix-restart`): a delay that doubles from 100 ms, at most five
//!   starts in ten seconds, then the child is **quarantined**, left down and
//!   reported. A faulted child is killed, never resumed.
//! * [`line`] and [`LineBudget`]: the debug-log lines `fg-super` writes for
//!   every child until `lode` (Ferrix's NS-12, ledger 11576 M1): one line a
//!   record, no CR, LF or control byte in it, cut at [`line::MAX`], and each
//!   child held to its share of the service's budget so one child cannot
//!   spend the others'.
//! * [`selftest`]: what `fg-super` checks when a shell starts it, the MVP's
//!   app test `start`.

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
#![deny(clippy::arithmetic_side_effects)]

extern crate alloc;

use core::time::Duration;

use ferrix_restart::{Decision, Ended, Instant, Policy, Restart};

pub mod line;
pub mod selftest;

/// A child process of the MVP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// `fg-config`: reads the configuration, answers a plan, ends.
    Config,
    /// `fg-net`: the TCP/IP stack on the steered ring.
    Net,
    /// `fg-files`: the sealed content bundle.
    Files,
    /// `fg-proxy`: the one upstream.
    Proxy,
    /// `fg-http`: HTTP/1.1, routing, secure headers.
    Http,
    /// `fg-tls`: TLS 1.3 records to plaintext.
    Tls,
}

impl Kind {
    /// Every kind, `fg-config` first.
    pub const ALL: [Kind; 6] = [
        Kind::Config,
        Kind::Net,
        Kind::Files,
        Kind::Proxy,
        Kind::Http,
        Kind::Tls,
    ];

    /// The order the long-lived children start in, once `fg-config` has
    /// answered a plan (`docs/PROCESSES.md` §5.1).
    pub const START_ORDER: [Kind; 5] = [Kind::Net, Kind::Files, Kind::Proxy, Kind::Http, Kind::Tls];

    /// The handed image it is built from.
    #[must_use]
    pub const fn image(self) -> &'static str {
        match self {
            Kind::Config => "fg-config",
            Kind::Net => "fg-net",
            Kind::Files => "fg-files",
            Kind::Proxy => "fg-proxy",
            Kind::Http => "fg-http",
            Kind::Tls => "fg-tls",
        }
    }

    /// Its short name in log lines.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Kind::Config => "config",
            Kind::Net => "net",
            Kind::Files => "files",
            Kind::Proxy => "proxy",
            Kind::Http => "http",
            Kind::Tls => "tls",
        }
    }

    /// Which ends restart it: `fg-config` ends on purpose once it has
    /// answered, so only a failure restarts it; every other child is meant
    /// to run until the service stops, so any end restarts it.
    #[must_use]
    pub const fn restart(self) -> Restart {
        match self {
            Kind::Config => Restart::OnFailure,
            _ => Restart::Always,
        }
    }

    /// Its index in [`Kind::ALL`].
    const fn index(self) -> usize {
        match self {
            Kind::Config => 0,
            Kind::Net => 1,
            Kind::Files => 2,
            Kind::Proxy => 3,
            Kind::Http => 4,
            Kind::Tls => 5,
        }
    }
}

/// The first restart's delay: 100 ms, doubled on each restart in a row.
pub const FIRST_DELAY: Duration = Duration::from_millis(100);
/// The most starts of one child in [`START_WINDOW`] before it is quarantined.
pub const MOST_STARTS: u32 = 5;
/// The window [`MOST_STARTS`] is counted in.
pub const START_WINDOW: Duration = Duration::from_secs(10);

/// Where a child is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Not started yet.
    Down,
    /// Started; its READY has not come.
    Starting,
    /// Running, READY said.
    Ready,
    /// Ended, to be started again at this time.
    Waiting(Instant),
    /// Ended and left down: its start limit is spent, or it ended as it
    /// should (`fg-config` after its plan).
    Stopped,
    /// Ended too often: left down, its group degraded, until the service
    /// restarts.
    Quarantined,
}

/// What the supervisor does about an end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Nothing more: it ended as it should.
    Leave,
    /// Start it again now.
    StartNow,
    /// Start it again at this time.
    StartAt(Instant),
    /// It is quarantined: say so at error, and start it no more.
    Quarantine,
}

/// One child's record.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Child {
    state: State,
    policy: Policy,
}

/// The MVP's children and their policies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Supervisor {
    children: [Child; 6],
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor {
    /// Every child down, each with its policy.
    #[must_use]
    pub fn new() -> Supervisor {
        Supervisor {
            children: Kind::ALL.map(|kind| Child {
                state: State::Down,
                policy: Policy::new(kind.restart(), FIRST_DELAY, MOST_STARTS, START_WINDOW),
            }),
        }
    }

    fn child(&self, kind: Kind) -> Option<&Child> {
        self.children.get(kind.index())
    }

    fn child_mut(&mut self, kind: Kind) -> Option<&mut Child> {
        self.children.get_mut(kind.index())
    }

    /// Where `kind` is.
    #[must_use]
    pub fn state(&self, kind: Kind) -> State {
        self.child(kind).map_or(State::Down, |child| child.state)
    }

    /// Count a start of `kind` at `now`, asked for rather than decided on: the
    /// first, or one after the service's plan changed. `false` when its start
    /// limit is spent, and it is then quarantined.
    pub fn start(&mut self, kind: Kind, now: Instant) -> bool {
        let Some(child) = self.child_mut(kind) else {
            return false;
        };
        if child.state == State::Quarantined {
            return false;
        }
        if child.policy.start(Some(now)) {
            child.state = State::Starting;
            true
        } else {
            child.state = State::Quarantined;
            false
        }
    }

    /// `kind` said READY.
    pub fn ready(&mut self, kind: Kind) {
        if let Some(child) = self.child_mut(kind)
            && child.state == State::Starting
        {
            child.state = State::Ready;
        }
    }

    /// `kind` ended at `now`, as `ended` says: a fault is
    /// [`Ended::CoreDump`] or [`Ended::Signal`], a missed watchdog
    /// [`Ended::Watchdog`]. A decided restart is counted against its start
    /// limit already.
    pub fn ended(&mut self, kind: Kind, ended: Ended, now: Instant) -> Action {
        let Some(child) = self.child_mut(kind) else {
            return Action::Leave;
        };
        if child.state == State::Quarantined {
            return Action::Quarantine;
        }
        match child.policy.decide(ended, Some(now)) {
            Decision::Stay => {
                child.state = State::Stopped;
                Action::Leave
            }
            Decision::Now => {
                child.state = State::Starting;
                Action::StartNow
            }
            Decision::At(at) => {
                child.state = State::Waiting(at);
                Action::StartAt(at)
            }
            Decision::GiveUp => {
                child.state = State::Quarantined;
                Action::Quarantine
            }
        }
    }

    /// The children whose restart is due at `now`, each moved to
    /// [`State::Starting`]: the caller builds them.
    pub fn due(&mut self, now: Instant) -> impl Iterator<Item = Kind> + use<> {
        let mut due = [None; 6];
        for (slot, (kind, child)) in due.iter_mut().zip(Kind::ALL.iter().zip(&mut self.children)) {
            if let State::Waiting(at) = child.state
                && at <= now
            {
                child.state = State::Starting;
                *slot = Some(*kind);
            }
        }
        due.into_iter().flatten()
    }

    /// When the next waiting restart is due, if any is.
    #[must_use]
    pub fn next_due(&self) -> Option<Instant> {
        self.children
            .iter()
            .filter_map(|child| match child.state {
                State::Waiting(at) => Some(at),
                _ => None,
            })
            .min()
    }

    /// Whether any child is quarantined: the service runs degraded.
    #[must_use]
    pub fn degraded(&self) -> bool {
        self.children
            .iter()
            .any(|child| child.state == State::Quarantined)
    }

    /// Whether every long-lived child said READY: the supervisor may say
    /// READY to the manager.
    #[must_use]
    pub fn all_ready(&self) -> bool {
        Kind::START_ORDER
            .iter()
            .all(|&kind| self.state(kind) == State::Ready)
    }
}

/// A child's share of the service's debug-log budget: a token bucket in
/// bytes, refilled by the clock. Ferrix's NS-12 bounds the whole service in
/// the kernel; this keeps one chatty child from spending its siblings'
/// share. A line that does not fit is dropped whole and counted, never cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineBudget {
    per_second: u64,
    burst: u64,
    tokens: u64,
    last: Instant,
    /// Lines dropped since the last [`LineBudget::take_dropped`].
    dropped: u64,
}

impl LineBudget {
    /// A full bucket of `burst` bytes, refilled at `per_second` bytes a
    /// second, at `now`.
    #[must_use]
    pub const fn new(per_second: u64, burst: u64, now: Instant) -> LineBudget {
        LineBudget {
            per_second,
            burst,
            tokens: burst,
            last: now,
            dropped: 0,
        }
    }

    /// Whether a line of `length` bytes may be written at `now`; if so, it is
    /// paid for, and if not, counted as dropped.
    pub fn take(&mut self, length: usize, now: Instant) -> bool {
        let elapsed = now.saturating_since(self.last);
        let earned = u128::from(self.per_second)
            .saturating_mul(elapsed.as_nanos())
            .checked_div(1_000_000_000)
            .unwrap_or(0);
        if earned > 0 {
            let earned = u64::try_from(earned).unwrap_or(u64::MAX);
            self.tokens = self.tokens.saturating_add(earned).min(self.burst);
            self.last = now;
        }
        let cost = u64::try_from(length).unwrap_or(u64::MAX);
        if cost <= self.tokens {
            self.tokens = self.tokens.saturating_sub(cost);
            true
        } else {
            self.dropped = self.dropped.saturating_add(1);
            false
        }
    }

    /// The lines dropped since the last call, and start counting again: the
    /// supervisor writes the count in a line of its own when it can.
    pub fn take_dropped(&mut self) -> u64 {
        core::mem::take(&mut self.dropped)
    }
}

#[cfg(test)]
mod tests;
