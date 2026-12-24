//! Text entry through the window path: keys and IME events go in where the window shell
//! delivers them, and the game reads the field the way a game does.
#![cfg(not(target_arch = "wasm32"))]

use amper_client::{
    DataPath,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    headless::{Headless, HeadlessConfig},
    input::ActionId,
    ui::{KeyStroke, Kind, MenuActions, Rect, SlotId},
};
use std::sync::Arc;
use winit::{
    event::{Ime, WindowEvent},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
};

const SIZE: [u32; 2] = [2560, 1440];

const SCREEN: &str = r#"{
    "screen": "chat", "layer": "menu", "default_focus": "input",
    "root": {"box": {"children": [
        {"text_input": {"id": "input", "bind": "chat.input", "on": {"submit": "send", "change": "changed"},
            "style": {"size": [300, 40], "font": "Inter", "font_size": 20}}},
        {"button": {"id": "send", "on": {"activate": "send"}, "style": {"size": [120, 44]}}}
    ]}}
}"#;

/// Enter and Escape reach the field through the text context; a pad-style action tabs.
const TEXT_CONTEXT: &str = r#"{"contexts":{
    "menu":{"actions":{
        "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]},
        "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]},
        "ui_tab_next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]},
        "ui_tab_prev":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Shift+Tab"}]}
    }},
    "text":{"priority":20,"active":false,"actions":{
        "ui_text_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_text_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]},
        "ui_text_tab_next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"F6"}]},
        "ui_text_tab_prev":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"F7"}]}
    }},
    "match":{"priority":10,"actions":{
        "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"}]}
    }}
}}"#;

/// No text context: the menu context stays active while editing and its tabs pass through.
const MENU_ONLY: &str = r#"{"contexts":{
    "menu":{"actions":{
        "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]},
        "ui_tab_next":{"kind":"button","bindings":[
            {"device":"keyboard_mouse","control":"Tab"},{"device":"keyboard_mouse","control":"F6"}
        ]},
        "ui_tab_prev":{"kind":"button","bindings":[
            {"device":"keyboard_mouse","control":"Shift+Tab"},{"device":"keyboard_mouse","control":"F7"}
        ]}
    }},
    "match":{"priority":10,"actions":{
        "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"}]}
    }}
}}"#;

/// A chat form that keeps its own copy of the field and writes it back into the bound slot
/// before reading the field, one frame late, as a game that renders before it reads does.
/// It clears a sent line with `replace_text`, which a field being edited takes.
struct Chat {
    menu: MenuActions,
    cast: ActionId,
    slot: SlotId,
    casts: u32,
    copy: String,
    sent: Vec<String>,
    editing: bool,
    caret: Option<Rect>,
    field: Option<Rect>,
}

fn load_controls(cx: &mut InitCx<'_>, actions: &str) -> Result<MenuActions, amper_client::Error> {
    cx.input.load_actions(&DataPath::from_bytes(
        "actions.json",
        Arc::<[u8]>::from(actions.as_bytes()),
        0,
    ))?;
    cx.ui.load_font(&DataPath::new(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
    ))?;
    Ok(MenuActions::new(cx.input))
}

impl Chat {
    fn new(cx: &mut InitCx<'_>, actions: &'static str) -> Result<Self, amper_client::Error> {
        let menu = load_controls(cx, actions)?;
        let slot = cx.ui.model().declare("chat.input", Kind::Text);
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "chat.json",
            Arc::<[u8]>::from(SCREEN.as_bytes()),
            0,
        ))?;
        cx.ui.push(screen);
        Ok(Self {
            menu,
            cast: cx.input.action("cast"),
            slot,
            casts: 0,
            copy: String::new(),
            sent: Vec::new(),
            editing: false,
            caret: None,
            field: None,
        })
    }
}

