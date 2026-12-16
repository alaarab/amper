//! Times allocate-and-free pairs through `heap::Scoped` against the bare allocator.
//! Run with `--release --features heap-scopes --example heap_overhead`.
//!
//! `churn` frees each block before the next, so the total never sets a peak.
//! `climb` holds every block, so the total sets a peak on each allocation and
//! copies the scope composition once per `TOTAL_PEAK_STEP`.
#![allow(unsafe_code)] // Calls the allocator directly.
#![allow(clippy::disallowed_methods)] // Wall time is the measurement.

use amper_client_core::heap::{Scope, Scoped, TOTAL_PEAK_STEP, enter, snapshot};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    time::Instant,
};

const BLOCKS: usize = 1 << 20;
const ROUNDS: usize = 9;

fn churn(allocator: &impl GlobalAlloc, layout: Layout) -> f64 {
    let start = Instant::now();
    for _ in 0..BLOCKS {
        // SAFETY: The layout is nonzero and each block is freed once with it.
        unsafe { allocator.dealloc(black_box(allocator.alloc(layout)), layout) };
    }
    start.elapsed().as_secs_f64() * 1e9 / BLOCKS as f64
}

fn climb(allocator: &impl GlobalAlloc, layout: Layout, held: &mut Vec<*mut u8>) -> f64 {
    held.clear();
    let start = Instant::now();
    for _ in 0..BLOCKS {
        // SAFETY: The layout is nonzero.
        held.push(unsafe { allocator.alloc(layout) });
    }
    let ns = start.elapsed().as_secs_f64() * 1e9 / BLOCKS as f64;
    for &block in held.iter() {
        // SAFETY: Each block came from this allocator with this layout.
        unsafe { allocator.dealloc(block, layout) };
    }
    ns
}

fn median(mut samples: [f64; ROUNDS]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[ROUNDS / 2]
}

fn main() {
    let scoped = Scoped::new(System);
    let _scope = enter(Scope::Assets);
    let mut held = Vec::with_capacity(BLOCKS);
    println!("ns per allocation, median of {ROUNDS} rounds of {BLOCKS}; step {TOTAL_PEAK_STEP}");
    for size in [64, 4096] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        let bare = median(std::array::from_fn(|_| churn(&System, layout)));
        let counted = median(std::array::from_fn(|_| churn(&scoped, layout)));
        println!("churn {size:>5} B: bare {bare:6.1}  scoped {counted:6.1}");
        let bare = median(std::array::from_fn(|_| climb(&System, layout, &mut held)));
        let counted = median(std::array::from_fn(|_| climb(&scoped, layout, &mut held)));
        println!("climb {size:>5} B: bare {bare:6.1}  scoped {counted:6.1}");
    }
    let heap = snapshot();
    println!(
        "total peak {} B, composition recorded at {} B",
        heap.total.peak_bytes, heap.at_total_peak_bytes
    );
}
