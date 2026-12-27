use amper_client_core::DataPath;
use amper_ui::{Direction, ImeEdit, Kind, Ui, UiInput};
use glam::Vec2;

fn screen(doc: &'static str) -> DataPath {
    DataPath::from_bytes("fixture.json", doc.as_bytes(), 0)
}

#[test]
fn a_pointer_press_keeps_its_capture_when_dragged_off_the_button() {
    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"style":{"size":["100%","100%"]},"children":[
            {"button":{"id":"aim", "style":{"size":[100, 40]}}},
            {"box":{"id":"blocker", "interactive":true,
                "style":{"anchor":"top_right", "size":[100, 40]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([1280, 800]);
    let button = ui.node(hud, "aim").unwrap();
    let over = ui.node_rect(button).unwrap().center();
    let empty = Vec2::new(640.0, 400.0);
    let blocker = ui.node(hud, "blocker").unwrap();
    let blocked = ui.node_rect(blocker).unwrap().center();

    assert_eq!(ui.hit(over), Some(button));
    assert!(ui.captures_pointer(over));
    assert_eq!(ui.hit(blocked), Some(blocker));
    assert!(ui.captures_pointer(blocked));
    assert_eq!(ui.hit(empty), None);
    assert!(!ui.captures_pointer(empty));

    ui.input(UiInput::Pointer(over));
    assert!(!ui.pointer_captured());
    assert!(ui.input(UiInput::Press));
    assert!(ui.pointer_captured());
    ui.input(UiInput::Pointer(empty));
    assert!(ui.pointer_captured());
    assert!(ui.input(UiInput::Release));
    assert!(!ui.pointer_captured());

    assert!(!ui.input(UiInput::Press));
    ui.input(UiInput::Pointer(over));
    assert!(!ui.pointer_captured());
    ui.input(UiInput::Release);
}

#[test]
fn a_reordered_enabled_row_emits_its_current_index_and_viewport_pointer() {
    let mut ui = Ui::default();
    let list = ui.model().declare("hud.list", Kind::List);
    ui.declare_item_field("hud.list", "available", Kind::Bool);
    ui.model().set_len(list, 2);
    for i in 0..2 {
        let mut row = ui.model().item(list, i);
        row.set_key((i + 90) as u64);
        let slot = row.declare("available", Kind::Bool);
        row.set_bool(slot, i == 0);
    }
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen": "hud", "layer": "hud",
        "root": {"box": {"children": [
            {"repeat": {"list": "hud.list", "item": {"button": {
                "id": "buy", "enabled": "available", "on": {"activate": "buy"},
                "style": {"size": [120, 44]}
            }}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([1280, 800]);

    let first = ui.node(hud, "buy").unwrap();
    let before = ui.node_rect(first).unwrap();
    let original = ui.model().swap_items(list, 0, 1);
    assert!(original);
    ui.layout([1280, 800]);
    let moved = ui.node_rect(first).unwrap();
    assert!(moved.min.y > before.min.y);

    for (pointer, enabled) in [(before.center(), false), (moved.center(), true)] {
        assert!(ui.input(UiInput::Pointer(pointer)));
        assert!(ui.input(UiInput::Press));
        assert!(ui.input(UiInput::Release));
        assert_eq!(!ui.actions().is_empty(), enabled);
    }
    let action = ui.actions()[0];
    assert_eq!(ui.action_name(action.name), Some("buy"));
    assert_eq!(action.index, Some(1));
    assert_eq!(action.pointer, Some(moved.center()));
    assert!(!ui.input(UiInput::Pointer(Vec2::new(1100.0, 300.0))));
}

#[test]
fn a_declared_row_field_wins_over_a_slot_of_the_same_name() {
    let mut ui = Ui::default();
    let wide = ui.model().declare("wide", Kind::Bool);
    ui.model().set_bool(wide, true);
    let rows = ui.model().declare("rows", Kind::List);
    ui.declare_item_field("rows", "wide", Kind::Bool);
    ui.model().set_len(rows, 2);
    for (i, shown) in [false, true].into_iter().enumerate() {
        let mut row = ui.model().item(rows, i);
        let field = row.declare("wide", Kind::Bool);
        row.set_bool(field, shown);
    }
    let hud = ui
        .load_screen(&screen(
            r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
                {"box":{"visible":"wide","interactive":true,"style":{"size":[100,50]}}},
                {"repeat":{"list":"rows","item":{"box":{"visible":"wide","interactive":true,
                    "style":{"size":[100,50]}}}}}]}}}"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);
    // The slot outside the list, then only the second row.
    assert!(ui.hit(Vec2::new(10., 25.)).is_some());
    assert!(ui.hit(Vec2::new(10., 75.)).is_some());
    assert!(ui.hit(Vec2::new(10., 125.)).is_none());
}

#[test]
fn a_dotted_name_in_a_row_still_reads_the_root_slot() {
    let mut ui = Ui::default();
    let ready = ui.model().declare("hud.ready", Kind::Bool);
    let rows = ui.model().declare("rows", Kind::List);
    ui.declare_item_field("rows", "hud.ready", Kind::Bool);
    ui.model().set_len(rows, 1);
    let hud = ui
        .load_screen(&screen(
            r#"{"screen":"hud","layer":"hud","root":{"repeat":{"list":"rows","item":{
                "box":{"visible":"hud.ready","interactive":true,"style":{"size":[100,50]}}
            }}}}"#,
        ))
        .unwrap();
    ui.push(hud);
    for shown in [true, false] {
        ui.model().set_bool(ready, shown);
        ui.layout([2560, 1440]);
        assert_eq!(ui.hit(Vec2::new(10., 25.)).is_some(), shown);
    }
}

#[test]
fn a_nested_repeat_of_a_root_list_uses_that_lists_declared_fields() {
    let mut ui = Ui::default();
    let online = ui.model().declare("online", Kind::Bool);
    let groups = ui.model().declare("groups", Kind::List);
    let friends = ui.model().declare("friends", Kind::List);
    ui.declare_item_field("friends", "online", Kind::Bool);
    ui.model().set_len(groups, 1);
    ui.model().set_len(friends, 2);
    for (i, shown) in [true, false].into_iter().enumerate() {
        let mut friend = ui.model().item(friends, i);
        let field = friend.declare("online", Kind::Bool);
        friend.set_bool(field, shown);
    }
    let hud = ui
        .load_screen(&screen(
            r#"{"screen":"hud","layer":"hud","root":{"repeat":{"list":"groups","item":{
                "repeat":{"list":"friends","item":{"box":{"visible":"online",
                    "interactive":true,"style":{"size":[100,50]}}}}
            }}}}"#,
        ))
        .unwrap();
    ui.push(hud);
    for global in [false, true] {
        ui.model().set_bool(online, global);
        ui.layout([2560, 1440]);
        assert!(ui.hit(Vec2::new(10., 25.)).is_some());
        assert!(ui.hit(Vec2::new(10., 75.)).is_none());
    }
}