impl Game for Chat {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        self.casts += cx.input.state().pressed(self.cast);
    }

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        cx.ui.model().set_text(self.slot, &self.copy);
        cx.ui.layout(SIZE);
        if let Some((value, _)) = cx.ui.edit_value() {
            value.clone_into(&mut self.copy);
        }
        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
        let sent = cx
            .ui
            .actions()
            .iter()
            .any(|action| cx.ui.action_name(action.name) == Some("send"));
        if sent {
            self.sent.push(std::mem::take(&mut self.copy));
            cx.ui.model().replace_text(self.slot, "");
        }
        self.editing = cx.ui.is_editing();
        // The match context stays on: the router alone keeps typed keys from `cast`.
        self.menu.set_contexts(cx.input, self.editing, &[]);
        self.caret = cx.ui.caret_rect();
        let screen = cx.ui.top(amper_client::ui::LayerName::Menu).unwrap();
        self.field = cx
            .ui
            .node(screen, "input")
            .and_then(|node| cx.ui.node_rect(node));
    }
}

fn chat(actions: &'static str) -> Headless<Chat> {
    let mut client = Headless::new(
        HeadlessConfig {
            size: SIZE,
            ..HeadlessConfig::default()
        },
        |cx| Chat::new(cx, actions),
    )
    .unwrap();
    client.step(1);
    assert!(client.game().editing, "the field starts focused");
    client
}

fn tap(client: &mut Headless<Chat>, key: KeyStroke) {
    client.key(&key);
    client.key(&KeyStroke {
        pressed: false,
        text: None,
        ..key
    });
}

fn named(code: KeyCode, key: NamedKey) -> KeyStroke {
    KeyStroke::named(code, key, true)
}

#[test]
fn typing_follows_the_layout_and_the_ime_without_firing_game_actions() {
    let mut client = chat(TEXT_CONTEXT);
    // AZERTY: the key in Q's place types "a", and the game's Q action stays quiet.
    tap(&mut client, KeyStroke::text(KeyCode::KeyQ, "a", true));
    // A dead acute accent, then E, types "é".
    tap(
        &mut client,
        KeyStroke {
            physical: PhysicalKey::Code(KeyCode::Quote),
            logical: Key::Dead(Some('\u{b4}')),
            text: None,
            pressed: true,
            repeat: false,
        },
    );
    tap(&mut client, KeyStroke::text(KeyCode::KeyE, "é", true));
    // A space is typed too.
    tap(&mut client, named(KeyCode::Space, NamedKey::Space));
    // While the IME composes, it owns the keys; its commit is typed.
    client.window_event(&WindowEvent::Ime(Ime::Preedit(
        "きょう".into(),
        Some((9, 9)),
    )));
    tap(&mut client, KeyStroke::text(KeyCode::KeyK, "k", true));
    client.step(1);
    assert_eq!(
        client.game().copy,
        "aé ",
        "the composition is not committed yet"
    );
    client.window_event(&WindowEvent::Ime(Ime::Commit("京".into())));
    // Held keys repeat: three x, then three Backspaces take them away again.
    let x = KeyStroke::text(KeyCode::KeyX, "x", true);
    client.key(&x);
    client.key(&x.clone().repeated());
    client.key(&x.clone().repeated());
    let backspace = named(KeyCode::Backspace, NamedKey::Backspace);
    client.key(&backspace);
    client.key(&backspace.clone().repeated());
    client.step(1);
    assert_eq!(client.game().copy, "aé 京x");
    client.key(&backspace.repeated());
    tap(&mut client, named(KeyCode::Backspace, NamedKey::Backspace));
    client.step(1);
    assert_eq!(client.game().copy, "aé ");
    assert_eq!(client.game().casts, 0, "typing fired a game action");

    // Escape leaves the field through the action map; Q is a game key again.
    tap(&mut client, named(KeyCode::Escape, NamedKey::Escape));
    client.step(1);
    assert!(!client.game().editing);
    tap(&mut client, KeyStroke::text(KeyCode::KeyQ, "a", true));
    client.step(1);
    assert_eq!(client.game().casts, 1);
    assert_eq!(client.game().copy, "aé ");
}

