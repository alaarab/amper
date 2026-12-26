//! Pointer, keyboard and scripted input through the window path: events go in where the
//! window shell delivers them, and the game reads actions and fields the way a game does.
#![cfg(not(target_arch = "wasm32"))]

use amper_client::{
    DataPath,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame},
    input::{ActionEdges, ActionId, ActionValue, ContextId},
    ui::{KeyStroke, Kind, LayerName, MenuActions, Rect, SlotId},
};
use std::{ops::Range, sync::Arc};
use winit::{
    event::{DeviceId, Touch, TouchPhase, WindowEvent},
    keyboard::{KeyCode, NamedKey},
};

const SIZE: [u32; 2] = [2560, 1440];

const SCREEN: &str = r#"{
    "screen": "panel", "layer": "menu", "default_focus": "send",
    "root": {"box": {"children": [
        {"text_input": {"id": "input", "bind": "chat.input",
            "style": {"size": [300, 40], "font": "Inter", "font_size": 20}}},
        {"button": {"id": "send", "on": {"activate": "send"}, "style": {"size": [120, 44]}}},
        {"repeat": {"list": "rows", "item": {"text_input": {"id": "name", "bind": "name",
            "style": {"size": [300, 40], "font": "Inter", "font_size": 20}}}}}
    ]}}
}"#;

/// The menu context stays on while a field is edited, and so does the match context: only
/// the engine keeps typed and held keys from `cast`.
const ACTIONS: &str = r#"{"contexts":{
    "menu":{"actions":{
        "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]},
        "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
        "ui_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]}
    }},
    "match":{"priority":10,"actions":{
        "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"}]}
    }},
    "aux":{"priority":5,"active":false,"actions":{
        "ping":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"F9"}]}
    }}
}}"#;

/// A menu with a field, a button and one list row holding a field, over a match action.
struct Panel {
    menu: MenuActions,
    cast: ActionId,
    on_match: ContextId,
    aux: ContextId,
    rows: SlotId,
    name: SlotId,
    /// Set by a test: the contexts the game wants.
    match_on: bool,
    aux_on: bool,
    /// Set by a test: write the row's text each frame, as a game mirroring its state does.
    row_text: Option<&'static str>,
    /// Set by a test: clear the row's field once with `replace_text`.
    clear_row: bool,
    casts: u32,
    cast_releases: u32,
    cast_held: bool,
    sends: u32,
    editing: bool,
    value: Option<(String, Range<usize>)>,
    caret: Option<Rect>,
    field: Option<Rect>,
    send: Option<Rect>,
    row: Option<Rect>,
}

impl Panel {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, amper_client::Error> {
        cx.input.load_actions(&DataPath::from_bytes(
            "actions.json",
            Arc::<[u8]>::from(ACTIONS.as_bytes()),
            0,
        ))?;
        cx.ui.load_font(&DataPath::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        cx.ui.model().declare("chat.input", Kind::Text);
        let rows = cx.ui.model().declare("rows", Kind::List);
        cx.ui.model().set_len(rows, 1);
        let name = cx.ui.model().item(rows, 0).declare("name", Kind::Text);
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "panel.json",
            Arc::<[u8]>::from(SCREEN.as_bytes()),
            0,
        ))?;
        cx.ui.push(screen);
        Ok(Self {
            menu: MenuActions::new(cx.input),
            cast: cx.input.action("cast"),
            on_match: cx.input.context("match").unwrap(),
            aux: cx.input.context("aux").unwrap(),
            rows,
            name,
            match_on: true,
            aux_on: false,
            row_text: None,
            clear_row: false,
            casts: 0,
            cast_releases: 0,
            cast_held: false,
            sends: 0,
            editing: false,
            value: None,
            caret: None,
            field: None,
            send: None,
            row: None,
        })
    }
}

impl Game for Panel {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        let cast = cx.input.state().get(self.cast);
        self.casts += cast.edges.pressed;
        self.cast_releases += cast.edges.released;
        self.cast_held = cast.held;
    }

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let Some(text) = self.row_text {
            cx.ui.model().item(self.rows, 0).set_text(self.name, text);
        }
        if std::mem::take(&mut self.clear_row) {
            cx.ui.model().item(self.rows, 0).replace_text(self.name, "");
        }
        cx.ui.layout(SIZE);
        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
        self.sends += cx
            .ui
            .actions()
            .iter()
            .filter(|action| cx.ui.action_name(action.name) == Some("send"))
            .count() as u32;
        self.editing = cx.ui.is_editing();
        self.menu.set_contexts(cx.input, self.editing, &[]);
        cx.input.set_context(self.on_match, self.match_on);
        cx.input.set_context(self.aux, self.aux_on);
        self.value = cx
            .ui
            .edit_value()
            .map(|(value, selection)| (value.to_owned(), selection));
        self.caret = cx.ui.caret_rect();
        let screen = cx.ui.top(LayerName::Menu).unwrap();
        let rect = |id| {
            cx.ui
                .node(screen, id)
                .and_then(|node| cx.ui.node_rect(node))
        };
        self.field = rect("input");
        self.send = rect("send");
        self.row = rect("name");
    }
}

