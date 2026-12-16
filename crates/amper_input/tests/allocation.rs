//! A dedicated integration binary so instrumentation applies only here.
#![allow(unsafe_code)]

use amper_client_core::{DataPath, FrameTime};
use amper_input::{Input, PadEvent, PadId, PadSide};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use winit::keyboard::KeyCode;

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

fn allocations(run: impl FnOnce()) -> usize {
    ALLOCATIONS.with(|slot| slot.set(Some(0)));
    run();
    ALLOCATIONS.with(|slot| slot.take().unwrap())
}

#[test]
fn feeding_bound_sticks_and_chords_does_not_allocate() {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "input.json",
            br#"{"contexts":{"match":{"actions":{
                "move":{"kind":"axis2","bindings":[{"device":"gamepad","control":"LeftStick"}]},
                "next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]},
                "prev":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"Shift+Tab"}
                ]}
            }}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    let pad = PadId(0);
    let stick = |x| PadEvent::Stick {
        pad,
        side: PadSide::Left,
        x,
        y: 0.0,
    };
    input.replay_pad_events(&[PadEvent::Connected(pad), stick(0.5)]);
    input.sample(FrameTime::default());
    let movement = input.action("move");
    let prev = input.action("prev");

    let count = allocations(|| {
        for step in 0..60 {
            input.replay_pad_events(&[stick(0.4 + step as f32 * 0.01)]);
            // Releasing Shift first ends the chord through the resolve-all path.
            for (key, held) in [
                (KeyCode::ShiftLeft, true),
                (KeyCode::Tab, true),
                (KeyCode::ShiftLeft, false),
                (KeyCode::Tab, false),
            ] {
                input.queue_key(key, held);
            }
            input.sample(FrameTime::default());
        }
    });
    assert_eq!(count, 0);
    assert!(input.state().axis(movement).x > 0.0);
    assert_eq!(input.state().released(prev), 1);
}