#[test]
fn enter_sends_and_the_games_clear_reaches_the_focused_field() {
    let mut client = chat(TEXT_CONTEXT);
    client.type_text("hi");
    client.step(1);
    // Typed between frames: the game's stale copy of "hi" must not undo the "!".
    client.type_text("!");
    client.step(1);
    assert_eq!(client.game().copy, "hi!");
    tap(&mut client, named(KeyCode::Enter, NamedKey::Enter));
    client.step(2);
    assert_eq!(client.game().sent, ["hi!"]);
    assert!(client.game().editing, "Enter keeps the field");
    client.type_text("x");
    client.step(1);
    assert_eq!(client.game().copy, "x", "the cleared line came back");
}

#[test]
fn a_key_held_before_the_field_took_focus_does_not_type_its_repeats() {
    use winit::event::{DeviceId, ElementState, MouseButton};
    let mut client = chat(TEXT_CONTEXT);
    tap(&mut client, named(KeyCode::Escape, NamedKey::Escape));
    client.step(1);
    assert!(!client.game().editing);
    // Q is held for the game, then a click focuses the field while it is still down.
    let q = KeyStroke::text(KeyCode::KeyQ, "q", true);
    client.key(&q);
    client.step(1);
    assert_eq!(client.game().casts, 1);
    let field = client.game().field.unwrap();
    client.window_event(&WindowEvent::CursorMoved {
        device_id: DeviceId::dummy(),
        position: (f64::from(field.center().x), f64::from(field.center().y)).into(),
    });
    for state in [ElementState::Pressed, ElementState::Released] {
        client.window_event(&WindowEvent::MouseInput {
            device_id: DeviceId::dummy(),
            state,
            button: MouseButton::Left,
        });
        client.step(1);
    }
    assert!(client.game().editing, "the click did not focus the field");
    client.key(&q.clone().repeated());
    client.key(&q.clone().repeated());
    client.step(1);
    assert_eq!(client.game().copy, "", "the held key typed into the field");
    // Pressed again, it types and repeats.
    client.key(&KeyStroke {
        pressed: false,
        text: None,
        ..q.clone()
    });
    client.key(&q);
    client.key(&q.clone().repeated());
    client.step(1);
    assert_eq!(client.game().copy, "qq");
    assert_eq!(client.game().casts, 1);
}

fn shift_tab(client: &mut Headless<Chat>) {
    client.key(&named(KeyCode::ShiftLeft, NamedKey::Shift));
    client.window_event(&WindowEvent::ModifiersChanged(ModifiersState::SHIFT.into()));
    tap(client, named(KeyCode::Tab, NamedKey::Tab));
    client.key(&KeyStroke::named(
        KeyCode::ShiftLeft,
        NamedKey::Shift,
        false,
    ));
    client.window_event(&WindowEvent::ModifiersChanged(
        ModifiersState::empty().into(),
    ));
    client.step(1);
}

#[test]
fn tab_and_tab_actions_leave_the_field_and_shift_tab_returns() {
    for actions in [TEXT_CONTEXT, MENU_ONLY] {
        let mut client = chat(actions);
        // Tab leaves the field once, even where the menu also binds it.
        tap(&mut client, named(KeyCode::Tab, NamedKey::Tab));
        client.step(1);
        assert!(!client.game().editing, "Tab stayed in the field");
        shift_tab(&mut client);
        assert!(
            client.game().editing,
            "Shift+Tab did not return to the field"
        );
        shift_tab(&mut client);
        assert!(!client.game().editing, "Shift+Tab stayed in the field");
        shift_tab(&mut client);

        // Bound tab actions, as a pad would press them, leave the field both ways.
        for action in [
            named(KeyCode::F6, NamedKey::F6),
            named(KeyCode::F7, NamedKey::F7),
        ] {
            assert!(client.game().editing);
            tap(&mut client, action.clone());
            client.step(1);
            assert!(
                !client.game().editing,
                "{:?} stayed in the field",
                action.logical
            );
            shift_tab(&mut client);
        }
    }
}

