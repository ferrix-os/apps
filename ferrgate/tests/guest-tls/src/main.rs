//! `fg-tls-selftest`: the app test `tls`'s program in the guest (see the lib
//! target for what it does). This file is its glue to the system it runs on;
//! the heap, the lines and the clock are `ferrgate-guest-glue`'s, shared with
//! the other guest programs.
//!
//! Its generator and its clock are `ferrix_rt::System`'s, the backend the
//! runtime was built with (Ferrix's `docs/microkernel/NATIVE-MAX.md` section
//! 5): the kernel's `RANDOM_FILL`, `getrandom(2)`, or the transitional one,
//! `RANDOM_FILL` and then `getrandom(2)` (`RANDOM_FILL` refused a program
//! started from the shell in d11t-tls-max-4). It says which backend. Exit
//! status 0 when every step passed.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::{ClientId, Holder};
use ferrix_rt::Bootstrap;
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

// The heap is the glue crate's global allocator: linked for it.
use ferrgate_guest_glue as _;

ferrix_rt::entry!(main);

/// Whether the generator was asked.
static ASKED: AtomicBool = AtomicBool::new(false);

/// The system's generator.
#[derive(Debug)]
struct SystemRandom;

impl Random for SystemRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        ASKED.store(true, Ordering::Relaxed);
        ferrix_rt::random_fill(out).map_err(|_| RandomFailed)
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
        let now = ferrix_rt::monotonic_nanos().unwrap_or(0) / 1_000_000;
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
    if ASKED.load(Ordering::Relaxed) {
        say(&alloc::format!(
            "fg-tls-selftest: generator was ferrix_rt::System's, the {} backend",
            ferrix_rt::BACKEND
        ));
    } else {
        say("fg-tls-selftest: generator never asked");
    }
    i32::from(!passed)
}
