//! One HUD written once: fragments with arguments, `for` blocks, size classes and style
//! variations, all expanded or chosen by the engine from screen data.

use amper_client_core::DataPath;
use amper_ui::{Kind, LayerName, ScreenId, Ui, UiInput};
use glam::Vec2;

fn fragment(ui: &mut Ui, name: &str, json: &str) {
    ui.screen_assets()
        .load_fragment(
            name,
            &DataPath::from_bytes(
                format!("fragments/{name}.json"),
                json.as_bytes().to_vec(),
                0,
            ),
        )
        .unwrap();
}

fn load(ui: &mut Ui, root: &str) -> Result<ScreenId, String> {
    let doc = format!(r#"{{"screen":"hud", "layer":"hud", "root":{root}}}"#);
    ui.load_screen(&DataPath::from_bytes(
        "screens/hud.json",
        doc.into_bytes(),
        0,
    ))
    .map_err(|error| error.to_string())
}

fn rect(ui: &Ui, screen: ScreenId, name: &str) -> Option<amper_ui::Rect> {
    ui.node(screen, name).and_then(|node| ui.node_rect(node))
}

/// Presses the node and returns the names of the actions it emitted.
fn press(ui: &mut Ui, screen: ScreenId, name: &str) -> Vec<String> {
    let at = rect(ui, screen, name).unwrap().center();
    ui.clear_actions();
    ui.input(UiInput::Pointer(at));
    ui.input(UiInput::Press);
    ui.input(UiInput::Release);
    ui.actions()
        .iter()
        .map(|action| ui.action_name(action.name).unwrap().to_owned())
        .collect()
}

#[test]
fn fragment_arguments_fill_ids_binds_actions_and_styles_and_an_instance_overrides_its_root() {
    let mut ui = Ui::default();
    ui.model().declare("price_0", Kind::Text);
    ui.model().declare("price_1", Kind::Text);
    let sold = ui.model().declare("sold_1", Kind::Bool);
    fragment(
        &mut ui,
        "card",
        r#"{"params": {"slot": null, "width": 100, "shown": true},
            "root": {"button": {"id": "card_{slot}", "bind": "price_{slot}", "visible": "{shown}",
                "on": {"activate": "buy_{slot}"},
                "style": {"anchor": "top_left", "left": 7, "size": ["{width}", 40]}}}}"#,
    );
    // A fragment without parameters is copied as it is written, braces and all.
    fragment(
        &mut ui,
        "plain",
        r#"{"root": {"box": {"id": "plain_{slot}", "style": {"size": [10, 10]}}}}"#,
    );
    let hud = load(
        &mut ui,
        r#"{"box": {"style": {"size": ["100%", "100%"]}, "children": [
            {"fragment": "card", "args": {"slot": 0}},
            {"fragment": "card", "args": {"slot": 1, "width": 300, "shown": "sold_1"},
             "style": {"left": null, "top": 50}},
            {"fragment": "plain"}
        ]}}"#,
    )
    .unwrap();
    ui.push(hud);
    ui.model().set_bool(sold, true);
    ui.layout([2560, 1440]);

    let first = rect(&ui, hud, "card_0").unwrap();
    assert_eq!(
        (first.min, first.size),
        (Vec2::new(7.0, 0.0), Vec2::new(100.0, 40.0))
    );
    // The override drops `left`, adds `top` and keeps the rest of the fragment's style.
    let second = rect(&ui, hud, "card_1").unwrap();
    assert_eq!(
        (second.min, second.size),
        (Vec2::new(0.0, 50.0), Vec2::new(300.0, 40.0))
    );
    assert!(rect(&ui, hud, "plain_{slot}").is_some());

    assert_eq!(press(&mut ui, hud, "card_1"), ["buy_1"]);
    assert_eq!(press(&mut ui, hud, "card_0"), ["buy_0"]);
    // The second card's `visible` became the binding it was given.
    ui.model().set_bool(sold, false);
    ui.layout([2560, 1440]);
    assert!(rect(&ui, hud, "card_1").is_none());
    assert!(rect(&ui, hud, "card_0").is_some());
}