fn panel() -> Headless<Panel> {
    let mut client = Headless::new(
        HeadlessConfig {
            size: SIZE,
            ..HeadlessConfig::default()
        },
        Panel::new,
    )
    .unwrap();
    client.step(1);
    assert!(!client.game().editing, "the button starts focused");
    client
}

fn touch(client: &mut Headless<Panel>, id: u64, phase: TouchPhase, at: Rect) {
    client.window_event(&WindowEvent::Touch(Touch {
        device_id: DeviceId::dummy(),
        phase,
        location: (f64::from(at.center().x), f64::from(at.center().y)).into(),
        force: None,
        id,
    }));
}

/// One finger down and up on `at`, a frame apart.
fn touch_tap(client: &mut Headless<Panel>, at: Rect) {
    touch(client, 1, TouchPhase::Started, at);
    client.step(1);
    touch(client, 1, TouchPhase::Ended, at);
    client.step(1);
}

fn tap(client: &mut Headless<Panel>, key: KeyStroke) {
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
fn the_first_touch_points_and_clicks_and_other_fingers_are_ignored() {
    let mut client = panel();
    let (send, field) = (client.game().send.unwrap(), client.game().field.unwrap());
    touch_tap(&mut client, send);
    assert_eq!(client.game().sends, 1, "a tap did not press the button");
    // A tap that starts and ends between two frames still clicks.
    touch(&mut client, 1, TouchPhase::Started, send);
    touch(&mut client, 1, TouchPhase::Ended, send);
    client.step(1);
    assert_eq!(client.game().sends, 2);

    // While the first finger rests on the field, a second finger's tap does nothing.
    touch(&mut client, 1, TouchPhase::Started, field);
    client.step(1);
    touch(&mut client, 2, TouchPhase::Started, send);
    client.step(1);
    touch(&mut client, 2, TouchPhase::Ended, send);
    client.step(1);
    assert_eq!(client.game().sends, 2, "the second finger clicked");
    touch(&mut client, 1, TouchPhase::Ended, field);
    client.step(1);
    assert!(client.game().editing, "a tap did not focus the field");

    // A finger that slides onto the button before lifting has moved the pointer there.
    touch(&mut client, 1, TouchPhase::Started, send);
    client.step(1);
    touch(&mut client, 1, TouchPhase::Moved, field);
    client.step(1);
    touch(&mut client, 1, TouchPhase::Moved, send);
    client.step(1);
    touch(&mut client, 1, TouchPhase::Ended, send);
    client.step(1);
    assert_eq!(client.game().sends, 3, "a moved touch lost the pointer");

    // A touch the system cancels clicks nothing.
    touch(&mut client, 1, TouchPhase::Started, send);
    client.step(1);
    touch(&mut client, 1, TouchPhase::Cancelled, send);
    client.step(2);
    assert_eq!(client.game().sends, 3, "a cancelled touch clicked");
}

#[test]
fn a_key_held_when_a_field_takes_the_keyboard_is_released_and_stays_released() {
    let mut client = panel();
    let field = client.game().field.unwrap();
    let q = KeyStroke::text(KeyCode::KeyQ, "q", true);
    client.key(&q);
    client.step(1);
    assert!(client.game().cast_held);
    // The field takes the keyboard while Q is down. In a browser Q's key-up now goes to
    // the text input, so the game never sees it.
    touch_tap(&mut client, field);
    assert!(client.game().editing);
    client.step(1);
    assert!(!client.game().cast_held, "the held key stayed held");
    assert_eq!(client.game().cast_releases, 1);
    // Leaving the field with Q still down does not press it again, nor do its repeats.
    tap(&mut client, named(KeyCode::Escape, NamedKey::Escape));
    client.step(1);
    assert!(!client.game().editing);
    client.key(&q.clone().repeated());
    client.step(1);
    assert!(!client.game().cast_held);
    assert_eq!(
        (client.game().casts, client.game().cast_releases),
        (1, 1),
        "the released key fired again"
    );
    // A late key-up changes nothing, and the next press is a press.
    client.key(&KeyStroke::text(KeyCode::KeyQ, "q", false));
    client.key(&q);
    client.step(1);
    assert!(client.game().cast_held);
    assert_eq!((client.game().casts, client.game().cast_releases), (2, 1));

    // The finger still on the field keeps the pointer through the same release.
    client.key(&KeyStroke::text(KeyCode::KeyQ, "q", false));
    tap(&mut client, named(KeyCode::Escape, NamedKey::Escape));
    client.step(1);
    let send = client.game().send.unwrap();
    client.key(&q);
    touch(&mut client, 1, TouchPhase::Started, field);
    client.step(1);
    assert!(!client.game().editing, "the finger has not tapped yet");
    // Enter goes to the first control, the field.
    tap(&mut client, named(KeyCode::Enter, NamedKey::Enter));
    client.step(2);
    assert!(client.game().editing && !client.game().cast_held);
    touch(&mut client, 1, TouchPhase::Moved, send);
    client.step(1);
    touch(&mut client, 1, TouchPhase::Ended, send);
    client.step(1);
    assert_eq!(
        client.game().sends,
        0,
        "a press on the field clicked the button"
    );
    touch_tap(&mut client, send);
    assert_eq!(
        client.game().sends,
        1,
        "the pointer was released with the keys"
    );
}

#[test]
fn a_field_bound_to_a_list_item_keeps_typed_text_and_takes_replace_text() {
    let mut client = panel();
    let row = client.game().row.unwrap();
    touch_tap(&mut client, row);
    client.type_text("abc");
    client.step(1);
    let value = |client: &mut Headless<Panel>| client.game().value.clone().unwrap().0;
    assert_eq!(value(&mut client), "abc");
    // The game's own copy of the row, written every frame, does not undo the typing.
    client.game().row_text = Some("stale");
    client.step(2);
    assert_eq!(value(&mut client), "abc");
    // A replace does, once: what is typed after it stays.
    client.game().row_text = None;
    client.game().clear_row = true;
    client.step(2);
    assert_eq!(
        value(&mut client),
        "",
        "the item's field ignored replace_text"
    );
    client.type_text("x");
    client.step(2);
    assert_eq!(value(&mut client), "x");
}

#[test]
fn the_caret_and_backspace_move_by_grapheme_cluster() {
    let mut client = panel();
    let field = client.game().field.unwrap();
    touch_tap(&mut client, field);
    let state = |client: &mut Headless<Panel>| {
        client.step(1);
        client.game().value.clone().unwrap()
    };
    let left = named(KeyCode::ArrowLeft, NamedKey::ArrowLeft);
    let right = named(KeyCode::ArrowRight, NamedKey::ArrowRight);
    let backspace = named(KeyCode::Backspace, NamedKey::Backspace);

    // An e with a combining acute accent, then x: Left steps over the x, then over the
    // accented letter as one, never between the letter and its accent.
    client.type_text("e\u{301}x");
    tap(&mut client, left.clone());
    assert_eq!(state(&mut client).1, 3..3);
    tap(&mut client, left.clone());
    assert_eq!(
        state(&mut client).1,
        0..0,
        "Left stopped inside the cluster"
    );
    let caret = client.game().caret.unwrap();
    assert!(
        (caret.min.x - (field.min.x + 12.0)).abs() <= 0.5,
        "the caret is not at the start of the field: {caret:?} in {field:?}"
    );
    tap(&mut client, right.clone());
    assert_eq!(
        state(&mut client).1,
        3..3,
        "Right stopped inside the cluster"
    );
    // Backspace removes the letter with its accent.
    tap(&mut client, backspace.clone());
    assert_eq!(state(&mut client), ("x".to_owned(), 0..0));

    // A thumbs-up with a skin tone, and a flag, are one step each.
    tap(&mut client, right);
    client.type_text("\u{1f44d}\u{1f3fd}\u{1f1ef}\u{1f1f5}");
    tap(&mut client, left);
    assert_eq!(state(&mut client).1, 9..9);
    tap(&mut client, named(KeyCode::Delete, NamedKey::Delete));
    assert_eq!(state(&mut client).0, "x\u{1f44d}\u{1f3fd}");
    tap(&mut client, backspace);
    assert_eq!(state(&mut client), ("x".to_owned(), 1..1));
}

#[test]
fn a_scripted_hold_lasts_through_another_contexts_switch_and_ends_with_its_own() {
    let mut client = Headless::new(
        HeadlessConfig {
            size: SIZE,
            ..HeadlessConfig::default()
        },
        Panel::new,
    )
    .unwrap();
    let cast = client.game().cast;
    // A sparse script: the hold is set once, on the first frame, and never repeated.
    for index in 0..2 {
        client.input().set_frame(
            index,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action: cast,
                    held: true,
                    axis: amper_client::glam::Vec2::ZERO,
                }],
                ..ScriptFrame::default()
            },
        );
    }
    client.step(3);
    assert!(client.game().cast_held);
    // An unrelated context turns on and off, and a key bound elsewhere is tapped.
    for aux in [true, false] {
        client.game().aux_on = aux;
        tap(&mut client, named(KeyCode::F9, NamedKey::F9));
        client.step(2);
        assert!(client.game().cast_held, "a context switch cut the hold");
    }
    assert_eq!((client.game().casts, client.game().cast_releases), (1, 0));
    // Its own context turning off ends it, as it ends a held key, until the script
    // presses again.
    client.game().match_on = false;
    client.step(2);
    assert!(!client.game().cast_held);
    client.game().match_on = true;
    client.step(2);
    assert!(!client.game().cast_held);
    assert_eq!((client.game().casts, client.game().cast_releases), (1, 1));
}