#[test]
fn row_widgets_follow_their_key_between_layout_and_dispatch() {
    use amper_ui::{Draw2d, Model, NodeView, TextRef, UiAction, Widget};

    struct Pick(TextRef);
    impl Widget for Pick {
        fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
            Vec2::new(120., 40.)
        }

        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}

        fn input(&mut self, node: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            matches!(event, UiInput::Accept).then_some(UiAction {
                name: self.0,
                node: node.id,
                index: None,
                pointer: None,
                value: Some(7.),
            })
        }
    }

    let mut ui = Ui::default();
    let pick = ui.intern_action("pick");
    ui.register_widget("pick", Box::new(Pick(pick)));
    let list = ui.model().declare("items", Kind::List);
    let fields = [
        ("on", Kind::Bool),
        ("level", Kind::Float),
        ("mode", Kind::Int),
        ("label", Kind::Text),
    ];
    for (name, kind) in fields {
        ui.declare_item_field("items", name, kind);
    }
    ui.model().set_len(list, 2);
    for i in 0..2 {
        let mut row = ui.model().item(list, i);
        row.set_key(i as u64);
        for (name, kind) in fields {
            row.declare(name, kind);
        }
    }
    let menu = ui.load_screen(&screen(r#"{
        "screen":"rows","layer":"menu","root":{"box":{"children":[
            {"repeat":{"list":"items","item":{"box":{"children":[
                {"button":{"id":"buy","on":{"activate":"buy"},"style":{"size":[120,40]}}},
                {"custom":{"id":"pick","interactive":true,"widget":"pick","style":{"size":[120,40]}}},
                {"toggle":{"id":"on","bind":"on","on":{"change":"on"},"style":{"size":[120,40]}}},
                {"slider":{"id":"level","bind":"level","on":{"change":"level"},"style":{"size":[120,40]}}},
                {"select":{"id":"mode","bind":"mode","options":["a","b"],"on":{"change":"mode"},"style":{"size":[120,40]}}},
                {"text_input":{"id":"label","bind":"label","on":{"change":"label","submit":"save"},"style":{"size":[120,40]}}}
            ]}}}}
        ]}}
    }"#)).unwrap();
    ui.push(menu);
    ui.layout([1920, 1080]);
    let widgets = ["buy", "pick", "on", "level", "mode", "label"];
    let original = widgets.map(|name| ui.node(menu, name).unwrap());
    let dispatch = |ui: &mut Ui, nodes: [amper_ui::NodeRef; 6], expected: Option<usize>| {
        for (name, node) in widgets.into_iter().zip(nodes) {
            ui.focus(node);
            ui.clear_actions();
            match name {
                "level" => {
                    ui.input(UiInput::Move(Direction::Right));
                }
                "label" => {
                    ui.edit(ImeEdit::Commit("x"));
                    ui.input(UiInput::Accept);
                }
                _ => {
                    ui.input(UiInput::Accept);
                }
            }
            if let Some(index) = expected {
                let actions = ui.actions();
                assert_eq!(actions.len(), if name == "label" { 2 } else { 1 }, "{name}");
                for action in actions {
                    assert_eq!((action.node, action.index), (node, Some(index)), "{name}");
                }
                assert_eq!(ui.action_name(actions[0].name), Some(name));
                if name == "label" {
                    assert_eq!(ui.action_name(actions[1].name), Some("save"));
                }
            } else {
                assert!(ui.actions().is_empty(), "{name}");
            }
        }
    };
    let check_row = |ui: &mut Ui, index, changed| {
        let mut row = ui.model().item(list, index);
        let [on, level, mode, label] = fields.map(|(name, kind)| row.declare(name, kind));
        assert_eq!(row.bool(on), Some(changed));
        assert_eq!(row.f32(level), Some(if changed { 0.05 } else { 0. }));
        assert_eq!(row.i64(mode), Some(i64::from(changed)));
        assert_eq!(row.text(label), Some(if changed { "x" } else { "" }));
    };
    assert!(ui.model().swap_items(list, 0, 1));
    dispatch(&mut ui, original, Some(1));
    check_row(&mut ui, 0, false);
    check_row(&mut ui, 1, true);

    ui.model().set_len(list, 1);
    dispatch(&mut ui, original, None);
    check_row(&mut ui, 0, false);

    ui.model().item(list, 0).set_key(42);
    ui.layout([1920, 1080]);
    let recycled = widgets.map(|name| ui.node(menu, name).unwrap());
    for old in original {
        assert!(ui.node_rect(old).is_none());
    }
    dispatch(&mut ui, recycled, Some(0));
    check_row(&mut ui, 0, true);
}