#[test]
fn an_instance_override_patches_a_style_named_by_a_theme_token() {
    let mut ui = Ui::default();
    ui.screen_assets()
        .load_theme(&DataPath::from_bytes(
            "theme.json",
            &br#"{"panel": {"anchor": "top_left", "left": 20, "top": 30, "size": [200, 100]},
                "low": {"extends": "$panel", "top": 500}, "shift": {"left": 80}}"#[..],
            0,
        ))
        .unwrap();
    fragment(
        &mut ui,
        "panel",
        r#"{"params": {"id": null}, "root": {"box": {"id": "{id}", "style": "$panel"}}}"#,
    );
    let hud = load(
        &mut ui,
        r#"{"box": {"style": {"size": ["100%", "100%"]}, "children": [
            {"fragment": "panel", "args": {"id": "wide"}, "style": {"size": [400, 100]}},
            {"fragment": "panel", "args": {"id": "low"},
                "style": {"extends": "$low", "left": 60}},
            {"fragment": "panel", "args": {"id": "shifted"}, "style": "$shift"}
        ]}}"#,
    )
    .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);
    let wide = rect(&ui, hud, "wide").unwrap();
    assert_eq!(
        (wide.min, wide.size),
        (Vec2::new(20.0, 30.0), Vec2::new(400.0, 100.0))
    );
    // An override that extends a variation takes the variation's fields over the fragment's.
    let low = rect(&ui, hud, "low").unwrap();
    assert_eq!(
        (low.min, low.size),
        (Vec2::new(60.0, 500.0), Vec2::new(200.0, 100.0))
    );
    // An override that is a token naming an object merges like that object: the root's
    // top and size stay.
    let shifted = rect(&ui, hud, "shifted").unwrap();
    assert_eq!(
        (shifted.min, shifted.size),
        (Vec2::new(80.0, 30.0), Vec2::new(200.0, 100.0))
    );
}

#[test]
fn a_bad_fragment_instance_fails_to_load_naming_the_file_and_the_node() {
    let card = r#"{"params": {"slot": null}, "root": {"box": {"id": "card_{slot}"}}}"#;
    let cases = [
        // A missing argument and an unknown one are the caller's mistakes.
        (
            card,
            r#"{"fragment": "card"}"#,
            &[
                "at /root/box/children/0",
                "fragment card needs argument slot",
            ][..],
        ),
        (
            card,
            r#"{"fragment": "card", "args": {"slot": 1, "colour": 2}}"#,
            &[
                "at /root/box/children/0",
                "fragment card has no parameter colour",
            ],
        ),
        (
            r#"{"root": {"box": {}}}"#,
            r#"{"fragment": "card", "args": {"slot": 1}}"#,
            &[
                "at /root/box/children/0",
                "fragment card has no parameter slot",
            ],
        ),
        (
            card,
            r#"{"fragment": "card", "args": {"slot": 1}, "children": []}"#,
            &["cannot override children"],
        ),
        // A placeholder the fragment cannot fill is the fragment's mistake.
        (
            r#"{"params": {"slot": null}, "root": {"box": {"children": [
                {"text": {"text": "{slott}"}}]}}}"#,
            r#"{"fragment": "card", "args": {"slot": 1}}"#,
            &[
                "in fragments/card.json at /root/box/children/0 (card)",
                "unresolved placeholder {slott}",
            ],
        ),
        (
            r#"{"params": {"slot": null}, "root": {"box": {"children": [
                {"fragment": "card", "args": {"slot": "{slot}"}}]}}}"#,
            r#"{"fragment": "card", "args": {"slot": 1}}"#,
            &["fragment card includes itself"],
        ),
    ];
    for (definition, reference, expected) in cases {
        let mut ui = Ui::default();
        fragment(&mut ui, "card", definition);
        let error = load(
            &mut ui,
            &format!(r#"{{"box": {{"children": [{reference}]}}}}"#),
        )
        .unwrap_err();
        assert!(error.starts_with("screens/hud.json: "), "{error}");
        for part in expected {
            assert!(error.contains(part), "{reference}: {error}");
        }
    }
    // Through another fragment too: a places b, which places a.
    let mut ui = Ui::default();
    fragment(
        &mut ui,
        "a",
        r#"{"root": {"box": {"children": [{"fragment": "b"}]}}}"#,
    );
    fragment(
        &mut ui,
        "b",
        r#"{"root": {"box": {"children": [{"fragment": "a"}]}}}"#,
    );
    let error = load(&mut ui, r#"{"fragment": "a"}"#).unwrap_err();
    assert!(
        error.contains(
            "in fragments/b.json at /root/box/children/0 (a > b): fragment a includes itself"
        ),
        "{error}"
    );
}

#[test]
fn a_for_block_stamps_its_nodes_by_a_literal_or_a_game_count_with_the_index_filled() {
    let mut ui = Ui::default();
    ui.screen_assets().set_count("slots", 3);
    ui.screen_assets().set_count("first_mark", 5);
    fragment(
        &mut ui,
        "cell",
        r#"{"params": {"name": null}, "root": {"box": {"id": "{name}", "style": {"size": [10, 10]}}}}"#,
    );
    // A parameter can drive a count, so a fragment can be told how many pips to draw.
    fragment(
        &mut ui,
        "pips",
        r#"{"params": {"n": null}, "root": {"box": {"style": {"flex": "row"}, "children": [
            {"for": {"index": "p", "count": "{n}", "nodes": [
                {"box": {"id": "pip_{p}", "style": {"size": [5, 5]}}}]}}]}}}"#,
    );
    let hud = load(
        &mut ui,
        r#"{"box": {"children": [
            {"box": {"style": {"flex": "row"}, "children": [
                {"for": {"index": "i", "count": "slots", "nodes": [
                    {"button": {"id": "slot_{i}", "on": {"activate": "pick_{i+1}"},
                        "style": {"size": [50, 50], "padding": 1}}}]}}]}},
            {"box": {"style": {"flex": "row"}, "children": [
                {"for": {"count": 2, "from": "first_mark", "nodes": [
                    {"box": {"id": "mark_{i}", "style": {"size": [20, 20]}}},
                    {"box": {"id": "gap_{i}", "style": {"size": [1, 20]}}}]}}]}},
            {"for": {"count": 1, "nodes": [
                {"text": {"id": "{i+7}", "text": "{i+1}", "on": {"activate": "{i}"}}}]}},
            {"for": {"index": "row", "count": 2, "nodes": [
                {"box": {"style": {"flex": "row"}, "children": [
                    {"for": {"index": "col", "count": 2, "nodes": [
                        {"fragment": "cell", "args": {"name": "cell_{row}_{col}"}}]}}]}}]}},
            {"fragment": "pips", "args": {"n": 4}}
        ]}}"#,
    )
    .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);

    let x = |name: &str| rect(&ui, hud, name).unwrap().min.x;
    assert_eq!([x("slot_0"), x("slot_1"), x("slot_2")], [0.0, 50.0, 100.0]);
    assert!(ui.node(hud, "slot_3").is_none());
    // Two nodes a pass, in order, counting from the game's count, 5.
    assert_eq!(
        [x("mark_5"), x("gap_5"), x("mark_6"), x("gap_6")],
        [0.0, 20.0, 21.0, 41.0]
    );
    assert!(ui.node(hud, "mark_4").is_none() && ui.node(hud, "mark_7").is_none());
    let y = |name: &str| rect(&ui, hud, name).unwrap().min;
    assert_eq!(y("cell_0_1") - y("cell_0_0"), Vec2::new(10.0, 0.0));
    assert_eq!(y("cell_1_0") - y("cell_0_0"), Vec2::new(0.0, 10.0));
    assert!(ui.node(hud, "pip_3").is_some() && ui.node(hud, "pip_4").is_none());
    // A placeholder alone in a property that takes text gives its number as text.
    assert!(ui.node(hud, "7").is_some());
    assert_eq!(press(&mut ui, hud, "slot_2"), ["pick_3"]);

    // Each stamped node knows the template it came from and the indices that made it.
    let origin = ui.node_origin(ui.node(hud, "slot_2").unwrap()).unwrap();
    assert_eq!(
        (origin.file, origin.pointer, origin.via),
        (
            "screens/hud.json",
            "/root/box/children/0/box/children/0/for/nodes/0",
            "i=2"
        )
    );
    let origin = ui.node_origin(ui.node(hud, "cell_1_0").unwrap()).unwrap();
    assert_eq!(
        (origin.file, origin.pointer, origin.via),
        ("fragments/cell.json", "/root", "row=1 > col=0 > cell")
    );
    let origin = ui.node_origin(ui.node(hud, "slot_0").unwrap()).unwrap();
    assert_eq!(origin.via, "i=0");
}