/// Unit select, then "Lock In" turns on the match context, as a game does from its `ui`.
/// `move_right` is a button, as the game binds its movement keys, that carries a held key
/// into the match; `cast` keeps the default release gate.
const LOBBY: &str = r#"{"contexts":{
    "menu":{"actions":{
        "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]}
    }},
    "match":{"priority":10,"active":false,"actions":{
        "move_right":{"kind":"button","handoff":"carry","bindings":[
            {"device":"keyboard_mouse","control":"KeyD"}
        ]},
        "cast":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyQ"}]}
    }}
}}"#;

struct Lobby {
    move_right: ActionId,
    cast: ActionId,
    on_match: ContextId,
    /// Set by a test: the match context the game wants from its next `ui`.
    locked_in: bool,
    /// What `simulate` read last: the frame state and the tick consumed this frame,
    /// for `move_right` and `cast`.
    frame: [ActionValue; 2],
    tick: [ActionValue; 2],
}

impl Game for Lobby {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        let tick = cx.input.tick_latch().consume();
        let actions = [self.move_right, self.cast];
        self.frame = actions.map(|action| cx.input.state().get(action));
        self.tick = actions.map(|action| tick.state().get(action));
    }

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        cx.input.set_context(self.on_match, self.locked_in);
    }
}