#[test]
fn a_long_line_scrolls_to_keep_the_caret_inside_the_field() {
    let mut client = chat(TEXT_CONTEXT);
    let line = "a long chat line that runs well past the end of the field ".repeat(2);
    client.type_text(&line);
    client.step(1);
    assert_eq!(client.game().copy, line);
    let (field, caret) = (client.game().field.unwrap(), client.game().caret.unwrap());
    let inset = 12.0;
    assert!(
        caret.max().x <= field.max().x && caret.min.x >= field.min.x + inset,
        "caret {caret:?} left the field {field:?}"
    );
    tap(&mut client, named(KeyCode::Home, NamedKey::Home));
    client.step(1);
    let caret = client.game().caret.unwrap();
    assert!(
        (caret.min.x - (field.min.x + inset)).abs() <= 0.5,
        "Home did not scroll back to the start: caret {caret:?}"
    );
}

/// Presses a Ctrl shortcut the way a window delivers it: the modifier change, then the key.
fn ctrl(client: &mut Headless<Chat>, code: KeyCode, letter: &str) {
    client.window_event(&WindowEvent::ModifiersChanged(
        ModifiersState::CONTROL.into(),
    ));
    tap(client, KeyStroke::text(code, letter, true));
    client.window_event(&WindowEvent::ModifiersChanged(
        ModifiersState::empty().into(),
    ));
}

#[test]
fn paste_copy_and_cut_use_the_clipboard_through_the_shortcuts() {
    let mut client = chat(TEXT_CONTEXT);
    // A pasted room code arrives on one line, without its control characters.
    client.set_clipboard("ROOM-42\r\n\tok\u{7}");
    ctrl(&mut client, KeyCode::KeyV, "v");
    client.step(1);
    assert_eq!(client.game().copy, "ROOM-42ok");
    // With nothing selected, copy and cut leave the clipboard and the field alone.
    ctrl(&mut client, KeyCode::KeyC, "c");
    ctrl(&mut client, KeyCode::KeyX, "x");
    client.step(1);
    assert_eq!(client.clipboard(), Some("ROOM-42\r\n\tok\u{7}"));
    assert_eq!(client.game().copy, "ROOM-42ok");
    // Select all, copy, then cut.
    ctrl(&mut client, KeyCode::KeyA, "a");
    ctrl(&mut client, KeyCode::KeyC, "c");
    assert_eq!(client.clipboard(), Some("ROOM-42ok"));
    client.set_clipboard("");
    ctrl(&mut client, KeyCode::KeyX, "x");
    client.step(1);
    assert_eq!(client.clipboard(), Some("ROOM-42ok"));
    assert_eq!(client.game().copy, "");
    // A paste longer than a field holds stops at its 1024-byte limit.
    client.set_clipboard(&"é".repeat(700));
    ctrl(&mut client, KeyCode::KeyV, "v");
    client.step(1);
    assert_eq!(client.game().copy, "é".repeat(512));
    assert_eq!(client.game().casts, 0);
}