#[test]
fn a_bad_for_block_fails_to_load_naming_the_node() {
    let mut ui = Ui::default();
    ui.screen_assets().set_count("big", 5000);
    fragment(
        &mut ui,
        "two",
        r#"{"root": {"for": {"count": 2, "nodes": [{"box": {}}]}}}"#,
    );
    for (node, expected) in [
        (
            r#"{"for": {"count": "slots", "nodes": [{"box": {}}]}}"#,
            "unknown count slots",
        ),
        (
            r#"{"for": {"count": -1, "nodes": []}}"#,
            "count must be from 0",
        ),
        (
            r#"{"for": {"count": "big", "nodes": []}}"#,
            "count must be from 0",
        ),
        (
            r#"{"for": {"index": "a b", "count": 1, "nodes": []}}"#,
            "is not a placeholder name",
        ),
        (
            r#"{"for": {"count": 1, "nodes": [{"box": {"id": "{j}"}}]}}"#,
            "in screens/hud.json at /root/box/children/0/for/nodes/0 (i=0): unresolved placeholder {j}",
        ),
        (
            r#"{"for": {"count": 1, "node": {"box": {}}}}"#,
            "unknown field `node`",
        ),
        (
            r#"{"fragment": "two", "style": {"size": [1, 1]}}"#,
            "this fragment's root is a for block",
        ),
    ] {
        let error = load(&mut ui, &format!(r#"{{"box": {{"children": [{node}]}}}}"#)).unwrap_err();
        assert!(error.contains(expected), "{node}: {error}");
    }
    // A list item and a screen root are one node each.
    let error = load(&mut ui, r#"{"for": {"count": 2, "nodes": [{"box": {}}]}}"#).unwrap_err();
    assert!(
        error.contains("at /root: one node must stand here, and this expands to 2"),
        "{error}"
    );
}

#[test]
fn a_screen_that_expands_too_far_fails_to_load_at_once() {
    let mut ui = Ui::default();
    fragment(
        &mut ui,
        "nothing",
        r#"{"root": {"for": {"count": 4096, "nodes": []}}}"#,
    );
    let nest = |inner: &str| {
        format!(
            r#"{{"for": {{"count": 4096, "nodes": [{{"for": {{"count": 4096, "nodes": [{inner}]}}}}]}}}}"#
        )
    };
    fragment(
        &mut ui,
        "empty",
        r#"{"root": {"for": {"count": 0, "nodes": []}}}"#,
    );
    // A thousand blocks that make no passes, in each of 15 x 4096 passes: under the budget if
    // they cost nothing, and minutes of loading.
    let empties = |empty: &str| {
        let empties = vec![empty; 1000].join(", ");
        format!(
            r#"{{"for": {{"count": 15, "nodes": [{{"for": {{"count": 4096, "nodes": [{empties}]}}}}]}}}}"#
        )
    };
    // Blocks that make no nodes still spend passes, and one that makes none spends one:
    // 4096 cubed of them would hang the load.
    for node in [
        empties(r#"{"for": {"count": 0, "nodes": []}}"#),
        empties(r#"{"fragment": "empty"}"#),
        nest(r#"{"for": {"count": 4096, "nodes": []}}"#),
        nest(r#"{"for": {"count": 0, "nodes": [{"box": {}}]}}"#),
        nest(r#"{"fragment": "nothing"}"#),
    ] {
        let error = load(&mut ui, &format!(r#"{{"box": {{"children": [{node}]}}}}"#)).unwrap_err();
        // The error names the block that ran over and the pass that reached it.
        assert!(
            error.contains(" (i=")
                && error.contains("the screen's for blocks make more than 65536 passes"),
            "{node}: {error}"
        );
    }
    // Within the pass budget, the node cap still holds: 4096 passes of 17 boxes.
    let boxes = vec![r#"{"box": {}}"#; 17].join(", ");
    let node = format!(r#"{{"for": {{"count": 4096, "nodes": [{boxes}]}}}}"#);
    let error = load(&mut ui, &format!(r#"{{"box": {{"children": [{node}]}}}}"#)).unwrap_err();
    assert!(
        error.contains("a screen may have at most 65536 nodes"),
        "{error}"
    );
}

#[test]
fn a_screen_tree_is_a_root_and_at_most_64_levels_below_it() {
    let mut ui = Ui::default();
    // One file parses at most 128 nested JSON values, so the depth comes from a chain of
    // fragments: 31 instances, their 31 root boxes and the last one's child, 63 levels.
    for k in 0..31 {
        let next = if k < 30 {
            format!(r#"{{"fragment": "level{}"}}"#, k + 1)
        } else {
            r#"{"box": {}}"#.to_owned()
        };
        fragment(
            &mut ui,
            &format!("level{k}"),
            &format!(r#"{{"root": {{"box": {{"children": [{next}]}}}}}}"#),
        );
    }
    let chain = r#"{"fragment": "level0"}"#;
    // The screen's root box makes 64 levels and one more box 65, which has always loaded.
    let boxed = |inner: &str| format!(r#"{{"box": {{"children": [{inner}]}}}}"#);
    load(&mut ui, &boxed(chain)).unwrap();
    load(&mut ui, &boxed(&boxed(chain))).unwrap();
    let error = load(&mut ui, &boxed(&boxed(&boxed(chain)))).unwrap_err();
    assert!(error.contains("UI tree exceeds 64 levels"), "{error}");
}

/// Desk, phone held tall and phone held wide, as one game draws the line.
const CLASSES: &str = r#""size_classes": [
    {"name": "desk", "min_width": 600, "min_height": 600},
    {"name": "tall", "max_aspect": 1.0},
    {"name": "wide"}
]"#;

fn font() -> DataPath {
    DataPath::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
    )
}

/// A rect in layout units, so sizes read the same at every window size.
fn units(ui: &Ui, screen: ScreenId, name: &str) -> Option<(Vec2, Vec2)> {
    let scale = ui.layout_scale();
    rect(ui, screen, name).map(|r| (r.min / scale, (r.size / scale).round()))
}

#[test]
fn a_screen_takes_the_first_size_class_that_holds_and_follows_the_window() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let flag = ui.model().declare("flag", Kind::Bool);
    let doc = format!(
        r#"{{"screen": "hud", "layer": "hud", {CLASSES}, "root": {{"box": {{"children": [
        {{"box": {{"id": "panel",
            "style": {{"anchor": "top_left", "left": 10, "top": 10, "size": [400, 100]}},
            "size_classes": {{
                "tall": {{"style": {{"size": [200, 300]}}}},
                "wide": {{"style": {{"left": null, "anchor": "top_right", "right": 10}}}}}}}}}},
        {{"box": {{"id": "desk_only", "style": {{"size": [5, 5]}},
            "size_classes": {{"tall": {{"visible": false}}, "wide": {{"visible": false}}}}}}}},
        {{"box": {{"id": "phone_only", "visible": false, "style": {{"size": [5, 5]}},
            "size_classes": {{"tall": {{"visible": "flag"}}, "wide": {{"visible": true}}}}}}}},
        {{"text": {{"id": "title", "text": "Title", "style": {{"font_size": 30}},
            "size_classes": {{"tall": {{"style": {{"font_size": 60}}}}}}}}}},
        {{"box": {{"visible": false, "size_classes": {{"wide": {{"visible": true}}}},
            "children": [{{"box": {{"id": "rows", "style": {{"size": [30, 30]}}}}}}]}}}},
        {{"box": {{"size_classes": {{"wide": {{"visible": false}}}},
            "children": [{{"box": {{"id": "rows", "style": {{"size": [20, 20]}}}}}}]}}}}
    ]}}}}}}"#
    );
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            doc.into_bytes(),
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.model().set_bool(flag, true);
    // `rows` sits in a different box when wide: it is written twice, and its id finds the
    // copy that is shown.
    let rows = |ui: &Ui| units(ui, hud, "rows").map(|(_, size)| size.x);

    // Windows here keep the layout scale at 1, so rects read in whole units. A desk window:
    // every node wears its own look.
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("desk"));
    let desk_title = units(&ui, hud, "title").unwrap().1;
    let desk = |ui: &Ui| {
        assert_eq!(
            units(ui, hud, "panel"),
            Some((Vec2::new(10.0, 10.0), Vec2::new(400.0, 100.0)))
        );
        assert!(units(ui, hud, "desk_only").is_some());
        assert!(units(ui, hud, "phone_only").is_none());
        assert_eq!(units(ui, hud, "title").unwrap().1, desk_title);
        assert_eq!(rows(ui), Some(20.0));
    };
    desk(&ui);

    // At a phone's pixel ratio this window is 512 by 576 points: tall.
    ui.set_scale_factor(5.0);
    ui.layout([2560, 2880]);
    assert_eq!(ui.size_class(hud), Some("tall"));
    assert_eq!(
        units(&ui, hud, "panel"),
        Some((Vec2::new(10.0, 10.0), Vec2::new(200.0, 300.0)))
    );
    assert!(units(&ui, hud, "desk_only").is_none());
    assert!(units(&ui, hud, "phone_only").is_some());
    let tall_title = units(&ui, hud, "title").unwrap().1;
    assert!(
        tall_title.y > desk_title.y * 1.5,
        "{tall_title} {desk_title}"
    );
    // A class's `visible` can be a binding, read every frame like any other.
    ui.model().set_bool(flag, false);
    ui.layout([2560, 2880]);
    assert!(units(&ui, hud, "phone_only").is_none());

    // Turned: 512 by 288 points, wide. The panel drops its left inset for the right edge.
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("wide"));
    let width = 2560.0 / ui.layout_scale();
    let (min, size) = units(&ui, hud, "panel").unwrap();
    assert_eq!(size, Vec2::new(400.0, 100.0));
    assert!(
        (min.x + size.x - (width - 10.0)).abs() < 0.01,
        "{min} {width}"
    );
    assert!(units(&ui, hud, "phone_only").is_some());
    assert_eq!(units(&ui, hud, "title").unwrap().1, desk_title);
    assert_eq!(rows(&ui), Some(30.0));

    // Back on the desk, every node is as it was.
    ui.set_scale_factor(1.0);
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("desk"));
    desk(&ui);
}

/// The size in layout units of the copy `node` names, while it is laid out.
fn width(ui: &Ui, node: amper_ui::NodeRef) -> Option<f32> {
    ui.node_rect(node)
        .map(|rect| (rect.size / ui.layout_scale()).round().x)
}

#[test]
fn without_size_classes_a_shared_id_names_the_first_node_whatever_hides_it() {
    let mut ui = Ui::default();
    let flag = ui.model().declare("flag", Kind::Bool);
    let rows = ui.model().declare("rows", Kind::List);
    ui.declare_item_field("rows", "shown", Kind::Bool);
    let hud = load(
        &mut ui,
        r#"{"box": {"children": [
            {"box": {"id": "label", "visible": "flag", "style": {"size": [5, 5]}}},
            {"box": {"id": "label", "style": {"size": [6, 6]}}},
            {"repeat": {"list": "rows", "item":
                {"box": {"id": "row", "visible": "shown", "style": {"size": [7, 7]}}}}}
        ]}}"#,
    )
    .unwrap();
    ui.push(hud);
    ui.model().set_len(rows, 2);
    let shown = ui.model().item(rows, 0).declare("shown", Kind::Bool);
    ui.model().item(rows, 0).set_bool(shown, false);
    let shown = ui.model().item(rows, 1).declare("shown", Kind::Bool);
    ui.model().item(rows, 1).set_bool(shown, true);
    ui.model().set_bool(flag, false);
    ui.layout([2560, 1440]);
    // The first in order, as before size classes: hidden by its binding, and still the one.
    let label = ui.node(hud, "label").unwrap();
    assert_eq!(width(&ui, label), None);
    let row = ui.node(hud, "row").unwrap();
    assert_eq!(width(&ui, row), None);
    ui.model().set_bool(flag, true);
    ui.layout([2560, 1440]);
    assert_eq!(ui.node(hud, "label"), Some(label));
    assert_eq!(width(&ui, label), Some(5.0));
}

#[test]
fn a_shared_id_names_the_copy_the_size_class_shows_from_the_moment_of_push() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let flag = ui.model().declare("flag", Kind::Bool);
    ui.model().set_bool(flag, false);
    let doc = format!(
        r#"{{"screen": "hud", "layer": "hud", {CLASSES}, "default_focus": "ok",
        "root": {{"box": {{"children": [
        {{"box": {{"visible": false, "size_classes": {{"wide": {{"visible": true}}}}, "children": [
            {{"button": {{"id": "ok", "text": "Wide", "on": {{"activate": "wide_ok"}}}}}},
            {{"box": {{"id": "rows", "style": {{"size": [30, 30]}}}}}}]}}}},
        {{"box": {{"size_classes": {{"wide": {{"visible": false}}}}, "children": [
            {{"button": {{"id": "ok", "text": "Desk", "on": {{"activate": "desk_ok"}}}}}},
            {{"box": {{"id": "rows", "style": {{"size": [20, 20]}}}}}}]}}}},
        {{"box": {{"id": "label", "visible": "flag", "style": {{"size": [5, 5]}}}}}},
        {{"box": {{"id": "label", "style": {{"size": [6, 6]}}}}}}
    ]}}}}}}"#
    );
    let accept = |ui: &mut Ui| {
        ui.clear_actions();
        assert!(ui.input(UiInput::Accept));
        ui.actions()
            .iter()
            .map(|action| ui.action_name(action.name).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let load = |ui: &mut Ui| {
        ui.load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            doc.clone().into_bytes(),
            0,
        ))
        .unwrap()
    };
    ui.set_scale_factor(1.0);
    ui.set_viewport([2560, 1440]);
    let hud = load(&mut ui);
    ui.push(hud);
    // Before the first layout the lookup already follows the class the window gives.
    let desk_rows = ui.node(hud, "rows").unwrap();
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("desk"));
    assert_eq!(ui.node(hud, "rows"), Some(desk_rows));
    assert_eq!(width(&ui, desk_rows), Some(20.0));
    // Only the class decides: a copy its binding hides is still the one named.
    let label = ui.node(hud, "label").unwrap();
    assert_eq!(width(&ui, label), None);
    // The screen opens with focus on the copy its class shows.
    assert_eq!(accept(&mut ui), ["desk_ok"]);

    // Wide: the class hides the focused copy and shows the other, so focus moves to it. A
    // reference taken earlier still names the desk copy; asking again gives the wide one.
    ui.set_scale_factor(5.0);
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("wide"));
    assert_eq!(accept(&mut ui), ["wide_ok"]);
    assert_eq!(width(&ui, desk_rows), None);
    let wide_rows = ui.node(hud, "rows").unwrap();
    assert_eq!(width(&ui, wide_rows), Some(30.0));

    // Loaded and pushed before the window size is known, as in a game's init: no class yet, so
    // the lookup goes by the nodes' own looks, and the first layout moves focus as a switch.
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.model().declare("flag", Kind::Bool);
    let hud = load(&mut ui);
    ui.push(hud);
    let early = ui.node(hud, "rows").unwrap();
    ui.set_scale_factor(5.0);
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("wide"));
    assert_eq!(width(&ui, early), None);
    let late = ui.node(hud, "rows").unwrap();
    assert_eq!(width(&ui, late), Some(30.0));
    assert_eq!(accept(&mut ui), ["wide_ok"]);
}

