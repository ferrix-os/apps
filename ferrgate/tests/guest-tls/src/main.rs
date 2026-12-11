//! `fg-tls-selftest`: the app test `tls`'s program in the guest (see the lib
//! target for what it does). This file is its glue to the system it runs on;
//! the heap, the lines and the clock are `ferrgate-guest-glue`'s, shared with
//! the other guest programs.
//!
//! Its generator is the kernel's `RANDOM_FILL` where the system answers it,
//! else `getrandom(2)`, and it says which (`RANDOM_FILL` refused a program
//! started from the shell in d11t-tls-max-4). Exit status 0 when every step
//! passed.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicU8, Ordering};
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::{ClientId, Holder};
use ferrix_rt::linux::numbers;
use ferrix_rt::native::lift_calls;
use ferrix_rt::{Bootstrap, Kernel};
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

// The heap is the glue crate's global allocator: linked for it.
use ferrgate_guest_glue as _;

ferrix_rt::entry!(main);

/// Which generator answered: 0 none yet, 1 `RANDOM_FILL`, 2 `getrandom(2)`.
static SOURCE: AtomicU8 = AtomicU8::new(0);

/// The system's generator.
#[derive(Debug)]
struct SystemRandom;

impl Random for SystemRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        if SOURCE.load(Ordering::Relaxed) != 2 && lift_calls::random_fill(Kernel, out).is_ok() {
            SOURCE.store(1, Ordering::Relaxed);
            return Ok(());
        }
        SOURCE.store(2, Ordering::Relaxed);
        let mut done = 0;
        while let Some(rest) = out.get_mut(done..).filter(|rest| !rest.is_empty()) {
            // SAFETY: `rest` is this program's own writable memory of the
            // length passed, from the heap below, which the Linux side reaches.
            let got = unsafe {
                ferrix_rt::linux::call(
                    numbers::GETRANDOM,
                    [rest.as_mut_ptr() as usize, rest.len(), 0, 0, 0, 0],
                )
            }
            .map_err(|_| RandomFailed)?;
            if got == 0 {
                return Err(RandomFailed);
            }
            done += got;
        }
        Ok(())
    }
}

/// The generator, for the program's life.
static RANDOM: SystemRandom = SystemRandom;

/// The realtime clock.
#[derive(Debug)]
struct SystemClock;

impl TimeProvider for SystemClock {
    fn current_time(&self) -> Option<UnixTime> {
        let (seconds, nanos) = ferrgate_guest_glue::realtime()?;
        Some(UnixTime::since_unix_epoch(Duration::new(seconds, nanos)))
    }
}

/// The key holder on this one thread, behind its protocol.
struct LocalHolder(RefCell<(Holder<'static>, ClientId)>);

// SAFETY: the program has one thread; no two calls run at once.
unsafe impl Sync for LocalHolder {}

impl core::fmt::Debug for LocalHolder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("LocalHolder")
    }
}

impl KeyChannel for LocalHolder {
    fn call(&self, request: &[u8]) -> Result<Vec<u8>, ChannelError> {
        let mut held = self.0.try_borrow_mut().map_err(|_| ChannelError)?;
        let (holder, client) = &mut *held;
        let client = *client;
        let now = ferrix_rt::linux::monotonic_nanos().unwrap_or(0) / 1_000_000;
        Ok(holder.serve(client, now, request))
    }
}

/// Write a line to standard output.
fn say(line: &str) {
    ferrgate_guest_glue::say(line);
}

fn main(_: Bootstrap) -> i32 {
    let (holder, client) = match ferrgate_guest_tls::holder(&RANDOM, &mut say) {
        Ok(made) => made,
        Err(why) => {
            say(&alloc::format!("fg-tls-selftest: FAILED: {why}"));
            return 1;
        }
    };
    let channel = Arc::new(LocalHolder(RefCell::new((holder, client))));
    let passed = ferrgate_guest_tls::run(&RANDOM, Arc::new(SystemClock), channel, &mut say);
    say(match SOURCE.load(Ordering::Relaxed) {
        1 => "fg-tls-selftest: generator was the kernel's RANDOM_FILL",
        2 => "fg-tls-selftest: generator was getrandom(2): RANDOM_FILL refused this program",
        _ => "fg-tls-selftest: generator never asked",
    });
    i32::from(!passed)
}
