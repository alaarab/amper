//! A dedicated integration binary so instrumentation applies only here.
#![allow(unsafe_code)]

#[path = "support/packet.rs"]
mod packet;

use amper_core::wire::{BitReader, BitWriter, Delta, Wire, WireCx};
use packet::Packet;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

thread_local! {
    static ALLOCATIONS: Cell<Option<usize>> = const { Cell::new(None) };
}

struct CountingAllocator;

fn count() {
    let _ = ALLOCATIONS.try_with(|slot| {
        if let Some(count) = slot.get() {
            slot.set(Some(count + 1));
        }
    });
}

// SAFETY: Every call forwards the original pointer and layout to System.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: The caller supplies a valid layout.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        // SAFETY: The caller supplies a valid layout.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        // SAFETY: The pointer, old layout, and new size satisfy the caller's contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: The pointer and layout refer to the allocation being freed.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
fn fixed_capacity_struct_encodes_and_decodes_without_allocations() {
    let cx = WireCx {
        id_bits: 12,
        pos_bits: [16, 14],
    };
    let (base, value) = packet::samples();
    let mut bytes = [0; 512];

    ALLOCATIONS.set(Some(0));
    let mut w = BitWriter::new(&mut bytes);
    black_box(&value).write(&mut w, &cx).unwrap();
    let mut r = BitReader::new(black_box(w.finish()));
    let full = black_box(Packet::read(&mut r, &cx).unwrap());
    r.finish().unwrap();

    let mut w = BitWriter::new(&mut bytes);
    black_box(&value)
        .write_change(black_box(&base), &mut w, &cx)
        .unwrap();
    let mut r = BitReader::new(black_box(w.finish()));
    let delta = black_box(Packet::read_change(black_box(&base), &mut r, &cx).unwrap());
    r.finish().unwrap();
    let allocations = ALLOCATIONS.replace(None);

    assert_eq!(allocations, Some(0));
    assert!(value.same(&full));
    assert!(value.same(&delta));
}
