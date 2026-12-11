//! `fg-tls-selftest`: the app test `tls`'s program in the guest (see the lib
//! target for what it does). This file is its glue to the system it runs on.
//!
//! The app test starts it from the guest's shell, so it is a program linuxd
//! started, not a native unit: it runs as Linux programs do, and the system
//! serves it what it serves them. Its heap is anonymous memory from
//! `mmap(2)`, which the Linux side can read and write (the first runs under
//! max, d11t-tls-max-3 and -4, showed that memory it mapped with native VMO
//! calls, and stack pages it touched first, read as zeros to `write(2)`).
//! Its generator is the kernel's `RANDOM_FILL` where the system answers it,
//! else `getrandom(2)`, and it says which (`RANDOM_FILL` refused a program
//! started this way in d11t-tls-max-4); its clock is `clock_gettime(2)`.
//! Exit status 0 when every step passed.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::{RefCell, UnsafeCell};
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
        let mut time = Box::new([0_i64; 2]);
        // SAFETY: `time` is a `struct timespec` of this program's heap.
        unsafe {
            ferrix_rt::linux::call(
                numbers::CLOCK_GETTIME,
                [0, time.as_mut_ptr() as usize, 0, 0, 0, 0],
            )
        }
        .ok()?;
        let [seconds, nanos] = *time;
        let seconds = u64::try_from(seconds).ok()?;
        let nanos = u32::try_from(nanos).ok()?;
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

/// Write a line to standard output, from the heap.
fn say(line: &str) {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    let _ = ferrix_rt::linux::write(1, &bytes);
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

/// A heap over anonymous `mmap(2)` memory this program keeps: blocks are
/// taken in order, and the last one taken is given back or grown in place,
/// which is most of a vector's life; others are kept until the program ends.
struct Heap(UnsafeCell<(usize, usize, usize)>);

// SAFETY: the program has one thread.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new((0, 0, 0)));

/// Each mapping's size, at least.
const CHUNK: usize = 4 << 20;

/// `PROT_READ | PROT_WRITE`.
const READ_WRITE: usize = 3;

/// `MAP_PRIVATE | MAP_ANONYMOUS`.
const PRIVATE_ANONYMOUS: usize = 0x22;

// SAFETY: every block handed out lies in a mapping this keeps for the
// program's life, is aligned as asked, and no two live blocks overlap: the
// cursor only moves back over the last block, when it is freed.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: one thread; no other reference to the state lives now.
        let state = unsafe { &mut *self.0.get() };
        let (next, end, _) = *state;
        let size = layout.size().max(1);
        let mut start = next.next_multiple_of(layout.align().max(1));
        if next == 0 || start + size > end {
            let bytes = size.next_multiple_of(4096).max(CHUNK);
            // SAFETY: a new anonymous mapping, at an address the system
            // chooses; nothing of this program's is touched.
            let mapped = unsafe {
                ferrix_rt::linux::call(
                    numbers::MMAP,
                    [0, bytes, READ_WRITE, PRIVATE_ANONYMOUS, usize::MAX, 0],
                )
            };
            let Ok(at) = mapped else {
                return core::ptr::null_mut();
            };
            state.1 = at + bytes;
            start = at.next_multiple_of(layout.align().max(1));
        }
        state.0 = start + size;
        state.2 = start;
        start as *mut u8
    }

    unsafe fn dealloc(&self, block: *mut u8, _: Layout) {
        // SAFETY: one thread; no other reference to the state lives now.
        let state = unsafe { &mut *self.0.get() };
        if block as usize == state.2 {
            state.0 = state.2;
            state.2 = 0;
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: one thread; no other reference to the state lives now.
        let state = unsafe { &mut *self.0.get() };
        if block as usize == state.2 && state.2 + new_size <= state.1 {
            state.0 = state.2 + new_size.max(1);
            return block;
        }
        let Ok(new_layout) = Layout::from_size_align(new_size, layout.align()) else {
            return core::ptr::null_mut();
        };
        // SAFETY: a valid layout, as `GlobalAlloc::alloc` asks.
        let moved = unsafe { self.alloc(new_layout) };
        if !moved.is_null() {
            // SAFETY: both blocks are live and distinct, each at least the
            // smaller size long.
            unsafe { core::ptr::copy_nonoverlapping(block, moved, layout.size().min(new_size)) };
            // SAFETY: `block` was handed out with `layout` and is not used again.
            unsafe { self.dealloc(block, layout) };
        }
        moved
    }
}