#[test]
fn focus_and_a_press_stay_with_their_row_when_others_join_or_leave() {
    let mut ui = Ui::default();
    let list = ui.model().declare("shop.items", Kind::List);
    let shop = ui
        .load_screen(&screen(
            r#"{
        "screen": "shop", "layer": "menu",
        "root": {"box": {"children": [
            {"repeat": {"list": "shop.items", "item": {"button": {
                "id": "buy", "on": {"activate": "buy"}, "style": {"size": [120, 44]}
            }}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(shop);
    let show = |ui: &mut Ui, keys: &[u64]| {
        ui.model().set_len(list, keys.len());
        for (i, &key) in keys.iter().enumerate() {
            ui.model().item(list, i).set_key(key);
        }
        ui.layout([1280, 800]);
    };
    // The rows a press or Accept bought, by their place in the list now.
    let bought = |ui: &mut Ui| {
        let rows: Vec<_> = ui.actions().iter().map(|action| action.index).collect();
        ui.clear_actions();
        rows
    };
    show(&mut ui, &[1, 2, 3]);
    let first = ui.node_rect(ui.node(shop, "buy").unwrap()).unwrap();
    let place = |row: usize| first.center() + Vec2::Y * first.size.y * row as f32;

    // Row 4 comes as the focused row 2 goes, and takes over its widget but not its focus.
    ui.focus(ui.hit(place(1)).unwrap());
    show(&mut ui, &[1, 4, 3]);
    ui.input(UiInput::Accept);
    assert!(
        bought(&mut ui).is_empty(),
        "Accept bought a row nobody had focused"
    );

    show(&mut ui, &[1, 2, 3]);
    ui.focus(ui.hit(place(1)).unwrap());
    for (keys, now) in [(&[9, 1, 2, 3][..], 2), (&[2, 3][..], 0)] {
        show(&mut ui, keys);
        assert!(ui.input(UiInput::Accept));
        assert_eq!(bought(&mut ui), [Some(now)], "row 2 among {keys:?}");
    }

    // The list moves up under a held pointer: the release lands on another row.
    show(&mut ui, &[1, 2, 3]);
    ui.input(UiInput::Pointer(place(1)));
    assert!(ui.input(UiInput::Press));
    show(&mut ui, &[2, 3]);
    ui.input(UiInput::Release);
    assert!(bought(&mut ui).is_empty(), "a press on row 2 bought row 3");
    ui.input(UiInput::Press);
    ui.input(UiInput::Release);
    assert_eq!(bought(&mut ui), [Some(1)]);
}

#[test]
fn modal_focus_and_composition_commit_use_the_bound_text_slot() {
    let mut ui = Ui::default();
    let text = ui.model().declare("player", Kind::Text);
    ui.model().set_text(text, "A");
    let modal = ui
        .load_screen(&screen(
            r#"{
        "screen": "name", "layer": "modal", "default_focus": "input",
        "root": {"text_input": {"id": "input", "bind": "player",
            "on": {"submit": "save"}}}
    }"#,
        ))
        .unwrap();
    ui.push(modal);
    ui.layout([1920, 1080]);
    assert!(ui.is_editing());
    assert!(ui.input(UiInput::Move(Direction::Right)));
    assert!(ui.edit(ImeEdit::Preedit("京", Some(3))));
    assert_eq!(ui.values().text(text), Some("A"));
    assert!(ui.edit(ImeEdit::Commit("京都")));
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.values().text(text), Some("A京都"));
    assert_eq!(ui.action_name(ui.actions()[0].name), Some("save"));
    assert_eq!(ui.actions()[0].pointer, None);
    assert!(ui.input(UiInput::Back));
    assert!(!ui.is_editing());
}

#[test]
fn gameplay_repeats_stay_out_of_chat_until_each_key_is_released() {
    use amper_ui::{KeyStroke, NativeIme};
    use winit::keyboard::KeyCode;

    let mut ui = Ui::default();
    let mut ime = NativeIme::default();
    let w = KeyStroke::text(KeyCode::KeyW, "w", true);
    let a = KeyStroke::text(KeyCode::KeyA, "a", true);
    for key in [&w, &a] {
        assert!(!ime.key(&mut ui, key, &mut ()));
    }
    let text = ui.model().declare("message", Kind::Text);
    let chat = ui
        .load_screen(&screen(
            r#"{
        "screen":"chat","layer":"modal","default_focus":"input",
        "root":{"text_input":{"id":"input","bind":"message"}}
    }"#,
        ))
        .unwrap();
    ui.push(chat);
    ui.layout([1920, 1080]);
    assert!(ui.is_editing());
    assert!(!ime.key(&mut ui, &w.clone().repeated(), &mut ()));
    assert!(!ime.key(
        &mut ui,
        &KeyStroke::text(KeyCode::KeyW, "w", false),
        &mut ()
    ));
    assert!(ime.key(&mut ui, &w, &mut ()));
    assert!(ime.key(&mut ui, &w.repeated(), &mut ()));
    assert!(!ime.key(&mut ui, &a.repeated(), &mut ()));
    assert_eq!(ui.values().text(text), Some("ww"));
}

#[test]
fn a_failed_cut_preserves_the_selection_and_emits_no_change() {
    use amper_ui::{KeyStroke, NativeIme};
    use winit::keyboard::{KeyCode, NamedKey};

    let mut ui = Ui::default();
    let text = ui.model().declare("player", Kind::Text);
    ui.model().set_text(text, "keep");
    let modal = ui
        .load_screen(&screen(
            r#"{
        "screen":"name","layer":"modal","default_focus":"input",
        "root":{"text_input":{"id":"input","bind":"player","on":{"change":"edit"}}}
    }"#,
        ))
        .unwrap();
    ui.push(modal);
    ui.layout([1920, 1080]);
    assert!(ui.edit(ImeEdit::SelectAll));
    let key = KeyStroke::named(KeyCode::KeyX, NamedKey::Cut, true);
    assert!(NativeIme::default().key(&mut ui, &key, &mut ()));
    assert_eq!(ui.edit_value(), Some(("keep", 0..4)));
    assert_eq!(ui.values().text(text), Some("keep"));
    assert!(ui.actions().is_empty());
}

#[test]
fn long_text_grows_its_slot_instead_of_truncating() {
    let mut ui = Ui::default();
    let model = ui.model();
    let slot = model.declare("tooltip", Kind::Text);
    let long = "ability text ".repeat(30);
    model.set_text(slot, &long);
    assert_eq!(model.text(slot), Some(long.as_str()));
    model.set_fmt(slot, format_args!("{long}{}", 7));
    assert_eq!(model.text(slot).map(str::len), Some(long.len() + 1));
}

#[test]
fn viewport_positions_survive_scale_and_rejected_reload_keeps_the_existing_tree() {
    let mut ui = Ui::default();
    let x = ui.model().declare("x", Kind::Float);
    ui.model().set_f32(x, 584.0);
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"children":[
            {"button":{"id":"card", "position_bind":{"x":"x"}, "style":{"size":[100, 40]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([1280, 800]);
    let node = ui.node(hud, "card").unwrap();
    assert_eq!(ui.node_rect(node).unwrap().min.x, 584.0);
    ui.set_scale(1.4);
    ui.layout([1920, 1080]);
    assert_eq!(ui.node_rect(node).unwrap().min.x, 584.0);
    let invalid = ui.load_screen(&screen(
        r#"{
        "screen":"hud", "layer":"hud",
        "root":{"button":{"enabled":"x"}}
    }"#,
    ));
    assert!(invalid.unwrap_err().to_string().contains("expected [Bool]"));
    assert_eq!(ui.node(hud, "card"), Some(node));
}

#[test]
fn custom_widget_accept_ignores_the_last_pointer_position() {
    use amper_ui::{Draw2d, Model, NodeView, TextRef, UiAction, Widget};

    struct Picker;
    impl Widget for Picker {
        fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
            Vec2::new(120.0, 44.0)
        }

        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}

        fn input(&mut self, node: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            matches!(event, UiInput::Release | UiInput::Accept).then_some(UiAction {
                name: TextRef(0),
                node: node.id,
                index: None,
                pointer: None,
                value: None,
            })
        }
    }

    let mut ui = Ui::default();
    ui.register_widget("picker", Box::new(Picker));
    let id = ui
        .load_screen(&screen(
            r#"{
        "screen":"picker", "layer":"modal", "default_focus":"picker",
        "root":{"custom":{"id":"picker","widget":"picker","interactive":true}}
    }"#,
        ))
        .unwrap();
    ui.push(id);
    ui.layout([1280, 800]);
    let point = ui
        .node_rect(ui.node(id, "picker").unwrap())
        .unwrap()
        .center();
    assert!(ui.input(UiInput::Pointer(point)));
    assert!(ui.input(UiInput::Press));
    assert!(ui.input(UiInput::Release));
    assert_eq!(ui.actions()[0].pointer, Some(point));
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.actions()[1].pointer, None);
}

#[test]
fn a_custom_widget_hears_how_every_press_on_it_ends() {
    use amper_ui::{Draw2d, LayerName, Model, NodeView, UiAction, Widget};
    use std::{cell::RefCell, rc::Rc};

    struct Dial(Rc<RefCell<Vec<UiInput>>>);
    impl Widget for Dial {
        fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
            Vec2::new(120.0, 44.0)
        }

        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}

        fn input(&mut self, _: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            if !matches!(event, UiInput::Pointer(_)) {
                self.0.borrow_mut().push(*event);
            }
            None
        }
    }

    let heard = Rc::new(RefCell::new(Vec::new()));
    let mut ui = Ui::default();
    let shown = ui.model().declare("shown", Kind::Bool);
    ui.model().set_bool(shown, true);
    ui.register_widget("dial", Box::new(Dial(heard.clone())));
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"scroll":{"momentum":true,"style":{"size":[400,200]},"children":[
            {"custom":{"id":"dial","widget":"dial","interactive":true,"visible":"shown","style":{"size":[120,44],"shrink":0}}},
            {"box":{"style":{"size":[120,2000],"shrink":0}}}
        ]}}
    }"#,
        ))
        .unwrap();
    let dialog = ui
        .load_screen(&screen(
            r#"{"screen":"dialog", "layer":"modal", "root":{"box":{}}}"#,
        ))
        .unwrap();
    let mut press = |end: &dyn Fn(&mut Ui, Vec2)| {
        ui.push(hud);
        ui.layout([1280, 800]);
        let at = ui
            .node_rect(ui.node(hud, "dial").unwrap())
            .unwrap()
            .center();
        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);
        end(&mut ui, at);
        ui.input(UiInput::Release);
        ui.pop(LayerName::Modal);
        heard.take()
    };
    let left = [UiInput::Press, UiInput::PointerLeft];
    assert_eq!(press(&|_, _| ()), [UiInput::Press, UiInput::Release]);
    let away = |ui: &mut Ui, at: Vec2| {
        // Sideways, so the list does not take the drag over.
        ui.input(UiInput::Pointer(at + Vec2::new(300.0, 0.0)));
    };
    assert_eq!(press(&away), left, "lifted elsewhere");
    let cancel = |ui: &mut Ui, _: Vec2| {
        ui.input(UiInput::PointerLeft);
    };
    assert_eq!(press(&cancel), left, "cancelled");
    let open = |ui: &mut Ui, _: Vec2| ui.push(dialog);
    assert_eq!(press(&open), left, "a dialog opened");
    let close = |ui: &mut Ui, _: Vec2| ui.pop(LayerName::Hud);
    assert_eq!(press(&close), left, "its screen closed");
    let scroll = |ui: &mut Ui, at: Vec2| {
        ui.input(UiInput::Pointer(at - Vec2::new(0.0, 8.0)));
    };
    assert_eq!(press(&scroll), left, "the list scrolled");
    let hide = |ui: &mut Ui, _: Vec2| {
        ui.model().set_bool(shown, false);
        ui.layout([1280, 800]);
    };
    assert_eq!(press(&hide), left, "the widget is gone");
}

