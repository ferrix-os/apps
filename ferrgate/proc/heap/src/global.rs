//! The global allocator, on a kernel's target.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;

use ferrix_rt::Kernel;
use ferrix_rt::native::pending::Protection;
use ferrix_rt::native::vmo;

use crate::{ARENA, CHUNK, CLASSES, MOST_MAPPED, class_of, place};

/// The static arena: zero, so it costs the image nothing but its size.
#[repr(C, align(4096))]
struct Arena(UnsafeCell<[u8; ARENA]>);

// SAFETY: one thread; only `Heap` reaches the arena, through its state.
unsafe impl Sync for Arena {}

static ARENA_BYTES: Arena = Arena(UnsafeCell::new([0; ARENA]));

/// The allocator's state.
struct State {
    /// Each class's free list: the first object's address, 0 for none.
    free: [usize; CLASSES],
    /// Where the current chunk's unused bytes begin, 0 before the first.
    next: usize,
    /// Where the current chunk ends.
    end: usize,
    /// Whether the arena has been taken as a chunk.
    arena_taken: bool,
    /// Bytes mapped beyond the arena.
    mapped: usize,
}

impl State {
    /// A new chunk: the arena first, then a mapped VMO, within the bound.
    fn chunk(&mut self) -> Option<(usize, usize)> {
        if !self.arena_taken {
            self.arena_taken = true;
            let start = ARENA_BYTES.0.get().cast::<u8>().addr();
            return Some((start, start.checked_add(ARENA)?));
        }
        let mapped = self.mapped.checked_add(CHUNK)?;
        if mapped > MOST_MAPPED {
            return None;
        }
        let made = vmo::create(Kernel, CHUNK).ok()?;
        // Mapped for the process's life: the handle goes, the mapping stays.
        let at = made.map(None, CHUNK, Protection::ReadWrite, 0).ok()?;
        self.mapped = mapped;
        Some((at, at.checked_add(CHUNK)?))
    }

    /// An object of class `class`, `size` bytes.
    fn take(&mut self, class: usize, size: usize) -> *mut u8 {
        let Some(head) = self.free.get(class).copied() else {
            return ptr::null_mut();
        };
        if head != 0 {
            let object = head as *mut usize;
            // SAFETY: a free object holds the next one's address in its first
            // word, written by `release`; it is ours, aligned and unused.
            let next = unsafe { object.read() };
            if let Some(slot) = self.free.get_mut(class) {
                *slot = next;
            }
            return object.cast();
        }
        for _ in 0..2 {
            if self.next != 0
                && let Some(start) = place(self.next, size)
                && let Some(after) = start.checked_add(size)
                && after <= self.end
            {
                self.next = after;
                return start as *mut u8;
            }
            let Some((start, end)) = self.chunk() else {
                return ptr::null_mut();
            };
            self.next = start;
            self.end = end;
        }
        ptr::null_mut()
    }

    /// Put `object` of class `class` back on its list.
    fn release(&mut self, class: usize, object: *mut u8) {
        let Some(head) = self.free.get_mut(class) else {
            return;
        };
        // SAFETY: handed out for this class, so aligned and at least 16
        // bytes, and no longer used: its first word is ours to write.
        unsafe { object.cast::<usize>().write(*head) };
        *head = object.addr();
    }
}

/// The heap: its state, for one thread.
struct Heap(UnsafeCell<State>);

// SAFETY: ferrgate's processes run one thread each; nothing reaches the state
// from two at once.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new(State {
    free: [0; CLASSES],
    next: 0,
    end: 0,
    arena_taken: false,
    mapped: 0,
}));

// SAFETY: a block handed out is live, unshared and of at least the layout's
// size and alignment until it comes back through `dealloc`: chunks are
// page-aligned, classes are powers of two, and an object is placed at a
// multiple of its class's size up to a page, which no alignment served
// exceeds.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: one thread; no other reference to the state lives now.
        let state = unsafe { &mut *self.0.get() };
        match class_of(layout.size(), layout.align()) {
            Some((class, size)) => state.take(class, size),
            None => ptr::null_mut(),
        }
    }

    unsafe fn dealloc(&self, object: *mut u8, layout: Layout) {
        // SAFETY: one thread; no other reference to the state lives now.
        let state = unsafe { &mut *self.0.get() };
        if let Some((class, _)) = class_of(layout.size(), layout.align()) {
            state.release(class, object);
        }
    }
}