#[test]
fn size_classes_come_from_a_theme_token_and_reach_fragment_nodes() {
    let mut ui = Ui::default();
    ui.screen_assets()
        .load_theme(&DataPath::from_bytes(
            "theme.json",
            format!("{{{CLASSES}}}").into_bytes(),
            0,
        ))
        .unwrap();
    fragment(
        &mut ui,
        "card",
        r#"{"params": {"slot": null}, "root": {"box": {"id": "card_{slot}",
            "style": {"size": [100, 100]},
            "size_classes": {"tall": {"style": {"size": [50, 50]}}}}}}"#,
    );
    let doc = r#"{"screen": "hud", "layer": "hud", "size_classes": "$size_classes",
        "root": {"box": {"children": [
            {"fragment": "card", "args": {"slot": 0}},
            {"fragment": "card", "args": {"slot": 1},
             "size_classes": {"tall": {"style": {"size": [70, 70]}}}}]}}}"#;
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            doc.as_bytes().to_vec(),
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.set_scale_factor(3.0);
    ui.layout([1170, 2532]);
    assert_eq!(units(&ui, hud, "card_0").unwrap().1, Vec2::new(50.0, 50.0));
    assert_eq!(units(&ui, hud, "card_1").unwrap().1, Vec2::new(70.0, 70.0));
    ui.set_scale_factor(1.0);
    ui.layout([1920, 1080]);
    assert_eq!(
        units(&ui, hud, "card_1").unwrap().1,
        Vec2::new(100.0, 100.0)
    );
}

