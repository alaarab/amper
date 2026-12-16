//! A thread-local allocator probe for executable netsim and server tests.
#![allow(unsafe_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static COUNT: Cell<Option<u64>> = const { Cell::new(None) };
}

/// System allocator wrapper that counts allocation and reallocation calls on the measuring
/// thread.
pub struct CountingAllocator;

impl CountingAllocator {
    /// Reset the calling thread's count and start recording, replacing any active measurement.
    pub fn begin() {
        COUNT.with(|count| count.set(Some(0)));
    }

    /// Stop recording on this thread and take the call count, or zero if inactive.
    pub fn end() -> u64 {
        COUNT.with(|count| count.replace(None).unwrap_or_default())
    }

    fn record() {
        let _ = COUNT.try_with(|count| {
            if let Some(n) = count.get() {
                count.set(Some(n + 1));
            }
        });
    }
}

// SAFETY: Allocation and deallocation are forwarded to System with the caller's layout.
// The thread-local probe requires no allocation and also works during thread teardown.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        Self::record();
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        Self::record();
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        Self::record();
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

/// Paired callbacks for measuring allocation calls within each instrumented simulation interval.
#[derive(Clone, Copy)]
pub struct AllocationProbe {
    /// Start a fresh count immediately before the measured work.
    pub begin: fn(),
    /// Stop counting and supply the number of calls to add to the run total.
    pub end: fn() -> u64,
}

impl AllocationProbe {
    /// Install [CountingAllocator] as the executable's global allocator before using this probe.
    pub const THREAD_LOCAL: Self = Self {
        begin: CountingAllocator::begin,
        end: CountingAllocator::end,
    };
}