#[test]
fn undo_and_redo_step_through_the_fields_edits() {
    let mut client = chat(TEXT_CONTEXT);
    let undo = |client: &mut Headless<Chat>| {
        ctrl(client, KeyCode::KeyZ, "z");
        client.step(1);
    };
    let redo = |client: &mut Headless<Chat>| {
        ctrl(client, KeyCode::KeyY, "y");
        client.step(1);
    };
    client.type_text("one two");
    ctrl(&mut client, KeyCode::KeyA, "a");
    ctrl(&mut client, KeyCode::KeyX, "x");
    client.step(1);
    assert_eq!(client.game().copy, "");
    // The cut comes back selected, so typing replaces it.
    undo(&mut client);
    assert_eq!(client.game().copy, "one two");
    client.type_text("no");
    undo(&mut client);
    assert_eq!(client.game().copy, "one two");
    // Typing goes back a word at a time, and no further than the empty field.
    for expected in ["one ", "", ""] {
        undo(&mut client);
        assert_eq!(client.game().copy, expected);
    }
    for expected in ["one ", "one two", "no", "no"] {
        redo(&mut client);
        assert_eq!(client.game().copy, expected);
    }
    // Shift+Ctrl+Z redoes too, and a new edit forgets what was undone.
    undo(&mut client);
    client.window_event(&WindowEvent::ModifiersChanged(
        (ModifiersState::CONTROL | ModifiersState::SHIFT).into(),
    ));
    tap(&mut client, KeyStroke::text(KeyCode::KeyZ, "Z", true));
    client.window_event(&WindowEvent::ModifiersChanged(
        ModifiersState::empty().into(),
    ));
    client.step(1);
    assert_eq!(client.game().copy, "no");
    undo(&mut client);
    tap(&mut client, named(KeyCode::Backspace, NamedKey::Backspace));
    redo(&mut client);
    assert_eq!(client.game().copy, "");
    // The game replaces the text: a sent line cannot be undone back into the field.
    client.type_text("sent");
    tap(&mut client, named(KeyCode::Enter, NamedKey::Enter));
    client.step(2);
    assert_eq!(client.game().sent, ["sent"]);
    undo(&mut client);
    assert_eq!(client.game().copy, "");
    assert_eq!(client.game().casts, 0);
}

#[test]
fn window_edits_reach_the_game_once_with_the_row_index() {
    struct Form {
        menu: MenuActions,
        items: SlotId,
        changes: Vec<String>,
    }
    impl Game for Form {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            cx.ui.clear_actions();
            self.menu.dispatch(cx.input, cx.ui);
            for action in cx.ui.actions() {
                assert_eq!(cx.ui.action_name(action.name), Some("rename"));
                assert_eq!(action.index, Some(1));
                assert_eq!(Some(action.node), cx.ui.editing_node());
            }
            for _ in 0..cx.ui.actions().len() {
                let mut row = cx.ui.model().item(self.items, 1);
                let label = row.declare("label", Kind::Text);
                self.changes.push(row.text(label).unwrap().to_owned());
            }
        }
    }
    let mut client = Headless::new(
        HeadlessConfig {
            size: SIZE,
            ..Default::default()
        },
        |cx| {
            let menu = load_controls(cx, TEXT_CONTEXT)?;
            let ui = &mut cx.ui;
            let items = ui.model().declare("items", Kind::List);
            ui.declare_item_field("items", "label", Kind::Text);
            ui.model().set_len(items, 2);
            for i in 0..2 {
                ui.model().item(items, i).declare("label", Kind::Text);
            }
            let screen = ui.load_screen(&DataPath::from_bytes(
                "rows.json",
                &include_bytes!("../../amper_ui/tests/edit_rows.json")[..],
                0,
            ))?;
            ui.push(screen);
            ui.layout(SIZE);
            let origin = ui.node_rect(ui.node(screen, "rows").unwrap()).unwrap().min;
            ui.focus(ui.hit(origin + glam::Vec2::new(20., 70.)).unwrap());
            assert!(ui.is_editing());
            Ok(Form {
                menu,
                items,
                changes: Vec::new(),
            })
        },
    )
    .unwrap();
    client.step(1);
    client.window_event(&WindowEvent::Ime(Ime::Commit("字".into())));
    client.step(1);
    assert_eq!(client.game().changes, ["字"]);
    client.key(&KeyStroke::text(KeyCode::KeyA, "a", true));
    client.step(2);
    assert_eq!(client.game().changes, ["字", "字a"]);
}

#[test]
fn a_full_batch_of_host_changes_leaves_room_for_submit() {
    let mut client = chat(TEXT_CONTEXT);
    for _ in 0..128 {
        client.window_event(&WindowEvent::Ime(Ime::Commit("x".into())));
    }
    tap(&mut client, named(KeyCode::Enter, NamedKey::Enter));
    client.step(1);
    assert_eq!(client.game().sent, ["x".repeat(128)]);
}