#[test]
fn a_custom_widget_hears_that_its_screen_was_replaced_during_a_press() {
    use amper_ui::{Draw2d, Model, NodeView, UiAction, Widget};
    use std::{cell::RefCell, rc::Rc};

    type Heard = Rc<RefCell<Vec<(&'static str, String, UiInput)>>>;
    struct Knob(&'static str, Heard);
    impl Widget for Knob {
        fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
            Vec2::new(120.0, 44.0)
        }

        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}

        fn input(&mut self, node: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            if !matches!(event, UiInput::Pointer(_)) {
                let heard = (self.0, node.name.to_owned(), *event);
                self.1.borrow_mut().push(heard);
            }
            None
        }
    }

    let [old, new] = ["a", "b"].map(|name| {
        let doc = format!(
            r#"{{"screen":"hud","layer":"hud","root":{{"custom":{{"id":"{name}_node","widget":"{name}","interactive":true}}}}}}"#
        );
        DataPath::from_bytes("fixture.json", doc.into_bytes(), 0)
    });
    for release_before in [false, true] {
        let heard = Heard::default();
        let mut ui = Ui::default();
        ui.register_widget("a", Box::new(Knob("a", heard.clone())));
        ui.register_widget("b", Box::new(Knob("b", heard.clone())));
        let hud = ui.load_screen(&old).unwrap();
        ui.push(hud);
        ui.layout([1280, 800]);
        let at = ui
            .node_rect(ui.node(hud, "a_node").unwrap())
            .unwrap()
            .center();
        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);
        if release_before {
            ui.input(UiInput::Release);
        }
        assert_eq!(ui.load_screen(&new).unwrap(), hud);
        ui.layout([1280, 800]);
        if !release_before {
            ui.input(UiInput::Release);
        }
        let end = if release_before {
            UiInput::Release
        } else {
            UiInput::PointerLeft
        };
        assert_eq!(
            heard.take(),
            [UiInput::Press, end].map(|event| ("a", "a_node".to_owned(), event))
        );
    }
}

