//! The kernel's clock, read without a call where the processor's counter allows it.
//!
//! On RISC-V the kernel's clock counts `time`, which programs may read. A call costs a
//! small core more than most of what the server does between two of them, so the kernel is
//! asked once a second and its answer carried on with the counter in between.
//!
//! The server has one thread; the cells are atomic only because a static must be.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
use ferrix_rt::{Kernel, native::lift_calls};

/// How long the counter is trusted before the kernel is asked again.
const RESYNC_NS: u64 = 1_000_000_000;
/// The shortest span the counter's rate is taken from.
const SPAN_NS: u64 = 200_000_000;
/// A clock and a counter read further apart than this may have had another program between.
const APART_NS: u64 = 100_000;
/// How often such a pair is read again.
const TRIES: usize = 3;

pub struct Clock {
    /// The first pair, from which the rate is measured.
    first_ns: AtomicU64,
    first_ticks: AtomicU64,
    /// The latest pair.
    base_ns: AtomicU64,
    base_ticks: AtomicU64,
    /// Nanoseconds a tick, 32 bits of them fraction; zero until measured.
    rate: AtomicU64,
    /// The latest answer.
    last: AtomicU64,
}

impl Clock {
    pub const fn new() -> Self {
        Self {
            first_ns: AtomicU64::new(0),
            first_ticks: AtomicU64::new(0),
            base_ns: AtomicU64::new(0),
            base_ticks: AtomicU64::new(0),
            rate: AtomicU64::new(0),
            last: AtomicU64::new(0),
        }
    }

    /// Nanoseconds since the kernel's clock started; never backwards.
    pub fn now(&self) -> u64 {
        let ns = self.reading().max(self.last.load(Relaxed));
        self.last.store(ns, Relaxed);
        ns
    }

    fn reading(&self) -> u64 {
        if !cfg!(target_arch = "riscv64") {
            return kernel();
        }
        let Some(ticks) = ferrix_rt::counter() else {
            return kernel();
        };
        let rate = self.rate.load(Relaxed);
        if rate != 0 {
            let since = carried(ticks.wrapping_sub(self.base_ticks.load(Relaxed)), rate);
            if since < RESYNC_NS {
                return self.base_ns.load(Relaxed).saturating_add(since);
            }
        }
        self.resync(rate)
    }

    /// Ask the kernel, and keep its answer with the counter's at the same moment.
    fn resync(&self, rate: u64) -> u64 {
        let mut least = u64::MAX;
        let (mut ns, mut ticks) = (0, 0);
        for _ in 0..TRIES {
            let before = counter();
            let read = kernel();
            let apart = counter().wrapping_sub(before);
            if apart < least {
                least = apart;
                ns = read;
                ticks = before.wrapping_add(apart / 2);
            }
            if rate != 0 && carried(apart, rate) < APART_NS {
                break;
            }
        }
        if self.first_ns.load(Relaxed) == 0 {
            self.first_ns.store(ns, Relaxed);
            self.first_ticks.store(ticks, Relaxed);
        }
        let span = ns.saturating_sub(self.first_ns.load(Relaxed));
        if span >= SPAN_NS {
            let ticks = ticks.wrapping_sub(self.first_ticks.load(Relaxed));
            self.rate.store(measured(span, ticks), Relaxed);
        }
        self.base_ns.store(ns, Relaxed);
        self.base_ticks.store(ticks, Relaxed);
        ns
    }
}

fn kernel() -> u64 {
    lift_calls::clock_read(Kernel, 0).unwrap_or_default()
}

fn counter() -> u64 {
    ferrix_rt::counter().unwrap_or_default()
}

/// Nanoseconds a tick in 32.32, or zero where it cannot be told.
fn measured(span_ns: u64, ticks: u64) -> u64 {
    (u128::from(span_ns) << 32)
        .checked_div(u128::from(ticks))
        .and_then(|rate| u64::try_from(rate).ok())
        .unwrap_or(0)
}

/// `ticks` in nanoseconds.
fn carried(ticks: u64, rate: u64) -> u64 {
    u64::try_from((u128::from(ticks) * u128::from(rate)) >> 32).unwrap_or(u64::MAX)
}