#[test]
fn bad_size_classes_fail_to_load() {
    for (classes, node, expected) in [
        (
            CLASSES,
            r#""size_classes": {"phone": {"visible": false}}"#,
            "unknown size class phone",
        ),
        (
            CLASSES,
            r#""size_classes": {"tall": {"hidden": true}}"#,
            "unknown field `hidden`",
        ),
        (
            CLASSES,
            r#""size_classes": {"tall": {"style": {"size": [-1, 4]}}}"#,
            "size_classes tall: ",
        ),
        (
            r#""size_classes": [{"name": "a"}, {"name": "a"}]"#,
            "",
            "size class a is named twice",
        ),
        (
            r#""size_classes": [{"name": "a", "min_width": 600, "max_width": 300}]"#,
            "",
            "width bounds must be finite, nonnegative and in order",
        ),
        (
            r#""size_classes": [{"name": "a", "dpi": 2}]"#,
            "",
            "unknown field `dpi`",
        ),
    ] {
        let comma = if node.is_empty() { "" } else { "," };
        let doc = format!(
            r#"{{"screen": "hud", "layer": "hud", {classes},
                "root": {{"box": {{"children": [{{"box": {{"id": "x"{comma} {node}}}}}]}}}}}}"#
        );
        let error = Ui::default()
            .load_screen(&DataPath::from_bytes(
                "screens/hud.json",
                doc.into_bytes(),
                0,
            ))
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{classes} {node}: {error}");
    }
}

