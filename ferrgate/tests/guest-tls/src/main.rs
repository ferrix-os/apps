//! `fg-tls-selftest`: the app test `tls`'s program in the guest (see the lib
//! target for what it does). This file is the native glue: a heap over the
//! kernel's VMOs, the kernel's generator (`RANDOM_FILL`) and realtime clock
//! (`CLOCK_READ`), the key holder behind a channel of one thread, and the
//! lines on standard output. Exit status 0 when every step passed.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::{RefCell, UnsafeCell};
use core::time::Duration;

use ferrgate_crypto::{Random, RandomFailed};
use ferrgate_keyproto::{ChannelError, KeyChannel};
use ferrgate_keys::{ClientId, Holder};
use ferrix_rt::native::lift_calls;
use ferrix_rt::native::pending::Protection;
use ferrix_rt::native::vmo;
use ferrix_rt::{Bootstrap, Kernel};
use rustls::pki_types::UnixTime;
use rustls::time_provider::TimeProvider;

ferrix_rt::entry!(main);

/// The kernel's generator.
#[derive(Debug)]
struct KernelRandom;

impl Random for KernelRandom {
    fn fill(&self, out: &mut [u8]) -> Result<(), RandomFailed> {
        lift_calls::random_fill(Kernel, out).map_err(|_| RandomFailed)
    }
}

/// The generator, for the program's life.
static RANDOM: KernelRandom = KernelRandom;

/// The kernel's realtime clock.
#[derive(Debug)]
struct KernelClock;

impl TimeProvider for KernelClock {
    fn current_time(&self) -> Option<UnixTime> {
        let nanos = lift_calls::clock_read(Kernel, 1).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_nanos(nanos)))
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
        let now = lift_calls::clock_read(Kernel, 0).unwrap_or(0) / 1_000_000;
        Ok(holder.serve(client, now, request))
    }
}

/// Write a line to standard output. The line is copied to the stack first:
/// it is often on the heap, in VMOs this program mapped with native calls,
/// which the Linux side that serves `write` does not read (the first run under
/// max, d11t-tls-max-3, printed blanks of the lines' lengths).
fn say(line: &str) {
    let mut buffer = [0_u8; 256];
    for chunk in line.as_bytes().chunks(buffer.len() - 1) {
        let length = chunk.len();
        if let Some(head) = buffer.get_mut(..length) {
            head.copy_from_slice(chunk);
        }
        let _ = ferrix_rt::linux::write(1, buffer.get(..length).unwrap_or_default());
    }
    let _ = ferrix_rt::linux::write(1, b"\n");
}

fn main(_: Bootstrap) -> i32 {
    let (holder, client) = match ferrgate_guest_tls::holder(&RANDOM) {
        Ok(made) => made,
        Err(why) => {
            say(&alloc::format!("fg-tls-selftest: FAILED: {why}"));
            return 1;
        }
    };
    let channel = Arc::new(LocalHolder(RefCell::new((holder, client))));
    let passed = ferrgate_guest_tls::run(&RANDOM, Arc::new(KernelClock), channel, &mut say);
    i32::from(!passed)
}

/// A heap over VMOs this program maps and keeps: blocks are taken in order,
/// and the last one taken is given back or grown in place, which is most of
/// a vector's life; others are kept until the program ends.
struct Heap(UnsafeCell<(usize, usize, usize)>);

// SAFETY: the program has one thread.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new((0, 0, 0)));

/// Each VMO's size, at least.
const CHUNK: usize = 4 << 20;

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
            let Ok(made) = vmo::create(Kernel, bytes) else {
                return core::ptr::null_mut();
            };
            let Ok(at) = made.map(None, bytes, Protection::ReadWrite, 0) else {
                return core::ptr::null_mut();
            };
            // The mapping outlives the handle's owner: kept for good.
            core::mem::forget(made);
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
