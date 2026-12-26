#![allow(unsafe_code)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call is forwarded to System with the caller's layout; the counter is a
// const-initialised thread local, which needs no allocation.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

use amper_client_core::{DataPath, FrameTime, RigId, SocketId, Sockets};
use amper_ui::{Kind, Ui, UiInput};
use glam::{Affine3A, Mat4};

struct Empty;
impl Sockets for Empty {
    fn root(&self, _: RigId) -> Option<Affine3A> {
        None
    }
    fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
        None
    }
}
#[test]
fn changing_hud_values_allocate_nothing_after_warmup() {
    let mut ui = Ui::default();
    ui.load_font(&DataPath::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
    ))
    .unwrap();
    let score = ui.model().declare("score", Kind::Int);
    let hp = ui.model().declare("hp", Kind::Float);
    let json=br#"{"screen":"hud","layer":"hud","root":{"box":{"style":{"size":[1000,600],"align":"center","justify":"center"},"children":[
 {"text":{"bind":"score","pop":{"scale":1.3,"flash":[1,0,0,1],"seconds":0.2}}},
 {"bar":{"bind":"hp","drain":{"delay":0.1,"seconds":0.3,"colour":[1,1,0,1]},"shake":{"pixels":6,"seconds":0.2}}}
 ]}}}"#;
    let screen = ui
        .load_screen(&DataPath::from_bytes("hud.json", &json[..], 0))
        .unwrap();
    ui.push(screen);
    let mut frame = |i: u64| {
        ui.model().set_i64(score, 100 + (i % 10) as i64);
        ui.model().set_f32(hp, 1. - (i % 10) as f32 * 0.1);
        ui.update(
            FrameTime {
                index: i,
                now: i as f64 / 60.,
                ..Default::default()
            },
            &Empty,
            Mat4::IDENTITY,
        );
        ui.compose([2560, 1440], Mat4::IDENTITY);
    };
    for i in 0..40 {
        frame(i);
    }
    let start = allocations();
    for i in 40..160 {
        frame(i);
    }
    assert_eq!(allocations() - start, 0);
}

#[test]
fn a_modal_above_8192_nodes_keeps_input_and_reuses_placements() {
    let mut ui = Ui::default();
    let hud = br#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
        {"for":{"index":"i","count":4096,"nodes":[{"box":{}}]}},
        {"for":{"index":"j","count":4095,"nodes":[{"box":{}}]}}
    ]}}}"#;
    let dialog = br#"{"screen":"dialog","layer":"modal","on_back":"back",
        "root":{"button":{"id":"cancel","on":{"activate":"cancel"},
            "style":{"size":[200,60],"background":[1,0,0,1]}}}}"#;
    let hud = ui
        .load_screen(&DataPath::from_bytes("hud.json", &hud[..], 0))
        .unwrap();
    let dialog = ui
        .load_screen(&DataPath::from_bytes("dialog.json", &dialog[..], 0))
        .unwrap();
    ui.push(hud);
    ui.push(dialog);
    ui.compose([2560, 1440], Mat4::IDENTITY);
    let start = allocations();
    ui.compose([2560, 1440], Mat4::IDENTITY);
    assert_eq!(allocations(), start);
    assert!(ui.stats().quads > 0);
    let cancel = ui.node(dialog, "cancel").unwrap();
    let point = ui.node_rect(cancel).unwrap().center();
    assert_eq!(ui.hit(point), Some(cancel));
    ui.input(UiInput::Pointer(point));
    assert!(ui.input(UiInput::Press));
    assert!(ui.input(UiInput::Release));
    assert!(ui.input(UiInput::Back));
    assert_eq!(ui.actions().len(), 2);
    assert_eq!(ui.action_name(ui.actions()[0].name), Some("cancel"));
    assert_eq!(ui.action_name(ui.actions()[1].name), Some("back"));
}

#[test]
fn tabbing_inside_a_scroll_view_reuses_storage() {
    let mut ui = Ui::default();
    let json = br#"{"screen":"menu","layer":"menu","root":{"scroll":{
        "style":{"size":[200,100]},"children":[
            {"button":{"style":{"size":[100,60]}}},
            {"button":{"style":{"size":[100,60]}}}
        ]}}}"#;
    let screen = ui
        .load_screen(&DataPath::from_bytes("menu.json", &json[..], 0))
        .unwrap();
    ui.push(screen);
    ui.compose([2560, 1440], Mat4::IDENTITY);
    let mut next = || ui.input(amper_ui::UiInput::Tab { backwards: false });
    assert!(next());
    assert!(next());
    let start = allocations();
    assert!(next());
    assert_eq!(allocations(), start);
}

#[test]
fn unchanged_repeats_lay_out_without_allocating_after_a_swap() {
    let mut ui = Ui::default();
    let rows = ui.model().declare("rows", Kind::List);
    ui.model().set_len(rows, 64);
    for i in 0..64 {
        ui.model().item(rows, i).set_key(i as u64);
    }
    let json = br#"{"screen":"menu","layer":"menu","root":{"repeat":{
        "list":"rows","item":{"box":{}}}}}"#;
    let menu = ui
        .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
        .unwrap();
    ui.push(menu);
    ui.layout([2560, 1440]);
    assert!(ui.model().swap_items(rows, 0, 63));
    ui.layout([2560, 1440]);
    let start = allocations();
    ui.layout([2560, 1440]);
    assert_eq!(allocations(), start);
}