#[test]
fn theme_tokens_that_name_themselves_fail_to_load_naming_the_cycle() {
    let ten = |token: &str| vec![format!("\"{token}\""); 10].join(", ");
    // Eleven levels of ten names each, every path inside the 24-level limit: about 10^11
    // steps without a bound on how often tokens expand.
    let chain = (0..11)
        .map(|k| {
            format!(
                r#""t{k}": {{"extends": [{}]}}"#,
                ten(&format!("$t{}", k + 1))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    for (theme, expected) in [
        (
            format!(r#"{{"a": {{"extends": [{}]}}}}"#, ten("$a")),
            "theme tokens form a cycle: $a -> $a".to_owned(),
        ),
        (
            format!(
                r#"{{"x": {{"extends": [{}]}}, "y": {{"extends": [{}], "size": [1, 1]}}}}"#,
                ten("$y"),
                ten("$x")
            ),
            "theme tokens form a cycle: $y -> $x -> $y".to_owned(),
        ),
        (
            format!(r#"{{"loop": [{}]}}"#, ten("$loop")),
            "theme tokens form a cycle: $loop -> $loop".to_owned(),
        ),
        // No cycle, only fan-out.
        (
            format!(r#"{{{chain}, "t11": {{"gap": 1}}}}"#),
            "theme tokens expand more than 65536 times".to_owned(),
        ),
    ] {
        let mut ui = Ui::default();
        ui.screen_assets()
            .load_theme(&DataPath::from_bytes(
                "theme.json",
                theme.clone().into_bytes(),
                0,
            ))
            .unwrap();
        // The whole theme resolves at every load, so an unused token still stops it.
        let error = load(&mut ui, r#"{"box": {}}"#).unwrap_err();
        assert!(error.contains(&expected), "{theme}: {error}");
    }
}

#[test]
fn a_panel_hidden_across_a_size_class_switch_comes_back_with_its_bound_layout() {
    let mut ui = Ui::default();
    let panel = ui.model().declare("panel", Kind::Bool);
    let x = ui.model().declare("dot_x", Kind::Float);
    let w = ui.model().declare("dot_w", Kind::Float);
    let rows = ui.model().declare("rows", Kind::List);
    let doc = format!(
        r#"{{"screen": "hud", "layer": "hud", {CLASSES}, "root": {{"box": {{"children": [
        {{"box": {{"id": "marker", "style": {{"size": [10, 10]}},
            "size_classes": {{"wide": {{"style": {{"size": [20, 20]}}}}}}}}}},
        {{"box": {{"id": "panel", "visible": "panel",
            "style": {{"anchor": "top_left", "left": 0, "top": 0, "size": [400, 400]}},
            "children": [
            {{"box": {{"id": "dot", "position_bind": {{"x": "dot_x", "width": "dot_w"}},
                "style": {{"size": [10, 10]}}}}}},
            {{"list": {{"id": "rows", "bind": "rows", "row_height": 40, "item": {{"box": {{}}}}}}}}
        ]}}}}
    ]}}}}}}"#
    );
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            doc.into_bytes(),
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.model().set_bool(panel, true);
    ui.model().set_f32(x, 100.0);
    ui.model().set_f32(w, 50.0);
    ui.model().set_len(rows, 3);
    // The bound place and width, and the list's height from its rows (3 of 40).
    let bound = |ui: &Ui| {
        (
            rect(ui, hud, "dot").map(|r| (r.min.x, r.size.x)),
            units(ui, hud, "rows").map(|(_, size)| size.y),
        )
    };
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("desk"));
    assert_eq!(bound(&ui), (Some((100.0, 50.0)), Some(120.0)));

    // Hidden by its binding while the window turns wide, then shown again.
    ui.model().set_bool(panel, false);
    ui.layout([2560, 1440]);
    ui.set_scale_factor(5.0);
    ui.layout([2560, 1440]);
    assert_eq!(ui.size_class(hud), Some("wide"));
    ui.model().set_bool(panel, true);
    ui.layout([2560, 1440]);
    assert_eq!(bound(&ui), (Some((100.0, 50.0)), Some(120.0)));
}