#[test]
fn a_presentation_scale_override_wins_over_the_saved_scale_until_cleared() {
    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"children":[{"button":{"id":"card", "style":{"size":[100, 40]}}}]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    let node = ui.node(hud, "card").unwrap();
    let width = |ui: &mut Ui| {
        ui.layout([2560, 1440]);
        ui.node_rect(node).unwrap().size.x
    };
    ui.set_scale(1.5);
    let saved = width(&mut ui);
    assert_eq!(saved, 150.0);
    ui.set_scale_override(Some(0.75));
    // The client reapplies the saved scale every frame; the override still wins.
    ui.set_scale(1.5);
    assert_eq!(width(&mut ui), saved / 2.0);
    ui.set_scale_override(None);
    assert_eq!(width(&mut ui), saved);
}

#[test]
fn menu_dispatch_scrolls_the_panel_under_the_pointer_by_wheel() {
    use amper_client_core::FrameTime;
    use amper_input::Input;
    use amper_ui::MenuActions;
    use winit::event::MouseScrollDelta;

    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"scroll":{"id":"panel", "style":{"size":[400, 200]}, "children":[
            {"button":{"id":"first", "style":{"size":[400, 150]}}},
            {"button":{"id":"second", "style":{"size":[400, 150]}}},
            {"button":{"id":"third", "style":{"size":[400, 150]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);
    let first = ui.node(hud, "first").unwrap();
    let top = ui.node_rect(first).unwrap().min.y;

    let mut input = Input::default();
    let menu = MenuActions::new(&input);
    input.set_cursor_pixels(Some(Vec2::new(100.0, 100.0)));
    input.queue_wheel(MouseScrollDelta::LineDelta(0.0, -1.0));
    input.sample(FrameTime::default());
    assert!(menu.dispatch(&input, &mut ui));
    ui.layout([2560, 1440]);
    assert_eq!(ui.node_rect(first).unwrap().min.y, top - 48.0);
}

#[test]
fn tab_and_arrows_reach_controls_scrolled_out_of_a_panel_and_reveal_them() {
    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"scroll":{"id":"panel", "style":{"size":[400, 200]}, "children":[
            {"button":{"id":"first", "on":{"activate":"pick"}, "style":{"size":[400, 150]}}},
            {"button":{"id":"second", "on":{"activate":"pick"}, "style":{"size":[400, 150]}}},
            {"button":{"id":"third", "on":{"activate":"pick"}, "style":{"size":[400, 150]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);
    let panel = ui.node_rect(ui.node(hud, "panel").unwrap()).unwrap();
    let third = ui.node(hud, "third").unwrap();
    assert!(ui.node_rect(third).unwrap().min.y >= panel.max().y);

    for _ in 0..3 {
        assert!(ui.input(UiInput::Tab { backwards: false }));
    }
    ui.layout([2560, 1440]);
    let shown = ui.node_rect(third).unwrap();
    assert_eq!(shown.max().y, panel.max().y);
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.actions().last().unwrap().node, third);

    // Up from the third control reaches the first again, scrolling back to the top.
    let first = ui.node(hud, "first").unwrap();
    assert!(ui.input(UiInput::Move(Direction::Up)));
    assert!(ui.input(UiInput::Move(Direction::Up)));
    ui.layout([2560, 1440]);
    assert_eq!(ui.node_rect(first).unwrap().min.y, panel.min.y);
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.actions().last().unwrap().node, first);
}

#[test]
fn the_node_under_the_pointer_is_readable_by_reference_and_by_name() {
    let mut ui = Ui::default();
    let shown = ui.model().declare("shown", Kind::Bool);
    ui.model().set_bool(shown, true);
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"interactive": true, "id":"panel", "style":{"size":[400, 300], "padding": 20}, "children":[
            {"button":{"id":"build", "visible":"shown", "style":{"size":[100, 40]}}},
            {"text":{"id":"note", "text":"plain text", "style":{"size":[100, 40]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    assert_eq!(ui.hovered(), None);
    ui.layout([2560, 1440]);
    let build = ui.node(hud, "build").unwrap();
    let panel = ui.node(hud, "panel").unwrap();

    ui.input(UiInput::Pointer(ui.node_rect(build).unwrap().center()));
    assert_eq!(ui.hovered(), Some(build));
    assert_eq!(
        ui.hovered().and_then(|node| ui.node_name(node)),
        Some("build")
    );
    // Text takes no click, so the panel behind it is what the pointer is over.
    let note = ui.node(hud, "note").unwrap();
    ui.input(UiInput::Pointer(ui.node_rect(note).unwrap().center()));
    assert_eq!(ui.hovered(), Some(panel));
    ui.input(UiInput::Pointer(Vec2::new(2000.0, 1000.0)));
    assert_eq!(ui.hovered(), None);

    // A node that is hidden after the pointer reached it is not hovered.
    ui.input(UiInput::Pointer(ui.node_rect(build).unwrap().center()));
    ui.model().set_bool(shown, false);
    ui.layout([2560, 1440]);
    assert_eq!(ui.hovered(), None);
    ui.input(UiInput::PointerLeft);
    assert_eq!(ui.hovered(), None);
}

#[test]
fn the_minimum_text_size_is_22_unless_the_theme_lowers_it() {
    let font = DataPath::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
    );
    let height = |theme: Option<&'static str>, size: u32| {
        let mut ui = Ui::default();
        ui.load_font(&font).unwrap();
        if let Some(theme) = theme {
            let theme = DataPath::from_bytes("theme.json", theme.as_bytes(), 0);
            ui.screen_assets().load_theme(&theme).unwrap();
        }
        let doc = format!(
            r#"{{"screen":"hud", "layer":"hud", "root":{{"box":{{"children":[
                {{"text":{{"id":"line", "text":"Dense", "style":{{"font":"Inter", "font_size":{size}}}}}}}
            ]}}}}}}"#
        );
        let hud = ui
            .load_screen(&DataPath::from_bytes("fixture.json", doc.as_bytes(), 0))
            .unwrap();
        ui.push(hud);
        ui.layout([2560, 1440]);
        ui.node_rect(ui.node(hud, "line").unwrap()).unwrap().size.y
    };
    assert_eq!(amper_ui::MIN_FONT_SIZE, 22.0);
    // Without a theme value a smaller size is raised to 22, as before.
    assert_eq!(height(None, 12), height(None, 22));
    assert!(height(None, 30) > height(None, 22));
    assert_eq!(height(Some(r#"{"colours":{}}"#), 12), height(None, 22));
    // A theme can lower the floor for a dense HUD, and the floor still holds below it.
    let dense = r#"{"min_font_size": 12}"#;
    assert!(height(Some(dense), 12) < height(None, 22));
    assert_eq!(height(Some(dense), 8), height(Some(dense), 12));
    assert_eq!(height(Some(dense), 22), height(None, 22));
}

#[test]
fn a_safe_area_moves_the_screen_and_its_anchors_inside_the_usable_rect() {
    use amper_ui::SafeArea;

    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"children":[
            {"box":{"id":"fill", "style":{"size":["100%","100%"]}}},
            {"button":{"id":"corner", "style":{"size":[100, 40], "anchor":"top_right"}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([1280, 800]);
    // With no insets the layout is exactly what it always was.
    assert_eq!(
        ui.safe_rect(),
        amper_ui::Rect::new(Vec2::ZERO, Vec2::new(1280.0, 800.0))
    );
    assert_eq!(
        ui.node_rect(ui.node(hud, "fill").unwrap()).unwrap(),
        ui.safe_rect()
    );

    // One logical pixel is one physical pixel at a scale factor of 1.
    ui.set_safe_area(SafeArea::new(10.0, 20.0, 30.0, 40.0));
    ui.layout([1280, 800]);
    let safe = ui.safe_rect();
    assert_eq!(safe.min, Vec2::new(40.0, 10.0));
    assert_eq!(safe.size, Vec2::new(1220.0, 760.0));
    assert_eq!(ui.node_rect(ui.node(hud, "fill").unwrap()).unwrap(), safe);
    let corner = ui.node_rect(ui.node(hud, "corner").unwrap()).unwrap();
    assert_eq!(corner.max().x, safe.max().x);
    assert_eq!(corner.min.y, safe.min.y);

    // On a 3x display the logical insets are three physical pixels each.
    ui.set_scale_factor(3.0);
    ui.layout([1280, 800]);
    let scaled = ui.safe_rect();
    assert_eq!(scaled.min, Vec2::new(120.0, 30.0));
    assert_eq!(scaled.size, Vec2::new(1280.0 - 180.0, 800.0 - 120.0));

    // Clearing the insets brings the layout back to the whole window.
    ui.set_safe_area(SafeArea::ZERO);
    ui.layout([1280, 800]);
    assert_eq!(
        ui.safe_rect(),
        amper_ui::Rect::new(Vec2::ZERO, Vec2::new(1280.0, 800.0))
    );
}

#[test]
fn a_backdrop_reaches_past_the_safe_area_to_the_windows_edge() {
    let mut ui = Ui::default();
    let pause = ui
        .load_screen(&screen(
            r#"{
        "screen":"pause", "layer":"menu",
        "root":{"box":{"style":{"size":["100%","100%"]},"children":[
            {"button":{"id":"veil", "style":{
                "position":"absolute", "left":-400, "top":-400, "size":[4400, 2600]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(pause);
    ui.set_safe_area(amper_ui::SafeArea::new(0.0, 62.0, 34.0, 62.0));
    ui.layout([1280, 800]);
    let veil = ui.node(pause, "veil");
    assert!(veil.is_some());
    for corner in [Vec2::new(2.0, 2.0), Vec2::new(1278.0, 798.0)] {
        assert_eq!(ui.hit(corner), veil, "{corner:?}");
    }
}

#[test]
fn a_bottom_center_anchor_offsets_the_touch_bar_from_the_safe_edge() {
    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"style":{"size":["100%","100%"]},"children":[
            {"box":{"id":"bar",
                "style":{"anchor":"bottom_center", "bottom":12, "size":[240, 48]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.set_safe_area(amper_ui::SafeArea::new(0.0, 0.0, 34.0, 0.0));
    ui.layout([2560, 1440]);
    let bar = ui.node(hud, "bar").unwrap();
    assert_eq!(
        ui.node_rect(bar),
        Some(amper_ui::Rect::new(
            Vec2::new(1160.0, 1346.0),
            Vec2::new(240.0, 48.0)
        ))
    );
}

#[test]
fn a_rotation_relayouts_and_reports_the_new_orientation() {
    use amper_ui::{Orientation, SafeArea};

    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"children":[{"box":{"id":"fill", "style":{"size":["100%","100%"]}}}]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    let fill = ui.node(hud, "fill").unwrap();

    ui.layout([844, 390]);
    assert_eq!(ui.orientation(), Orientation::Landscape);
    assert!(!ui.orientation_changed());
    assert_eq!(ui.node_rect(fill).unwrap().size, Vec2::new(844.0, 390.0));

    // A rotation swaps the dimensions, which relayouts the tree.
    ui.layout([390, 844]);
    assert_eq!(ui.orientation(), Orientation::Portrait);
    assert!(ui.orientation_changed());
    assert_eq!(ui.node_rect(fill).unwrap().size, Vec2::new(390.0, 844.0));
    // The frame's own layout, or the next observation, clears the edge again.
    ui.layout([390, 844]);
    assert!(!ui.orientation_changed());

    // The client records the size before the game's UI pass, so a game reads the change
    // there even though the frame lays out afterwards.
    ui.set_viewport([844, 390]);
    assert_eq!(ui.orientation(), Orientation::Landscape);
    assert!(ui.orientation_changed());

    // Safe-area insets can change with the rotation without the size changing.
    ui.set_safe_area(SafeArea::new(0.0, 44.0, 21.0, 44.0));
    ui.layout([844, 390]);
    assert_eq!(ui.node_rect(fill).unwrap(), ui.safe_rect());
    assert_eq!(ui.safe_rect().size, Vec2::new(844.0 - 88.0, 390.0 - 21.0));

    // A minimized window is not a rotation.
    ui.set_viewport([0, 0]);
    assert_eq!(ui.orientation(), Orientation::Landscape);
    assert!(!ui.orientation_changed());
}

#[test]
fn auto_scale_makes_a_phone_touch_sized_and_leaves_a_desktop_at_the_reference_scale() {
    use amper_ui::{MIN_TOUCH_TARGET, UiScale};

    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"box":{"children":[{"button":{"id":"card", "style":{"size":[100, 44]}}}]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    let card = ui.node(hud, "card").unwrap();

    // The desktop default is the reference scale: a 1280 by 800 window halves the units.
    ui.layout([1280, 800]);
    assert_eq!(ui.scale_policy(), UiScale::Reference);
    assert_eq!(ui.layout_scale(), 0.5);
    assert_eq!(ui.node_rect(card).unwrap().size, Vec2::new(50.0, 22.0));

    // 390 by 844 CSS pixels on a phone reporting 3 physical pixels each.
    ui.set_scale_policy(UiScale::Auto);
    ui.set_scale_factor(3.0);
    ui.layout([1170, 2532]);
    assert!((ui.layout_scale() - 2.925).abs() < 0.001);
    let phone = ui.node_rect(card).unwrap();
    // Rects snap to whole pixels, so the width is the expected 292.5 to the nearest pixel.
    assert!((phone.size.x - 292.5).abs() <= 0.5);
    // A touch target is a thumb's width in the logical pixels the platform reports.
    let target = MIN_TOUCH_TARGET * ui.layout_scale() / ui.scale_factor();
    assert!(target > 40.0);

    // The same policy on a desktop design size is the reference scale, so opting in
    // changes nothing there.
    ui.set_scale_factor(1.0);
    ui.layout([2560, 1440]);
    assert_eq!(ui.layout_scale(), 1.0);
    assert_eq!(ui.node_rect(card).unwrap().size.x, 100.0);

    // Rotating the phone keeps about one logical pixel per unit in either direction.
    ui.set_scale_factor(3.0);
    ui.layout([2532, 1170]);
    assert!((ui.layout_scale() - 3.0).abs() < 0.001);
}

#[test]
fn a_screen_with_a_max_scale_gives_the_extra_room_to_its_content() {
    let source = |name: &str, cap: &str| {
        let text = format!(
            r#"{{"screen":"{name}", "layer":"menu", {cap}
            "root":{{"box":{{"style":{{"size":["100%","100%"],"flex":"row"}},"children":[
                {{"box":{{"id":"rail","style":{{"size":[600,"100%"]}},"children":[
                    {{"button":{{"id":"play","style":{{"size":[200,64]}}}}}}
                ]}}}},
                {{"box":{{"id":"library","style":{{"size":["auto","100%"],"grow":1}}}}}}
            ]}}}}}}"#
        );
        screen(Box::leak(text.into_boxed_str()))
    };
    let mut ui = Ui::default();
    let plain = ui.load_screen(&source("plain", "")).unwrap();
    let capped = ui
        .load_screen(&source("capped", r#""max_scale":0.75,"#))
        .unwrap();
    ui.push(plain);
    ui.push(capped);
    let size = |ui: &Ui, on, id| ui.node_rect(ui.node(on, id).unwrap()).unwrap().size;

    // Below the cap both screens are the same.
    ui.layout([1280, 720]);
    assert_eq!(ui.screen_scale(capped), Some(0.5));
    for id in ["rail", "play", "library"] {
        assert_eq!(size(&ui, capped, id), size(&ui, plain, id));
    }

    // Above it the rail and its button stop growing and the library takes the rest.
    ui.layout([3840, 2160]);
    assert_eq!(ui.layout_scale(), 1.5);
    assert_eq!(size(&ui, plain, "rail"), Vec2::new(900.0, 2160.0));
    assert_eq!(size(&ui, capped, "rail"), Vec2::new(450.0, 2160.0));
    assert_eq!(size(&ui, capped, "play"), Vec2::new(150.0, 48.0));
    assert_eq!(size(&ui, capped, "library"), Vec2::new(3390.0, 2160.0));

    // The cap counts logical pixels, so a high-density display draws the same size finer.
    ui.set_scale_factor(2.0);
    ui.layout([3840, 2160]);
    assert_eq!(size(&ui, capped, "rail").x, 900.0);
    ui.set_scale_factor(1.0);

    // The player's own scale still applies.
    ui.set_scale(1.2);
    ui.layout([3840, 2160]);
    assert_eq!(size(&ui, capped, "rail").x, 540.0);

    for bad in ["0", "-1", "17"] {
        let cap = format!(r#""max_scale":{bad},"#);
        assert!(ui.load_screen(&source("bad", &cap)).is_err());
    }
}

#[test]
fn a_flex_row_shrinks_to_fit_at_both_scales_and_respects_its_minimum() {
    let mut ui = Ui::default();
    let hud = ui
        .load_screen(&screen(
            r#"{"screen":"fit","layer":"hud","root":{"box":{"children":[
                {"box":{"style":{"size":[1600,60],"flex":"row","gap":4},"children":[
                    {"box":{"id":"left","style":{"size":[300,40]}}},
                    {"text":{"id":"middle","text":"A long announcement","style":{
                        "size":[1400,40],"shrink":1,"min_size":[400,"auto"],
                        "max_size":["90%","auto"],"overflow":"ellipsis"}}},
                    {"box":{"id":"right","style":{"size":[300,40]}}}
                ]}},
                {"box":{"style":{"size":[900,60],"flex":"row"},"children":[
                    {"box":{"style":{"size":[300,40]}}},
                    {"box":{"id":"minimum","style":{"size":[800,40],"shrink":1,"min_size":[400,"auto"]}}},
                    {"box":{"style":{"size":[300,40]}}}
                ]}},
                {"box":{"style":{"size":[900,60],"flex":"row"},"children":[
                    {"box":{"style":{"size":[300,40]}}},
                    {"box":{"id":"legacy","style":{"size":[800,40]}}},
                    {"box":{"id":"legacy_right","style":{"size":[300,40]}}}
                ]}},
                {"box":{"id":"maximum","style":{"size":[600,40],"max_size":[250,"auto"]}}}
            ]}}}"#,
        ))
        .unwrap();
    ui.push(hud);
    for (user_scale, row_end, minimum, legacy_right, legacy_width, maximum) in [
        (1.0, 800.0, 200.0, 550.0, 400.0, 125.0),
        (1.1, 880.0, 220.0, 605.0, 440.0, 138.0),
    ] {
        ui.set_scale(user_scale);
        ui.layout([1280, 720]);
        let rect = |id| ui.node_rect(ui.node(hud, id).unwrap()).unwrap();
        assert!(rect("left").max().x < rect("middle").min.x);
        assert!(rect("middle").max().x < rect("right").min.x);
        assert_eq!(rect("right").max().x, row_end);
        assert_eq!(rect("minimum").size.x, minimum);
        assert_eq!(rect("legacy_right").min.x, legacy_right);
        assert_eq!(rect("legacy").size.x, legacy_width);
        assert_eq!(rect("maximum").size.x, maximum);
    }
}

#[test]
fn hud_rejects_unknown_mask_images_and_invalid_world_label_effects() {
    let mut ui = Ui::default();
    let bad_mask =
        screen(r#"{"screen":"hud","layer":"hud","root":{"box":{"style":{"mask":"missing"}}}}"#);
    let error = ui.load_screen(&bad_mask).unwrap_err().to_string();
    assert!(
        error.contains("unknown mask image") && error.contains("missing"),
        "{error}"
    );

    for (effect, expected) in [
        (
            r#""outline":{"width":-1,"colour":[1,1,1]}"#,
            "outline width",
        ),
        (
            r#""shadow":{"offset":[0,2],"colour":[0,0,0],"softness":5}"#,
            "shadow softness",
        ),
        (
            r#""shadow":{"offset":[1e40,0],"colour":[0,0,0]}"#,
            "shadow offset",
        ),
    ] {
        let json = format!(
            r#"{{"screen":"hud","layer":"hud","root":{{"box":{{}}}},
              "world_labels":{{"invalid":{{{effect}}}}}}}"#
        );
        let path = DataPath::from_bytes("hud.json", json.into_bytes(), 0);
        let error = ui.load_screen(&path).unwrap_err().to_string();
        assert!(
            error.contains("invalid") && error.contains(expected),
            "{error}"
        );
    }
}

#[test]
fn a_panel_whose_content_shrank_scrolls_back_at_once() {
    let mut ui = Ui::default();
    let more = ui.model().declare("more", Kind::Bool);
    ui.model().set_bool(more, true);
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen":"hud", "layer":"hud",
        "root":{"scroll":{"id":"panel", "style":{"size":[400, 200]}, "children":[
            {"button":{"id":"first", "style":{"size":[400, 150]}}},
            {"button":{"id":"second", "style":{"size":[400, 150]}}},
            {"button":{"id":"third", "visible":"more", "style":{"size":[400, 600]}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([2560, 1440]);
    let first = ui.node(hud, "first").unwrap();
    let top = ui.node_rect(first).unwrap().min.y;
    ui.input(UiInput::Pointer(ui.node_rect(first).unwrap().center()));
    ui.input(UiInput::Scroll(5000.0));
    ui.model().set_bool(more, false);
    ui.layout([2560, 1440]);
    assert_eq!(ui.node_rect(first).unwrap().min.y, top - 100.0);
    ui.input(UiInput::Scroll(-48.0));
    ui.layout([2560, 1440]);
    assert_eq!(ui.node_rect(first).unwrap().min.y, top - 52.0);
}

#[test]
fn a_toggle_in_a_row_changes_that_row_and_stays() {
    let mut ui = Ui::default();
    let list = ui.model().declare("hud.list", Kind::List);
    ui.declare_item_field("hud.list", "on", Kind::Bool);
    ui.model().set_len(list, 2);
    for i in 0..2 {
        let mut row = ui.model().item(list, i);
        row.set_key((i + 90) as u64);
        let slot = row.declare("on", Kind::Bool);
        row.set_bool(slot, false);
    }
    let hud = ui
        .load_screen(&screen(
            r#"{
        "screen": "hud", "layer": "hud",
        "root": {"box": {"id": "box", "children": [
            {"repeat": {"list": "hud.list", "item": {"toggle": {
                "id": "ready", "bind": "on", "on": {"change": "ready"},
                "style": {"size": [120, 44]}
            }}}}
        ]}}
    }"#,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout([1280, 800]);
    let first = ui.node(hud, "ready").unwrap();
    let center = ui.node_rect(first).unwrap().center();
    for wanted in [1.0, 0.0] {
        ui.input(UiInput::Pointer(center));
        ui.input(UiInput::Press);
        ui.input(UiInput::Release);
        ui.layout([1280, 800]);
        let action = *ui.actions().last().unwrap();
        assert_eq!((action.index, action.value), (Some(0), Some(wanted)));
        let on: Vec<bool> = (0..2)
            .map(|i| {
                let mut row = ui.model().item(list, i);
                let slot = row.declare("on", Kind::Bool);
                row.bool(slot).unwrap()
            })
            .collect();
        assert_eq!(on, [wanted == 1.0, false]);
    }

    ui.clear_actions();
    ui.focus(first);
    assert!(ui.model().swap_items(list, 0, 1));
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.actions()[0].index, Some(1));
    for i in 0..2 {
        let mut row = ui.model().item(list, i);
        let slot = row.declare("on", Kind::Bool);
        assert_eq!(row.bool(slot), Some(i == 1));
    }

    ui.clear_actions();
    ui.model().set_len(list, 1);
    ui.input(UiInput::Accept);
    assert!(ui.actions().is_empty());
}
