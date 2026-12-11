//! What ferrgate's guest test programs share (`fg-tls-selftest`,
//! `fg-proxy-selftest`): the app tests start them from the guest's shell, so
//! each is a program linuxd started, served what Linux programs are. Their
//! heap is anonymous `mmap(2)` memory, which the Linux side reads and writes
//! (d11t-tls-max-3 and -4 showed that memory mapped with native VMO calls,
//! and stack pages touched first, read as zeros to `write(2)`); their lines
//! go to standard output from the heap; their clock is `clock_gettime(2)`.
//!
//! Empty but for the kernel's targets: a host build of the workspace has
//! nothing to build here.

#![no_std]
#![cfg(target_os = "none")]

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;

use ferrix_rt::linux::numbers;

/// Write a line to standard output, from the heap.
pub fn say(line: &str) {
    let mut bytes = Vec::with_capacity(line.len().saturating_add(1));
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    let _ = ferrix_rt::linux::write(1, &bytes);
}

/// The realtime clock: seconds and nanoseconds since the epoch.
#[must_use]
pub fn realtime() -> Option<(u64, u32)> {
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
    Some((u64::try_from(seconds).ok()?, u32::try_from(nanos).ok()?))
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