#[test]
fn a_minimized_window_keeps_the_size_class_the_screen_wears() {
    let mut ui = Ui::default();
    let doc = format!(
        r#"{{"screen": "hud", "layer": "hud", {CLASSES}, "root": {{"box": {{"children": [
        {{"box": {{"id": "rows", "style": {{"size": [20, 20]}},
            "size_classes": {{"tall": {{"visible": false}}}}}}}},
        {{"box": {{"id": "rows", "visible": false, "style": {{"size": [30, 30]}},
            "size_classes": {{"tall": {{"visible": true}}}}}}}}
    ]}}}}}}"#
    );
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            doc.into_bytes(),
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.set_scale_factor(5.0);
    ui.layout([2560, 2880]);
    assert_eq!(ui.size_class(hud), Some("tall"));
    let tall_rows = ui.node(hud, "rows").unwrap();
    assert_eq!(width(&ui, tall_rows), Some(30.0));
    // A 0 by 0 window fits the last class here, so without the rule it would turn wide.
    ui.layout([0, 0]);
    assert_eq!(ui.size_class(hud), Some("tall"));
    assert_eq!(ui.node(hud, "rows"), Some(tall_rows));
    ui.layout([2560, 2880]);
    assert_eq!(width(&ui, tall_rows), Some(30.0));
}