/// The game's report on engine issue #86: a physical D key held through "Lock In" moved
/// nothing until it was released and pressed again.
#[test]
fn a_movement_key_held_through_lock_in_moves_on_the_first_match_frame_without_a_press() {
    let mut client = Headless::new(HeadlessConfig::default(), |cx| {
        cx.input.load_actions(&DataPath::from_bytes(
            "actions.json",
            Arc::<[u8]>::from(LOBBY.as_bytes()),
            0,
        ))?;
        Ok(Lobby {
            move_right: cx.input.action("move_right"),
            cast: cx.input.action("cast"),
            on_match: cx.input.context("match").unwrap(),
            locked_in: false,
            frame: Default::default(),
            tick: Default::default(),
        })
    })
    .unwrap();
    client.step(1);
    client.key(&KeyStroke::text(KeyCode::KeyD, "d", true));
    client.key(&KeyStroke::text(KeyCode::KeyQ, "q", true));
    client.step(1);
    assert!(!client.game().frame[0].held, "unit select moved the unit");
    // This frame's `ui` locks in, after its `simulate` read the menu's input.
    client.game().locked_in = true;
    client.step(1);
    assert!(!client.game().frame[0].held);

    client.step(1);
    let game = client.game();
    for (consumer, [moving, cast]) in [("frame", game.frame), ("tick", game.tick)] {
        assert!(moving.held, "{consumer}: the held key did not move");
        assert_eq!(moving.axis, amper_client::glam::Vec2::X, "{consumer}");
        assert_eq!(moving.edges, ActionEdges::default(), "{consumer}");
        assert!(!cast.held, "{consumer}: a held key fired a discrete action");
        assert_eq!(cast.edges, ActionEdges::default(), "{consumer}");
    }

    client.key(&KeyStroke::text(KeyCode::KeyD, "d", false));
    client.step(1);
    let released = ActionEdges {
        pressed: 0,
        released: 1,
    };
    assert_eq!(client.game().frame[0].edges, released);
    assert_eq!(client.game().tick[0].edges, released);
    assert!(!client.game().frame[0].held);
}