#[test]
fn a_panel_hidden_across_a_resize_comes_back_with_its_bound_layout() {
    let mut ui = Ui::default();
    let panel = ui.model().declare("panel", Kind::Bool);
    let w = ui.model().declare("dot_w", Kind::Float);
    let rows = ui.model().declare("rows", Kind::List);
    let hud = load(
        &mut ui,
        r#"{"box": {"children": [
            {"box": {"id": "panel", "visible": "panel",
                "style": {"anchor": "top_left", "left": 0, "top": 0, "size": ["100%", "100%"]},
                "children": [
                {"box": {"id": "dot", "position_bind": {"width": "dot_w"}, "style": {"size": [10, 10]}}},
                {"list": {"id": "rows", "bind": "rows", "row_height": 40,
                    "style": {"max_size": ["auto", "50%"]}, "item": {"box": {}}}}
            ]}}
        ]}}"#,
    )
    .unwrap();
    ui.push(hud);
    ui.model().set_bool(panel, true);
    // 50 physical pixels wide, and thirty rows of 40 units up to half the window's height.
    ui.model().set_f32(w, 50.0);
    ui.model().set_len(rows, 30);
    let bound = |ui: &Ui| {
        (
            rect(ui, hud, "dot").map(|r| r.size.x),
            units(ui, hud, "rows").map(|(_, size)| size.y),
        )
    };
    ui.layout([2560, 1440]);
    assert_eq!(ui.layout_scale(), 1.0);
    assert_eq!(bound(&ui), (Some(50.0), Some(720.0)));

    // Hidden while the window narrows (half the layout scale, so twice the units tall), then
    // shown: the width is still 50 pixels and the list may now be 1200 units of its 1440.
    ui.model().set_bool(panel, false);
    ui.layout([2560, 1440]);
    ui.layout([1280, 1440]);
    assert_eq!(ui.layout_scale(), 0.5);
    ui.model().set_bool(panel, true);
    ui.layout([1280, 1440]);
    assert_eq!(bound(&ui), (Some(50.0), Some(1200.0)));

    // A whole screen off the stack while the window changes back, then pushed again.
    ui.pop(LayerName::Hud);
    ui.layout([2560, 1440]);
    ui.push(hud);
    ui.layout([2560, 1440]);
    assert_eq!(bound(&ui), (Some(50.0), Some(720.0)));
}
