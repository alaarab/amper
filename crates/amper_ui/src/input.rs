use crate::{Rect, Ui};
use amper_input::{ActionId, ContextId, Input};
use glam::Vec2;
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, Ime, KeyEvent, WindowEvent},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey, SmolStr},
    window::Window,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub(crate) fn vector(self) -> Vec2 {
        match self {
            Self::Left => Vec2::NEG_X,
            Self::Right => Vec2::X,
            Self::Up => Vec2::NEG_Y,
            Self::Down => Vec2::Y,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiInput {
    Pointer(Vec2),
    PointerLeft,
    Press,
    Release,
    Scroll(f32),
    Move(Direction),
    Tab { backwards: bool },
    Accept,
    Back,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImeEdit<'a> {
    Commit(&'a str),
    Preedit(&'a str, Option<usize>),
    Replace(&'a str, usize, usize),
    Delete {
        backwards: bool,
    },
    Move {
        direction: Direction,
        extend: bool,
    },
    /// Move to the previous word start or next word end.
    MoveWord {
        /// Move toward the start of the text.
        backwards: bool,
        /// Extend the selection instead of collapsing it.
        extend: bool,
    },
    SelectAll,
}

/// Interns the menu actions once. Use before the game handles the same input.
pub struct MenuActions {
    map: [(ActionId, UiInput); 8],
    text_controls: [(ActionId, UiInput); 4],
    pointer: ActionId,
    menu: Option<ContextId>,
    text: Option<ContextId>,
}

impl MenuActions {
    pub fn new(input: &Input) -> Self {
        Self {
            map: [
                ("ui_left", UiInput::Move(Direction::Left)),
                ("ui_right", UiInput::Move(Direction::Right)),
                ("ui_up", UiInput::Move(Direction::Up)),
                ("ui_down", UiInput::Move(Direction::Down)),
                ("ui_tab_next", UiInput::Tab { backwards: false }),
                ("ui_tab_prev", UiInput::Tab { backwards: true }),
                ("ui_accept", UiInput::Accept),
                ("ui_back", UiInput::Back),
            ]
            .map(|(name, event)| (input.action(name), event)),
            // The optional tab actions let a pad leave a field; the keyboard's Tab key
            // leaves it through `NativeIme` or `WebIme` whatever the bindings.
            text_controls: [
                ("ui_text_accept", UiInput::Accept),
                ("ui_text_back", UiInput::Back),
                ("ui_text_tab_next", UiInput::Tab { backwards: false }),
                ("ui_text_tab_prev", UiInput::Tab { backwards: true }),
            ]
            .map(|(name, event)| (input.action(name), event)),
            pointer: input.action("ui_pointer"),
            menu: input.context("menu"),
            text: input.context("text"),
        }
    }

    /// Activate the host's text context when editing. The caller provides game
    /// contexts to suspend and restores any unrelated context preferences.
    pub fn set_contexts(&self, input: &mut Input, editing: bool, game: &[ContextId]) {
        let text_has_controls = self.text.is_some()
            && self.text_controls[..2]
                .iter()
                .all(|(id, _)| id.0 != u32::MAX);
        if let Some(context) = self.menu {
            input.set_context(context, !editing || !text_has_controls);
        }
        if let Some(context) = self.text {
            input.set_context(context, editing);
        }
        for &context in game {
            input.set_context(context, !editing);
        }
    }

    /// While a field is edited only Accept, Back and Tab reach the UI, so a pad or a
    /// bound key can leave the field for the next or previous control.
    pub fn dispatch(&self, input: &Input, ui: &mut Ui) -> bool {
        let mut edges = input.state().get(self.pointer).edges;
        let was_editing = ui.is_editing();
        let edited = ui.editing_node();
        let mut consumed = false;
        let mut starts = input.touches_started().iter();
        let mut lifted = false;
        // Moves only matter through the edge or the sampled position after them. One by one they
        // would leave a lift without the travel that lets a list coast.
        let edges_in_order = || input.pointer_events().iter().filter(|e| e.button.is_some());
        for event in input.pointer_events() {
            if event.button.is_none() {
                if let Some(finger) = &event.touch {
                    ui.finger_passed(finger);
                }
                continue;
            }
            if let Some(finger) = &event.touch
                && finger.phase == amper_input::TouchPhase::Started
            {
                // Other fingers can dismiss the keyboard too.
                for touch in starts.by_ref() {
                    ui.finger_down(touch.position);
                    if touch.id == finger.id {
                        break;
                    }
                }
            }
            ui.set_finger(event.touch.as_ref());
            let at = event
                .position
                .map_or(UiInput::PointerLeft, UiInput::Pointer);
            consumed |= if event.button == Some((self.pointer, false)) {
                ui.input_at_lift(at)
            } else {
                ui.input(at)
            };
            if let Some((id, down)) = event.button
                && id == self.pointer
            {
                if down && edges.pressed > 0 {
                    edges.pressed -= 1;
                    consumed |= ui.input(UiInput::Press);
                } else if !down && edges.released > 0 {
                    edges.released -= 1;
                    consumed |= ui.input(UiInput::Release);
                    lifted |= event.touch.is_some();
                }
            }
        }
        // A finger that went down beside a held control dismisses nothing, also when the control
        // was let go in the same frame.
        if !lifted {
            for touch in starts {
                ui.finger_down(touch.position);
            }
        }
        ui.set_finger(input.pointer_touch());
        let cursor = input.cursor_pixels();
        if edges_in_order()
            .next_back()
            .is_none_or(|event| event.position != cursor)
        {
            consumed |= ui.input(cursor.map_or(UiInput::PointerLeft, UiInput::Pointer));
        }
        consumed |= ui.dispatch_accessibility();
        let wheel = input.wheel_pixels();
        if wheel != 0.0 {
            consumed |= ui.input(UiInput::Scroll(wheel));
        }
        // Scripted actions and non-pointer bindings use the sampled cursor.
        if edges.pressed > 0 {
            consumed |= ui.input(UiInput::Press);
        }
        if edges.released > 0 {
            consumed |= ui.input(UiInput::Release);
        }
        let editing = ui.is_editing();
        // Return belonged to the field that a tap or Tab has just left. It must not open one again,
        // nor submit the one that is edited now.
        let left = |ui: &Ui| was_editing && (!ui.is_editing() || ui.editing_node() != edited);
        for (id, event) in self.map {
            if event == UiInput::Accept && left(ui) {
                continue;
            }
            if (!editing || matches!(event, UiInput::Accept | UiInput::Back | UiInput::Tab { .. }))
                && input.state().pressed(id) > 0
            {
                consumed |= ui.input(event);
            }
        }
        if editing {
            for (id, event) in self.text_controls {
                if event == UiInput::Accept && left(ui) {
                    continue;
                }
                if input.state().pressed(id) > 0 {
                    consumed |= ui.input(event);
                }
            }
        }
        consumed
    }
}

/// One key transition as a window reports it. The window shell builds it from winit's
/// `KeyEvent`; a scripted client builds it to type through the same path.
/// Its key types are re-exported as `amper_input::keyboard`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyStroke {
    /// The key's position, which action bindings match.
    pub physical: PhysicalKey,
    /// The key under the current keyboard layout.
    pub logical: Key,
    /// The text a press produced under the layout, after any dead key. `None` for a
    /// release and for keys that produce no text.
    pub text: Option<SmolStr>,
    pub pressed: bool,
    pub repeat: bool,
}

impl KeyStroke {
    /// The press and release that type one character, with no physical key, so nothing reaches
    /// the action map.
    pub fn typed(character: char) -> [Self; 2] {
        let text = SmolStr::new(character.encode_utf8(&mut [0; 4]));
        let press = Self {
            physical: PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
            logical: Key::Character(text.clone()),
            text: Some(text),
            pressed: true,
            repeat: false,
        };
        let release = Self {
            text: None,
            pressed: false,
            ..press.clone()
        };
        [press, release]
    }

    /// A key that types `text` when pressed, such as `KeyQ` typing "a" on AZERTY.
    pub fn text(physical: KeyCode, text: &str, pressed: bool) -> Self {
        Self {
            physical: PhysicalKey::Code(physical),
            logical: Key::Character(SmolStr::new(text)),
            text: pressed.then(|| SmolStr::new(text)),
            pressed,
            repeat: false,
        }
    }

    /// A named key such as Backspace, Tab or Enter. Space types a space when pressed.
    pub fn named(physical: KeyCode, key: NamedKey, pressed: bool) -> Self {
        Self {
            physical: PhysicalKey::Code(physical),
            logical: Key::Named(key),
            text: (pressed && key == NamedKey::Space).then(|| SmolStr::new_inline(" ")),
            pressed,
            repeat: false,
        }
    }

    /// The same press repeated by the OS while the key is held.
    pub fn repeated(mut self) -> Self {
        self.repeat = true;
        self
    }

    pub fn from_event(event: &KeyEvent) -> Self {
        Self {
            physical: event.physical_key,
            logical: event.logical_key.clone(),
            text: event.text.clone(),
            pressed: event.state == ElementState::Pressed,
            repeat: event.repeat,
        }
    }
}

/// The host's clipboard. Text entry asks it only for a paste, copy or cut shortcut.
pub trait Clipboard {
    /// The clipboard's text, or `None` when it is empty, holds no text, or is unavailable.
    fn paste(&mut self) -> Option<String>;
    fn copy(&mut self, text: &str);

    /// Whether a write succeeded. Override this for a fallible clipboard so a failed
    /// cut keeps its selection. Existing providers are assumed to accept writes.
    fn try_copy(&mut self, text: &str) -> bool {
        self.copy(text);
        true
    }
}

/// No clipboard: paste types nothing and copy is dropped.
impl Clipboard for () {
    fn paste(&mut self) -> Option<String> {
        None
    }

    fn copy(&mut self, _: &str) {}

    fn try_copy(&mut self, _: &str) -> bool {
        false
    }
}

/// Text entry from winit window events: typed text, editing keys, key repeat and IME
/// composition reach the field being edited. On the web the canvas only has the keyboard
/// until `WebIme` takes it, and winit has no IME there.
pub struct NativeIme {
    modifiers: ModifiersState,
    allowed: bool,
    composing: bool,
    area: Option<Rect>,
    /// Keys still held by the action map when a field takes focus.
    passed: Vec<KeyCode>,
    /// A field had the keyboard at the last `take_keyboard`.
    editing: bool,
}

impl Default for NativeIme {
    fn default() -> Self {
        Self {
            modifiers: ModifiersState::default(),
            allowed: false,
            composing: false,
            area: None,
            // Playing must not allocate, so there is room for every key a hand holds.
            passed: Vec::with_capacity(16),
            editing: false,
        }
    }
}

impl NativeIme {
    /// Allows the window's IME while a field is edited and keeps its candidate window at
    /// the caret. Call once a frame after layout.
    pub fn sync(&mut self, window: &Window, ui: &Ui) {
        let caret = ui.caret_rect();
        let allowed = caret.is_some();
        if allowed != self.allowed {
            self.allowed = allowed;
            self.composing = false;
            self.area = None;
            window.set_ime_allowed(allowed);
        }
        if let Some(rect) = caret
            && self.area != Some(rect)
        {
            self.area = Some(rect);
            window.set_ime_cursor_area(
                PhysicalPosition::new(rect.min.x as i32, rect.min.y as i32),
                PhysicalSize::new(rect.size.x.max(1.0) as u32, rect.size.y.max(1.0) as u32),
            );
        }
    }

    /// Call once a frame after the game's UI pass. When a field starts being edited, the
    /// keys held for the game are released in the action map: their key-ups may go to the
    /// field (in a browser, to `WebIme`'s input element) and never reach it.
    pub fn take_keyboard(&mut self, ui: &Ui, input: &mut Input) {
        let editing = ui.is_editing();
        if !std::mem::replace(&mut self.editing, editing) && editing {
            input.release_keyboard();
        }
    }

    /// Forward each window event before the action map sees it. Returns true when text
    /// entry consumed it; the host then keeps it from the game's actions. Releases are
    /// never consumed, and Enter and Escape stay with the action map as Accept and Back.
    /// Paste, copy and cut shortcuts use the host's clipboard. Undo and redo shortcuts step
    /// through the field's own edits.
    pub fn event(
        &mut self,
        ui: &mut Ui,
        event: &WindowEvent,
        clipboard: &mut dyn Clipboard,
    ) -> bool {
        match event {
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
                false
            }
            WindowEvent::Ime(Ime::Preedit(text, cursor)) => {
                self.composing = !text.is_empty();
                ui.edit(ImeEdit::Preedit(text, cursor.map(|(start, _)| start)))
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                self.composing = false;
                ui.edit(ImeEdit::Commit(text))
            }
            WindowEvent::Ime(Ime::Disabled) => {
                self.composing = false;
                ui.edit(ImeEdit::Preedit("", None))
            }
            WindowEvent::KeyboardInput {
                event,
                is_synthetic,
                ..
            } => {
                if event.state == ElementState::Released {
                    self.release(event.physical_key);
                    return false;
                }
                // A synthetic press is a key already held when the window gained focus.
                if *is_synthetic {
                    self.pass(event.physical_key, false);
                    return false;
                }
                if self.stale(event.physical_key, event.repeat) {
                    return false;
                }
                let consumed =
                    ui.is_editing() && self.typed(ui, &KeyStroke::from_event(event), clipboard);
                self.pass(event.physical_key, consumed);
                consumed
            }
            _ => false,
        }
    }

    /// Apply one key to the field being edited, with the same result as `event`.
    pub fn key(&mut self, ui: &mut Ui, key: &KeyStroke, clipboard: &mut dyn Clipboard) -> bool {
        if !key.pressed {
            self.release(key.physical);
            return false;
        }
        if self.stale(key.physical, key.repeat) {
            return false;
        }
        let consumed = self.typed(ui, key, clipboard);
        self.pass(key.physical, consumed);
        consumed
    }

    fn stale(&self, key: PhysicalKey, repeat: bool) -> bool {
        repeat && matches!(key, PhysicalKey::Code(code) if self.passed.contains(&code))
    }

    fn release(&mut self, key: PhysicalKey) {
        if let PhysicalKey::Code(code) = key {
            self.passed.retain(|&held| held != code);
        }
    }

    fn pass(&mut self, key: PhysicalKey, consumed: bool) {
        if consumed {
            // A fresh press can follow a release delivered to a different window.
            self.release(key);
        } else if let PhysicalKey::Code(code) = key
            && !self.passed.contains(&code)
        {
            amper_client_core::heap_scope!(Ui);
            self.passed.push(code);
        }
    }

    fn typed(&mut self, ui: &mut Ui, key: &KeyStroke, clipboard: &mut dyn Clipboard) -> bool {
        if !ui.is_editing() {
            return false;
        }
        // The IME owns the keyboard until it commits its composition.
        if self.composing {
            return true;
        }
        let modifiers = self.modifiers;
        // AltGr arrives as Ctrl+Alt on Windows and types text rather than a shortcut.
        let shortcut = modifiers.super_key() || (modifiers.control_key() && !modifiers.alt_key());
        let extend = modifiers.shift_key();
        let caret = |direction| ImeEdit::Move { direction, extend };
        let edit = match &key.logical {
            Key::Named(NamedKey::Enter | NamedKey::Escape) => return false,
            Key::Named(NamedKey::Tab) => {
                ui.input(UiInput::Tab { backwards: extend });
                return true;
            }
            Key::Named(NamedKey::Backspace) => ImeEdit::Delete { backwards: true },
            Key::Named(NamedKey::Delete) => ImeEdit::Delete { backwards: false },
            Key::Named(key @ (NamedKey::ArrowLeft | NamedKey::ArrowRight))
                if modifiers.control_key() && !modifiers.alt_key()
                    || cfg!(target_os = "macos") && modifiers.alt_key() =>
            {
                ImeEdit::MoveWord {
                    backwards: *key == NamedKey::ArrowLeft,
                    extend,
                }
            }
            Key::Named(NamedKey::ArrowLeft) => caret(Direction::Left),
            Key::Named(NamedKey::ArrowRight) => caret(Direction::Right),
            Key::Named(NamedKey::Home | NamedKey::ArrowUp) => caret(Direction::Up),
            Key::Named(NamedKey::End | NamedKey::ArrowDown) => caret(Direction::Down),
            Key::Named(NamedKey::Paste) => return paste(ui, clipboard),
            Key::Named(NamedKey::Copy) => return copy(ui, clipboard, false),
            Key::Named(NamedKey::Cut) => return copy(ui, clipboard, true),
            Key::Named(NamedKey::Undo) => return ui.undo_edit(false),
            Key::Named(NamedKey::Redo) => return ui.undo_edit(true),
            Key::Character(c) if shortcut => {
                // Non-Latin layouts keep the shortcut on the Latin key's position.
                let is = |letter: &str, code| {
                    c.eq_ignore_ascii_case(letter)
                        || (!c.is_ascii() && key.physical == PhysicalKey::Code(code))
                };
                if is("a", KeyCode::KeyA) {
                    ImeEdit::SelectAll
                } else if is("v", KeyCode::KeyV) {
                    return paste(ui, clipboard);
                } else if is("c", KeyCode::KeyC) {
                    return copy(ui, clipboard, false);
                } else if is("x", KeyCode::KeyX) {
                    return copy(ui, clipboard, true);
                } else if is("z", KeyCode::KeyZ) {
                    return ui.undo_edit(extend);
                } else if is("y", KeyCode::KeyY) {
                    return ui.undo_edit(true);
                } else {
                    // Other shortcuts belong to the field, not to game actions.
                    return true;
                }
            }
            // A dead key starts a composition that the next key's text completes.
            Key::Dead(_) => return true,
            logical => {
                return match key
                    .text
                    .as_deref()
                    .filter(|text| !text.contains(char::is_control))
                {
                    Some(text) => {
                        ui.edit(ImeEdit::Commit(text));
                        true
                    }
                    None => matches!(logical, Key::Character(_)),
                };
            }
        };
        ui.edit(edit);
        true
    }
}

/// Types the clipboard's text as one line: control characters and line breaks are removed,
/// and the text stops at the field's byte limit.
fn paste(ui: &mut Ui, clipboard: &mut dyn Clipboard) -> bool {
    let Some(text) = clipboard.paste() else {
        return true;
    };
    let mut line = String::with_capacity(text.len().min(crate::tree::FIELD_LIMIT));
    for character in text
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
    {
        // Include the first excess character so Edit::insert reports rejection.
        line.push(character);
        if line.len() > crate::tree::FIELD_LIMIT {
            break;
        }
    }
    if !line.is_empty() {
        ui.edit(ImeEdit::Commit(&line));
    }
    true
}

/// Copies the field's selection, if it has one, and removes it for a cut.
fn copy(ui: &mut Ui, clipboard: &mut dyn Clipboard, cut: bool) -> bool {
    if ui.editing_password() {
        return true;
    }
    let Some((value, selection)) = ui.edit_value().filter(|(_, range)| !range.is_empty()) else {
        return true;
    };
    if clipboard.try_copy(&value[selection]) && cut {
        ui.edit(ImeEdit::Delete { backwards: true });
    }
    true
}

/// Whether the key belongs to an input method. Safari ends the composition before it reports the
/// Enter that accepted the word, and marks that Enter with key code 229 only.
#[cfg(target_arch = "wasm32")]
pub(crate) fn composing(key: &web_sys::KeyboardEvent) -> bool {
    key.is_composing() || key.key_code() == 229
}

/// Sends the canvas a copy of a key event another element received. Returns false when the game's
/// handler prevented the browser's own use of the key.
#[cfg(target_arch = "wasm32")]
pub(crate) fn repeat_key(canvas: &web_sys::EventTarget, key: &web_sys::KeyboardEvent) -> bool {
    use wasm_bindgen::JsCast;
    // An event has every field its init dictionary reads.
    web_sys::KeyboardEvent::new_with_keyboard_event_init_dict(
        &key.type_(),
        key.unchecked_ref::<web_sys::KeyboardEventInit>(),
    )
    .and_then(|copy| canvas.dispatch_event(&copy))
    .unwrap_or(true)
}

#[cfg(target_arch = "wasm32")]
fn function_key(key: &web_sys::KeyboardEvent) -> bool {
    key.key()
        .strip_prefix('F')
        .is_some_and(|number| number.parse::<u8>().is_ok())
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use crate::{
        tree::{TouchField, TouchTarget},
        utf16::{from_utf16, utf16_len},
    };
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use web_sys::{
        CompositionEvent, Event, FocusEvent, HtmlCanvasElement, HtmlInputElement, KeyboardEvent,
        TouchEvent,
    };

    /// Frames a field has to start being edited after a finger took the keyboard for it.
    const EARLY_FRAMES: u8 = 3;

    enum Edit {
        Preedit(String),
        Input(String, u32, u32, bool),
        Tab {
            backwards: bool,
        },
        /// Enter or Escape, tapped into the action map as Accept or Back.
        Key(KeyCode),
    }

    #[derive(Default)]
    struct Shared {
        events: RefCell<Vec<Edit>>,
        composing: Cell<bool>,
        /// The input lost focus to something other than the canvas, or got it back.
        page_focus: Cell<Option<bool>>,
        page_left: Cell<bool>,
        /// The input took the keyboard and no key has gone down since: a repeat is a key
        /// held from before, which must not type.
        stale_repeat: Cell<bool>,
        /// What a finger can land on in the last layout. Filled only where `opens_in_touch`.
        targets: RefCell<Vec<TouchTarget>>,
        /// The finger that went down on a text field.
        finger: RefCell<Option<Finger>>,
        /// The field whose text the input element holds.
        field: Cell<Option<crate::NodeRef>>,
        /// The field a finger set the element up for, until the UI edits it.
        tapped: RefCell<Option<TouchField>>,
        /// What was typed into `tapped`. `events` can still hold edits of the field before it.
        ahead: RefCell<Vec<Edit>>,
        /// Frames left in which the field a finger took the keyboard for may start being edited.
        early: Cell<u8>,
        /// The input gives up the keyboard only to take it again at once.
        refocusing: Cell<bool>,
        /// The input is being given the keyboard: the canvas has lost it, and the document does
        /// not name the input as its active element yet.
        taking: Cell<bool>,
    }

    struct Finger {
        id: i32,
        /// Where it went down, in CSS pixels.
        start: Vec2,
        field: TouchField,
    }

    fn client(touch: &web_sys::Touch) -> Vec2 {
        Vec2::new(touch.client_x() as f32, touch.client_y() as f32)
    }

    type Handler = (&'static str, Closure<dyn FnMut(Event)>);

    /// One input element for the entire canvas. Keep it for the life of the UI. While a
    /// field is edited it holds the keyboard, so the browser's layout, dead keys, IME,
    /// paste and key repeat edit it, and the field mirrors it.
    pub struct WebIme {
        input: HtmlInputElement,
        canvas: HtmlCanvasElement,
        handlers: Vec<Handler>,
        /// Listeners on the canvas, where [opens_in_touch].
        fingers: Vec<Handler>,
        shared: Rc<Shared>,
        focused: Option<crate::NodeRef>,
        /// The input element has had the keyboard since `focused` started being edited.
        held: bool,
        /// The value and UTF-16 selection last exchanged with the input element.
        mirror: String,
        batch: crate::tree::BrowserBatch,
        selection: (u32, u32),
        css_position: Option<(f64, f64)>,
    }

    impl WebIme {
        pub fn new(canvas: HtmlCanvasElement) -> Result<Self, JsValue> {
            let document = web_sys::window()
                .and_then(|w| w.document())
                .ok_or_else(|| JsValue::from_str("web UI requires a document"))?;
            let input: HtmlInputElement = document.create_element("input")?.dyn_into()?;
            input.set_type("text");
            input.set_autocomplete("off");
            // Bound queued DOM snapshots. Even a full field plus a full paste
            // and one excess scalar fit. Edit::insert enforces the byte limit.
            input.set_max_length((crate::tree::FIELD_LIMIT * 2 + 2) as i32);
            input.set_attribute("aria-label", "Game text input")?;
            input.set_attribute("tabindex", "-1")?;
            input.set_attribute("style", "position:fixed;opacity:0;pointer-events:none;z-index:-1;font-size:16px;width:1px;height:1px;")?;
            document
                .body()
                .ok_or_else(|| JsValue::from_str("web UI requires a document body"))?
                .append_child(&input)?;
            let shared = Rc::new(Shared::default());
            shared.events.borrow_mut().reserve(16);
            shared.ahead.borrow_mut().reserve(16);
            let mut ime = Self {
                input,
                canvas,
                handlers: Vec::with_capacity(11),
                fingers: Vec::new(),
                shared,
                focused: None,
                held: false,
                mirror: String::with_capacity(1024),
                batch: Default::default(),
                selection: (u32::MAX, u32::MAX),
                css_position: None,
            };
            for name in [
                "beforeinput",
                "compositionstart",
                "compositionupdate",
                "compositionend",
                "input",
                "paste",
                "select",
                "keydown",
                "keyup",
                "blur",
                "focus",
            ] {
                ime.listen(name)?;
            }
            if opens_in_touch() {
                for name in ["touchstart", "touchmove", "touchend", "touchcancel"] {
                    ime.listen_to_finger(name)?;
                }
            }
            Ok(ime)
        }

        /// Focuses the input while the browser still handles the finger that pressed a field.
        /// The UI sees that press only in its next frame, too late for [opens_in_touch]. What is
        /// typed until then waits for the pressed field. A finger that scrolls opens nothing.
        fn listen_to_finger(&mut self, name: &'static str) -> Result<(), JsValue> {
            let shared = Rc::clone(&self.shared);
            let input = self.input.clone();
            let canvas = self.canvas.clone();
            let callback = Closure::wrap(Box::new(move |event: Event| {
                let Ok(event) = event.dyn_into::<TouchEvent>() else {
                    return;
                };
                let Some(touch) = event.changed_touches().get(0) else {
                    return;
                };
                if name == "touchstart" {
                    // A second finger is no tap.
                    shared.finger.replace(None);
                    if event.touches().length() == 1 {
                        let bounds = canvas.get_bounding_client_rect();
                        let scale = |at: i32, start: f64, pixels: u32, length: f64| {
                            ((f64::from(at) - start) * f64::from(pixels) / length.max(1.)) as f32
                        };
                        let point = Vec2::new(
                            scale(touch.client_x(), bounds.x(), canvas.width(), bounds.width()),
                            scale(
                                touch.client_y(),
                                bounds.y(),
                                canvas.height(),
                                bounds.height(),
                            ),
                        );
                        let finger =
                            TouchTarget::field_at(&shared.targets.borrow(), point).map(|field| {
                                Finger {
                                    id: touch.identifier(),
                                    start: client(&touch),
                                    field: field.clone(),
                                }
                            });
                        shared.finger.replace(finger);
                    }
                    return;
                }
                let finger = shared.finger.take().filter(|finger| {
                    finger.id == touch.identifier()
                        && !TouchTarget::dragged(finger.start, client(&touch))
                });
                if name == "touchmove" {
                    shared.finger.replace(finger);
                    return;
                }
                let Some(Finger { field, .. }) = finger.filter(|_| name == "touchend") else {
                    return;
                };
                // The click made from this touch would hand the keyboard back to the canvas.
                event.prevent_default();
                // An input that already has focus opens nothing: a frame gave it, not the finger.
                // This also ends a composition in the field before.
                shared.refocusing.set(true);
                let _ = input.blur();
                shared.refocusing.set(false);
                if shared.field.get() != Some(field.node) {
                    shared.field.set(Some(field.node));
                    shared.composing.set(false);
                    shared.ahead.borrow_mut().clear();
                    // Clear the text of a password before its type changes.
                    input.set_value("");
                    input.set_type(if field.password { "password" } else { "text" });
                    input.set_value(&field.text);
                    let end = utf16_len(&field.text);
                    let _ = input.set_selection_range(end, end);
                    shared.tapped.replace(Some(field));
                }
                // The canvas blurs inside `focus`, and its handlers may run a whole frame there.
                shared.early.set(EARLY_FRAMES);
                shared.taking.set(true);
                let _ = input.focus();
                shared.taking.set(false);
            }) as Box<dyn FnMut(Event)>);
            self.canvas
                .add_event_listener_with_callback(name, callback.as_ref().unchecked_ref())?;
            self.fingers.push((name, callback));
            Ok(())
        }

        fn listen(&mut self, name: &'static str) -> Result<(), JsValue> {
            let shared = Rc::clone(&self.shared);
            let input = self.input.clone();
            let canvas = self.canvas.clone();
            let callback = Closure::wrap(Box::new(move |event: Event| {
                match name {
                    "compositionstart" => {
                        enqueue(&shared, &input, false);
                        shared.composing.set(true);
                    }
                    "compositionupdate" => {
                        if let Ok(event) = event.dyn_into::<CompositionEvent>() {
                            push(&shared, Edit::Preedit(event.data().unwrap_or_default()));
                        }
                    }
                    "compositionend" => {
                        shared.composing.set(false);
                        enqueue(&shared, &input, true);
                    }
                    "beforeinput" | "input" | "select" if !shared.composing.get() => {
                        enqueue(&shared, &input, name == "input")
                    }
                    "keyup" => {
                        if let Some(key) = event.dyn_ref::<KeyboardEvent>()
                            && function_key(key)
                        {
                            repeat_key(&canvas, key);
                        }
                    }
                    "keydown" => {
                        event.stop_propagation();
                        // A function key types nothing: it is the game's, and the field keeps
                        // the keyboard.
                        if let Some(key) = event.dyn_ref::<KeyboardEvent>()
                            && function_key(key)
                        {
                            if !repeat_key(&canvas, key) {
                                key.prevent_default();
                            }
                            return;
                        }
                        if let Ok(key) = event.dyn_into::<KeyboardEvent>()
                            && !composing(&key)
                        {
                            if !key.repeat() {
                                shared.stale_repeat.set(false);
                            } else if shared.stale_repeat.get() {
                                key.prevent_default();
                                return;
                            }
                            let edit = match key.key().as_str() {
                                "Enter" => Edit::Key(KeyCode::Enter),
                                "Escape" => Edit::Key(KeyCode::Escape),
                                "Tab" => Edit::Tab {
                                    backwards: key.shift_key(),
                                },
                                _ => return,
                            };
                            key.prevent_default();
                            if !key.repeat() || matches!(edit, Edit::Tab { .. }) {
                                push(&shared, edit);
                            }
                        }
                    }
                    "paste" => {
                        // Let the browser perform the paste and publish the resulting input.
                        event.stop_propagation();
                    }
                    "blur" if shared.refocusing.get() => {}
                    "blur" => {
                        let to_canvas = event
                            .dyn_into::<FocusEvent>()
                            .ok()
                            .and_then(|event| event.related_target())
                            .is_some_and(|target| {
                                canvas.is_same_node(target.dyn_ref::<web_sys::Node>())
                            });
                        shared.page_left.set(!to_canvas);
                        if !to_canvas {
                            shared.page_focus.set(Some(false));
                        }
                    }
                    "focus" => {
                        shared.stale_repeat.set(true);
                        if shared.page_left.replace(false) {
                            shared.page_focus.set(Some(true));
                        }
                    }
                    _ => {}
                }
            }) as Box<dyn FnMut(Event)>);
            self.input
                .add_event_listener_with_callback(name, callback.as_ref().unchecked_ref())?;
            self.handlers.push((name, callback));
            Ok(())
        }

        /// The input element, for a host that listens for the player's gestures on it.
        pub fn element(&self) -> &HtmlInputElement {
            &self.input
        }

        /// Whether the input element holds the keyboard or is just taking it. The canvas's blur
        /// when it takes the keyboard is not the page losing focus.
        pub fn has_focus(&self) -> bool {
            self.shared.taking.get()
                || self
                    .input
                    .owner_document()
                    .and_then(|document| document.active_element())
                    .is_some_and(|active| {
                        let input: &web_sys::Node = &self.input;
                        active.is_same_node(Some(input))
                    })
        }

        /// Whether the player closed the on-screen keyboard: the input lost focus to nothing at
        /// all while the page kept it. A tap on the canvas moves focus to the canvas instead.
        fn keyboard_closed(&self) -> bool {
            self.input.owner_document().is_some_and(|document| {
                document.has_focus().unwrap_or(false)
                    && document
                        .active_element()
                        .is_none_or(|active| active.tag_name() == "BODY")
            })
        }

        /// The page lost or regained focus while the input element held the keyboard,
        /// which the canvas cannot report.
        pub fn take_page_focus(&self) -> Option<bool> {
            self.shared.page_focus.take()
        }

        /// Discard snapshots captured while a modal surface covers the fields.
        pub fn discard_edits(&mut self) {
            self.shared.events.borrow_mut().clear();
            self.shared.composing.set(false);
            self.forget_tap();
            if self.input.type_() == "password" {
                // Keep the binding until sync can check whether to return the keyboard.
                self.clear_value();
            }
        }

        // Clear before changing type or handing the input to a different field. A DOM blur
        // alone is not a field change: a password manager may still be filling this field.
        fn clear_field(&mut self) {
            self.clear_value();
            self.shared.field.set(None);
            self.focused = None;
            self.held = false;
        }

        fn clear_value(&mut self) {
            self.input.set_value("");
            self.shared.composing.set(false);
            self.batch = Default::default();
            self.mirror.clear();
            self.selection = (u32::MAX, u32::MAX);
        }

        /// Drops what a finger set the element up for, so the next `sync` sets it up again for the
        /// field that is edited then.
        fn forget_tap(&mut self) {
            if self.shared.tapped.take().is_some() {
                self.shared.ahead.borrow_mut().clear();
                self.clear_field();
            }
        }

        /// The UI edits the field the finger pressed: applies what was typed since.
        fn adopt(
            &mut self,
            field: TouchField,
            ui: &mut Ui,
            input: &mut Input,
        ) -> Result<(), JsValue> {
            self.focused = Some(field.node);
            self.held = false;
            self.batch = Default::default();
            self.input.set_attribute("data-amper-ime", "true")?;
            self.input.set_attribute("aria-label", ui.editing_label())?;
            let end = utf16_len(&field.text);
            self.selection = (end, end);
            self.mirror = field.text;
            // `drain` has emptied `events`.
            self.shared.events.swap(&self.shared.ahead);
            // The game has already read this pass's actions, so the change belongs to the next one.
            ui.host_input(|ui| self.drain(ui, input));
            Ok(())
        }

        /// Drain browser edits before sampling input and dispatching the frame's UI.
        /// A press in this frame may submit the value or move focus to another field.
        pub fn begin_frame(&mut self, ui: &mut Ui, input: &mut Input) {
            ui.host_input(|ui| self.drain(ui, input));
        }

        fn drain(&mut self, ui: &mut Ui, input: &mut Input) {
            let mut events = self.shared.events.borrow_mut();
            for event in events.drain(..) {
                // Edits typed against another field's value are stale.
                let current = ui.editing_node() == self.focused;
                match event {
                    Edit::Key(code) => {
                        input.queue_key(code, true);
                        input.queue_key(code, false);
                    }
                    Edit::Tab { backwards } if current => {
                        ui.input(UiInput::Tab { backwards });
                    }
                    Edit::Preedit(text) if current => {
                        ui.edit(ImeEdit::Preedit(&text, None));
                    }
                    Edit::Input(text, start, end, changed) if current => {
                        ui.browser_input(
                            &mut self.batch,
                            &self.mirror,
                            &text,
                            (from_utf16(&text, start), from_utf16(&text, end)),
                            changed,
                        );
                        self.mirror.clear();
                        self.mirror.push_str(&text);
                        self.selection = (start, end);
                    }
                    _ => {}
                }
            }
        }

        /// After layout, move the keyboard between the field and canvas and position
        /// the IME window. Also handle queued events for hosts using sync alone.
        pub fn sync(&mut self, ui: &mut Ui, input: &mut Input) -> Result<(), JsValue> {
            self.drain(ui, input);
            if !self.fingers.is_empty() {
                ui.touch_targets(&mut self.shared.targets.borrow_mut());
                let removed = self
                    .shared
                    .tapped
                    .borrow()
                    .as_ref()
                    .is_some_and(|field| ui.node_rect(field.node).is_none());
                if removed {
                    self.shared.early.set(0);
                    self.forget_tap();
                }
            }

            // A form can reset its password without moving focus, even while
            // another control owns the keyboard or composition delays exchange.
            let focused = ui.editing_node();
            let tapped = self.shared.tapped.borrow().as_ref().map(|field| field.node);
            if tapped.is_none()
                && focused == self.focused
                && !self.mirror.is_empty()
                && ui.editing_password()
                && ui.edit_value().is_some_and(|(text, _)| text.is_empty())
            {
                self.clear_value();
            }
            if self
                .input
                .owner_document()
                .and_then(|d| d.active_element())
                .is_some_and(|e| e.has_attribute("data-amper-control"))
            {
                // Keep the control's focus, even when the form closed underneath it.
                if self.focused.is_some() && self.focused != focused && tapped.is_none() {
                    self.clear_field();
                }
                return Ok(());
            }
            let early = self.shared.early.get();
            if early > 0 {
                if focused.is_some() && (tapped.is_none() || tapped == focused) {
                    self.shared.early.set(0);
                    // The canvas gets no key-up from here on.
                    input.release_keyboard();
                } else {
                    self.shared.early.set(early - 1);
                    if early > 1 && tapped.is_some() {
                        // The element already belongs to a field the UI does not edit yet.
                        return Ok(());
                    }
                    if early == 1 {
                        // The press started no editing after all.
                        self.forget_tap();
                        if focused.is_none() && self.has_focus() {
                            self.canvas.focus()?;
                        }
                    }
                }
            }
            let tapped = self.shared.tapped.take();
            if let Some(field) = tapped {
                self.adopt(field, ui, input)?;
            }
            // Again: a Tab typed ahead has moved on.
            let focused = ui.editing_node();
            if focused != self.focused {
                self.clear_field();
                self.focused = focused;
                self.shared.field.set(focused);
                self.input.set_attribute("data-amper-ime", "true")?;
                self.input.set_attribute("aria-label", ui.editing_label())?;
                self.input.set_type(if ui.editing_password() {
                    "password"
                } else {
                    "text"
                });
                if focused.is_none() && self.has_focus() && self.shared.early.get() == 0 {
                    // Hand the keyboard back to the game.
                    self.canvas.focus()?;
                }
            }
            if focused.is_none() {
                return Ok(());
            }
            if !self.has_focus() {
                if self.held && self.keyboard_closed() {
                    // Taking the keyboard back would reopen what the player just closed.
                    ui.end_editing();
                    self.clear_field();
                    self.shared.page_left.set(false);
                    self.shared.page_focus.set(None);
                    self.canvas.focus()?;
                    return Ok(());
                }
                // Editing started, or a click on the canvas took the keyboard. The canvas
                // gets no key-up from here on, so its held keys are released now.
                input.release_keyboard();
                self.input.focus()?;
            }
            self.held = self.has_focus();
            if !self.shared.composing.get() {
                self.exchange(ui)?;
                self.batch = Default::default();
            }
            if let Some(caret) = ui.caret_rect() {
                let bounds = self.canvas.get_bounding_client_rect();
                let x = bounds.x()
                    + f64::from(caret.min.x) * bounds.width()
                        / f64::from(self.canvas.width().max(1));
                let y = bounds.y()
                    + f64::from(caret.min.y) * bounds.height()
                        / f64::from(self.canvas.height().max(1));
                if self.css_position != Some((x, y)) {
                    self.input.style().set_property("left", &format!("{x}px"))?;
                    self.input.style().set_property("top", &format!("{y}px"))?;
                    self.css_position = Some((x, y));
                }
            }
            Ok(())
        }

        /// Keeps the input element and the field in step without reading the element's
        /// value each frame: a field change (the game clearing it) goes to the element, a
        /// caret the browser moved comes back to the field.
        fn exchange(&mut self, ui: &mut Ui) -> Result<(), JsValue> {
            let Some((value, range)) = ui.edit_value() else {
                return Ok(());
            };
            let line = crate::tree::single_line(value);
            let value = line.as_ref();
            let wanted = (
                utf16_len(&value[..range.start]),
                utf16_len(&value[..range.end]),
            );
            if value != self.mirror {
                self.mirror.clear();
                self.mirror.push_str(value);
                self.input.set_value(value);
                self.input.set_selection_range(wanted.0, wanted.1)?;
                self.selection = wanted;
                return Ok(());
            }
            let browser = (
                self.input.selection_start()?.unwrap_or(0),
                self.input.selection_end()?.unwrap_or(0),
            );
            if browser != self.selection {
                let (start, end) =
                    if self.input.selection_direction()?.as_deref() == Some("backward") {
                        (browser.1, browser.0)
                    } else {
                        browser
                    };
                ui.browser_input(
                    &mut crate::tree::BrowserBatch::default(),
                    &self.mirror,
                    &self.mirror,
                    (
                        from_utf16(&self.mirror, start),
                        from_utf16(&self.mirror, end),
                    ),
                    false,
                );
                self.selection = browser;
            } else if wanted != self.selection {
                self.input.set_selection_range(wanted.0, wanted.1)?;
                self.selection = wanted;
            }
            Ok(())
        }
    }

    impl Drop for WebIme {
        fn drop(&mut self) {
            for (name, handler) in &self.handlers {
                let _ = self
                    .input
                    .remove_event_listener_with_callback(name, handler.as_ref().unchecked_ref());
            }
            for (name, handler) in &self.fingers {
                let _ = self
                    .canvas
                    .remove_event_listener_with_callback(name, handler.as_ref().unchecked_ref());
            }
            self.input.set_value("");
            self.input.remove();
        }
    }

    /// Whether the browser opens its keyboard only for a focus given while it handles a finger:
    /// Safari and every other browser on an iPhone or iPad. Only they know this property.
    fn opens_in_touch() -> bool {
        web_sys::css::supports_with_value("-webkit-touch-callout", "none").unwrap_or(false)
    }

    fn enqueue(shared: &Shared, input: &HtmlInputElement, changed: bool) {
        let start = input.selection_start().ok().flatten().unwrap_or(0);
        let end = input.selection_end().ok().flatten().unwrap_or(start);
        push(shared, Edit::Input(input.value(), start, end, changed));
    }

    fn push(shared: &Shared, value: Edit) {
        let queue = if shared.tapped.borrow().is_some() {
            &shared.ahead
        } else {
            &shared.events
        };
        let mut events = queue.borrow_mut();
        if events.len() == events.capacity() {
            events.remove(0);
        }
        events.push(value);
    }
}

#[cfg(target_arch = "wasm32")]
pub use web::WebIme;

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client_core::{DataPath, FrameTime, RigId, SocketId, Sockets};
    use glam::Vec2;
    use winit::event::TouchPhase;

    /// Moves one finger through `path` on a list of `kind`, a frame for each place, and lifts
    /// it at the last. Returns how far the first row moved up, and the values of the actions
    /// while the finger was down and when it lifted.
    fn gesture(
        kind: &str,
        momentum: bool,
        path: &[Vec2],
    ) -> (f32, Vec<Option<f32>>, Vec<Option<f32>>) {
        let rows: Vec<_> = (0..12)
            .map(|row| {
                format!(
                    r#"{{"{kind}":{{"id":"row_{row}","on":{{"activate":"pick"}},"style":{{"size":["100%",400]}}}}}}"#
                )
            })
            .collect();
        let doc = format!(
            r#"{{"screen":"rows","layer":"menu","root":{{"scroll":{{"momentum":{momentum},"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"style":{{"size":["100%","auto"]}},"children":[{}]}}}}]}}}}}}"#,
            rows.join(",")
        );
        let mut ui = Ui::default();
        let screen = ui
            .load_screen(&DataPath::from_bytes("rows.json", doc.into_bytes(), 0))
            .unwrap();
        ui.push(screen);
        ui.layout([1280, 720]);
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "actions.json",
                &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..],
                0,
            ))
            .unwrap();
        let actions = MenuActions::new(&input);
        actions.set_contexts(&mut input, false, &[]);
        let top = |ui: &Ui| {
            let row = ui.node(screen, "row_0").unwrap();
            ui.node_rect(row).unwrap().min.y
        };
        let before = top(&ui);
        let mut frame = |ui: &mut Ui, phase, at| {
            input.queue_touch(7, phase, at);
            input.sample(FrameTime::default());
            actions.dispatch(&input, ui);
            ui.layout([1280, 720]);
        };
        let values = |ui: &Ui| ui.actions().iter().map(|a| a.value).collect::<Vec<_>>();
        let mut down = Vec::new();
        for (i, &at) in path.iter().enumerate() {
            let phase = if i == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            };
            frame(&mut ui, phase, at);
            down = values(&ui);
        }
        frame(&mut ui, TouchPhase::Ended, *path.last().unwrap());
        (before - top(&ui), down, values(&ui))
    }

    #[test]
    fn rapid_taps_release_only_the_button_under_the_lifting_finger() {
        use TouchPhase::*;
        let mut ui = Ui::default();
        let screen = ui.load_screen(&DataPath::from_bytes(
            "buttons.json",
            &br#"{"screen":"buttons","layer":"menu","root":{"box":{"style":{"flex":"column"},"children":[
                {"button":{"id":"a","on":{"activate":"first"},"style":{"size":[200,80]}}},
                {"button":{"id":"b","on":{"activate":"second"},"style":{"size":[200,80]}}}
            ]}}}"#[..], 0)).unwrap();
        ui.push(screen);
        ui.layout([1280, 720]);
        let [a, b] =
            ["a", "b"].map(|id| ui.node_rect(ui.node(screen, id).unwrap()).unwrap().center());
        let mut input = Input::default();
        input.load_actions(&DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..], 0)).unwrap();
        let actions = MenuActions::new(&input);
        let mut frame = |events: &[(u64, TouchPhase, Vec2)]| {
            ui.clear_actions();
            for &(id, phase, position) in events {
                input.queue_touch(id, phase, position);
            }
            input.sample(FrameTime::default());
            actions.dispatch(&input, &mut ui);
            ui.actions()
                .iter()
                .map(|action| action.pointer.unwrap())
                .collect::<Vec<_>>()
        };
        assert!(frame(&[(1, Started, a)]).is_empty());
        assert_eq!(frame(&[(1, Ended, a), (2, Started, b)]), [a]);
        assert_eq!(frame(&[(2, Ended, b)]), [b]);
        assert_eq!(
            frame(&[
                (1, Started, a),
                (1, Cancelled, a),
                (1, Started, b),
                (1, Ended, b),
                (1, Started, a),
                (1, Ended, a),
            ]),
            [b, a]
        );
        assert!(frame(&[]).is_empty());
    }

    #[test]
    fn a_finger_scrolls_along_a_list_and_presses_a_row_only_when_it_stays() {
        let start = Vec2::new(200., 60.);
        let up = |pixels: f32| start - Vec2::new(0., pixels);
        for momentum in [false, true] {
            let button = |path: &[Vec2]| {
                let (moved, down, lifted) = gesture("button", momentum, path);
                assert!(down.is_empty(), "nothing is pressed on touch");
                (moved, lifted.len())
            };
            assert_eq!(button(&[start]), (0., 1), "a tap");
            assert_eq!(button(&[start, up(6.)]), (0., 1), "a shaky tap");
            let (moved, pressed) = button(&[start, up(6.), up(30.), up(50.)]);
            assert_eq!(pressed, 0, "a drag presses nothing");
            assert!((moved - 44.).abs() < 1.5, "the row follows: {moved}");
            let sideways = start + Vec2::new(30., 4.);
            assert_eq!(button(&[start, sideways]), (0., 1), "sideways");
        }
    }

    struct NoRigs;
    impl Sockets for NoRigs {
        fn socket(&self, _: RigId, _: SocketId) -> Option<glam::Affine3A> {
            None
        }
        fn root(&self, _: RigId) -> Option<glam::Affine3A> {
            None
        }
    }

    /// A screen under fingers, with a host that takes the keyboard's room off the bottom while a
    /// field is edited, as an iPhone does.
    struct Phone {
        ui: Ui,
        screen: crate::ScreenId,
        input: Input,
        actions: MenuActions,
        now: f64,
    }

    impl Phone {
        fn new(root: &str) -> Self {
            let mut ui = Ui::default();
            ui.load_font(&crate::test_font("Inter-Regular.ttf"))
                .unwrap();
            let doc = format!(r#"{{"screen":"form","layer":"menu","root":{root}}}"#);
            let screen = ui
                .load_screen(&DataPath::from_bytes("form.json", doc.into_bytes(), 0))
                .unwrap();
            ui.push(screen);
            let mut input = Input::default();
            input
                .load_actions(&DataPath::from_bytes(
                    "actions.json",
                    &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..],
                    0,
                ))
                .unwrap();
            let actions = MenuActions::new(&input);
            let mut phone = Self {
                ui,
                screen,
                input,
                actions,
                now: 0.,
            };
            phone.layout();
            phone
        }

        fn layout(&mut self) {
            self.ui.set_safe_area(crate::SafeArea {
                bottom: if self.ui.is_editing() { 300. } else { 0. },
                ..crate::SafeArea::ZERO
            });
            self.ui.layout([1280, 720]);
        }

        fn edit(&mut self, name: &str) {
            self.ui.focus(self.ui.node(self.screen, name).unwrap());
            self.layout();
            assert!(self.ui.is_editing());
        }

        fn at(&self, name: &str) -> Vec2 {
            let node = self.ui.node(self.screen, name).unwrap();
            self.ui.node_rect(node).unwrap().center()
        }

        /// One frame with these events. Returns how many actions it fired.
        fn frame(&mut self, events: &[(u64, TouchPhase, Vec2)]) -> usize {
            for &(id, phase, at) in events {
                self.input.queue_touch(id, phase, at);
            }
            self.now += 1. / 60.;
            let time = FrameTime {
                now: self.now,
                dt: 1. / 60.,
                ..FrameTime::default()
            };
            self.input.sample(time);
            self.ui.clear_actions();
            self.actions.dispatch(&self.input, &mut self.ui);
            self.ui.update(time, &NoRigs, glam::Mat4::IDENTITY);
            self.layout();
            self.ui.actions().len()
        }
    }

    const CENTRED: &str = r#"{"box":{"style":{"size":["100%","100%"],"flex":"column","align":"center","justify":"center"},"children":[
        {"text_input":{"id":"pass","password":true,"style":{"size":[400,80]}}},
        {"button":{"id":"go","on":{"activate":"go"},"style":{"size":[400,80]}}}]}}"#;

    #[test]
    fn a_tap_presses_its_button_although_the_keyboard_closes() {
        use TouchPhase::{Ended, Started};
        let mut phone = Phone::new(CENTRED);
        phone.edit("pass");
        let go = phone.at("go");
        assert_eq!(phone.frame(&[(1, Started, go)]), 0);
        for _ in 0..3 {
            assert_eq!(phone.frame(&[]), 0);
        }
        assert!(phone.ui.is_editing(), "the finger has not lifted");
        assert_eq!(phone.frame(&[(1, Ended, go)]), 1);
        assert!(!phone.ui.is_editing());
        assert!(
            phone.at("go").y > go.y + 100.,
            "the form moves after the tap"
        );

        // The mouse moves the focus with its press, once the frame of the lift is over.
        phone.edit("pass");
        phone.frame(&[]);
        phone.ui.input(UiInput::Pointer(go));
        phone.ui.input(UiInput::Press);
        assert!(!phone.ui.is_editing());
    }

    #[test]
    fn a_game_that_sends_its_own_touches_gets_the_first_tap() {
        let mut phone = Phone::new(CENTRED);
        phone.edit("pass");
        let go = phone.at("go");
        phone.ui.clear_actions();
        phone.ui.touch_started(go);
        phone.ui.input(UiInput::Pointer(go));
        phone.ui.input(UiInput::Press);
        phone.layout();
        assert!(phone.ui.is_editing(), "the finger has not lifted");
        phone.ui.input(UiInput::Release);
        assert_eq!(phone.ui.actions().len(), 1);
        assert!(!phone.ui.is_editing());

        // The next press there is a mouse's.
        phone.edit("pass");
        phone.ui.input(UiInput::Pointer(go));
        phone.ui.input(UiInput::Press);
        assert!(!phone.ui.is_editing());
    }

    #[test]
    fn a_lift_leaves_the_focus_that_the_game_moved_during_the_press() {
        use TouchPhase::{Ended, Started};
        let mut phone = Phone::new(CENTRED);
        let go = phone.at("go");
        phone.frame(&[(1, Started, go)]);
        let pass = phone.ui.node(phone.screen, "pass").unwrap();
        phone.ui.focus(pass);
        assert!(phone.ui.is_editing());
        phone.frame(&[(1, Ended, go)]);
        assert!(phone.ui.is_editing(), "the game's choice stays");
    }

    #[test]
    fn a_lift_leaves_the_focus_that_a_key_moved_during_the_press() {
        use TouchPhase::{Ended, Started};
        let mut phone = Phone::new(CENTRED);
        phone.edit("pass");
        let go = phone.at("go");
        phone.frame(&[(1, Started, go)]);
        for backwards in [false, true] {
            assert!(phone.ui.input(UiInput::Tab { backwards }));
        }
        assert!(phone.ui.is_editing());
        phone.frame(&[(1, Ended, go)]);
        assert!(phone.ui.is_editing(), "the field that Tab chose");
    }

    #[test]
    fn a_second_finger_in_the_frame_of_the_lift_leaves_the_field_open() {
        use TouchPhase::{Ended, Started};
        let empty = Vec2::splat(10.);
        let mut phone = Phone::new(CENTRED);
        let pass = phone.at("pass");
        phone.frame(&[(1, Started, pass)]);
        phone.frame(&[(2, Started, empty), (1, Ended, pass)]);
        assert!(phone.ui.is_editing());
        phone.frame(&[(2, Ended, empty)]);
        phone.frame(&[(3, Started, empty)]);
        assert!(!phone.ui.is_editing(), "a finger of its own closes it");
    }

    #[test]
    fn a_second_finger_closes_the_keyboard_only_when_no_control_is_held() {
        use TouchPhase::{Ended, Started};
        let empty = Vec2::splat(10.);
        let mut phone = Phone::new(CENTRED);
        phone.edit("pass");
        let go = phone.at("go");
        phone.frame(&[(1, Started, go)]);
        phone.frame(&[(2, Started, empty)]);
        phone.frame(&[(2, Ended, empty)]);
        assert!(phone.ui.is_editing());
        assert_eq!(phone.frame(&[(1, Ended, go)]), 1);

        phone.edit("pass");
        phone.frame(&[(1, Started, empty)]);
        assert!(!phone.ui.is_editing(), "beside every control");
    }

    #[test]
    fn a_finger_that_scrolls_leaves_the_focus_and_the_keyboard() {
        use TouchPhase::{Ended, Moved, Started};
        let mut phone = Phone::new(
            r#"{"scroll":{"style":{"size":["100%","100%"]},"children":[{"box":{"style":{"size":["100%","auto"],"flex":"column"},"children":[
                {"text_input":{"id":"name","style":{"size":[800,300]}}},
                {"button":{"id":"go","on":{"activate":"go"},"style":{"size":[800,300]}}},
                {"box":{"style":{"size":[800,4000],"shrink":0}}}]}}]}}"#,
        );
        for (start, editing) in [("name", false), ("go", true)] {
            if editing {
                phone.edit("name");
            }
            let (before, mut at) = (phone.at(start).y, phone.at(start));
            phone.frame(&[(1, Started, at)]);
            for step in [6., 24., 20.] {
                assert_eq!(phone.ui.is_editing(), editing, "{start}");
                at.y -= step;
                phone.frame(&[(1, Moved, at)]);
            }
            assert_eq!(phone.frame(&[(1, Ended, at)]), 0);
            assert_eq!(phone.ui.is_editing(), editing, "{start}");
            assert!(phone.at(start).y < before - 30., "{start} did not scroll");
        }
        phone.ui.end_editing();
        phone.layout();
        let name = phone.at("name");
        phone.frame(&[(1, Started, name)]);
        assert!(!phone.ui.is_editing(), "the finger may still scroll");
        phone.frame(&[(1, Ended, name)]);
        assert!(phone.ui.is_editing(), "a tap edits the field");
    }

    #[test]
    fn a_disabled_row_or_list_scrolls_what_is_around_it_and_complains_only_about_a_tap() {
        let buy = r#"{"button":{"id":"buy","enabled":false,"on":{"activate":"buy"},"sounds":{"error":{"sound":"no"}},"style":{"size":[800,300],"shrink":0}}}"#;
        let inner = format!(
            r#"{{"scroll":{{"enabled":false,"style":{{"size":[800,400],"shrink":0}},"children":[{{"box":{{"style":{{"size":["100%","auto"],"flex":"column"}},"children":[{buy},{{"box":{{"style":{{"size":[800,900],"shrink":0}}}}}}]}}}}]}}}}"#
        );
        for first in [buy, inner.as_str()] {
            complains_only_about_a_tap(first);
        }
    }

    /// `first` is the first thing in a list and holds the disabled button `buy`.
    fn complains_only_about_a_tap(first: &str) {
        use TouchPhase::{Ended, Moved, Started};
        let mut phone = Phone::new(&format!(
            r#"{{"scroll":{{"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"style":{{"size":["100%","auto"],"flex":"column"}},"children":[
                {first},
                {{"box":{{"style":{{"size":[800,4000],"shrink":0}}}}}}]}}}}]}}}}"#
        ));
        let sounds = |phone: &mut Phone| {
            let mut count = 0;
            phone.ui.drain_sounds(0., |_, _, _, _| count += 1);
            count
        };
        let start = phone.at("buy");
        let mut fired = phone.frame(&[(1, Started, start)]);
        for up in [20., 40.] {
            fired += phone.frame(&[(1, Moved, start - Vec2::new(0., up))]);
        }
        fired += phone.frame(&[(1, Ended, start - Vec2::new(0., 40.))]);
        assert!(phone.at("buy").y < start.y - 30., "the list follows");
        assert_eq!((fired, sounds(&mut phone)), (0, 0));

        let at = phone.at("buy");
        fired = phone.frame(&[(1, Started, at)]) + phone.frame(&[(1, Ended, at)]);
        assert_eq!((fired, sounds(&mut phone)), (0, 1));
    }

    #[test]
    fn a_finger_that_stops_a_coasting_list_presses_nothing() {
        use TouchPhase::{Ended, Moved, Started};
        let rows: Vec<_> = (0..40)
            .map(
                |_| r#"{"button":{"on":{"activate":"buy"},"style":{"size":[800,300],"shrink":0}}}"#,
            )
            .collect();
        let mut phone = Phone::new(&format!(
            r#"{{"scroll":{{"momentum":true,"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"id":"rows","style":{{"size":["100%","auto"],"flex":"column"}},"children":[{}]}}}}]}}}}"#,
            rows.join(",")
        ));
        let at = |y| Vec2::new(100., y);
        phone.frame(&[(1, Started, at(400.))]);
        phone.frame(&[(1, Moved, at(360.))]);
        phone.frame(&[(1, Moved, at(320.)), (1, Ended, at(320.))]);
        let lifted = phone.at("rows").y;
        phone.frame(&[]);
        assert!(phone.at("rows").y < lifted - 5., "the list coasts");

        let mut fired = phone.frame(&[(1, Started, at(320.))]);
        let stopped = phone.at("rows").y;
        fired += phone.frame(&[]);
        fired += phone.frame(&[(1, Ended, at(320.))]);
        fired += phone.frame(&[]);
        assert_eq!((fired, phone.at("rows").y), (0, stopped));

        phone.frame(&[(1, Started, at(320.))]);
        assert_eq!(phone.frame(&[(1, Ended, at(320.))]), 1, "the next tap");
    }

    #[test]
    fn a_coasting_list_rests_when_its_screen_opens_again_or_a_row_is_focused() {
        use TouchPhase::{Ended, Moved, Started};
        let row = r#"{"button":{"on":{"activate":"buy"},"style":{"size":[800,300],"shrink":0}}}"#;
        let last = row.replacen(r#""on""#, r#""id":"last","on""#, 1);
        let rows = [row; 39].join(",");
        let at = |y| Vec2::new(100., y);
        for reopened in [true, false] {
            let mut phone = Phone::new(&format!(
                r#"{{"scroll":{{"momentum":true,"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"id":"rows","style":{{"size":["100%","auto"],"flex":"column"}},"children":[{rows},{last}]}}}}]}}}}"#
            ));
            // Pulled down at the end of the list, so that it coasts away from the last row.
            let row = phone.ui.node(phone.screen, "last").unwrap();
            phone.ui.focus(row);
            phone.frame(&[]);
            phone.frame(&[(1, Started, at(300.))]);
            phone.frame(&[(1, Moved, at(500.))]);
            phone.frame(&[(1, Moved, at(700.)), (1, Ended, at(700.))]);
            let lifted = phone.at("rows").y;
            phone.frame(&[]);
            assert!(phone.at("rows").y > lifted + 5., "the list coasts");

            if reopened {
                phone.ui.pop(crate::LayerName::Menu);
                phone.ui.push(phone.screen);
            }
            phone.ui.focus(row);
            phone.layout();
            let shown = phone.at("rows").y;
            for _ in 0..30 {
                phone.frame(&[]);
            }
            assert_eq!(phone.at("rows").y, shown);
            let place = phone.at("last");
            assert!((0. ..720.).contains(&place.y), "{place}");
            phone.frame(&[(1, Started, place)]);
            assert_eq!(phone.frame(&[(1, Ended, place)]), 1);
        }
    }

    #[test]
    fn a_finger_on_a_list_inside_a_coasting_page_stops_the_page() {
        use TouchPhase::{Ended, Moved, Started};
        let row = r#"{"button":{"on":{"activate":"buy"},"style":{"size":[800,300],"shrink":0}}}"#;
        let mut phone = Phone::new(&format!(
            r#"{{"scroll":{{"momentum":true,"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"id":"page","style":{{"size":["100%","auto"],"flex":"column"}},"children":[
                {row},
                {{"scroll":{{"style":{{"size":[800,600],"shrink":0}},"children":[{{"box":{{"style":{{"size":["100%","auto"],"flex":"column"}},"children":[{row},{row},{row}]}}}}]}}}},
                {{"box":{{"style":{{"size":[800,4000],"shrink":0}}}}}}]}}}}]}}}}"#
        ));
        let at = |y| Vec2::new(100., y);
        phone.frame(&[(1, Started, at(130.))]);
        phone.frame(&[(1, Moved, at(90.))]);
        phone.frame(&[(1, Moved, at(50.)), (1, Ended, at(50.))]);
        phone.frame(&[]);

        // One of the inner rows is under the finger, at rest itself.
        let mut fired = phone.frame(&[(1, Started, at(200.))]);
        let stopped = phone.at("page").y;
        fired += phone.frame(&[]);
        fired += phone.frame(&[(1, Ended, at(200.))]);
        assert_eq!((fired, phone.at("page").y), (0, stopped));
        phone.frame(&[(1, Started, at(200.))]);
        assert_eq!(phone.frame(&[(1, Ended, at(200.))]), 1, "the next tap");
    }

    #[test]
    fn a_field_in_a_coasting_list_opens_no_keyboard() {
        use TouchPhase::{Ended, Moved, Started};
        let mut phone = Phone::new(
            r#"{"scroll":{"momentum":true,"style":{"size":["100%","100%"]},"children":[{"box":{"style":{"size":["100%","auto"],"flex":"column"},"children":[
                {"box":{"style":{"size":[800,1000],"shrink":0}}},
                {"text_input":{"id":"name","style":{"size":[800,300],"shrink":0}}},
                {"box":{"style":{"size":[800,4000],"shrink":0}}}]}}]}}"#,
        );
        let at = |y| Vec2::new(100., y);
        let field = |phone: &Phone| {
            let mut targets = Vec::new();
            phone.ui.touch_targets(&mut targets);
            crate::tree::TouchTarget::field_at(&targets, phone.at("name")).is_some()
        };
        assert!(field(&phone));
        phone.frame(&[(1, Started, at(400.))]);
        phone.frame(&[(1, Moved, at(360.))]);
        phone.frame(&[(1, Moved, at(320.)), (1, Ended, at(320.))]);
        phone.frame(&[]);
        assert!(!field(&phone), "the list coasts");
        for _ in 0..60 {
            phone.frame(&[]);
        }
        assert!(field(&phone), "the list rests");
    }

    /// Swipes 240 pixels up in a fifth of a second, rests for `rest` frames and lifts. Returns how
    /// far the list coasted after the lift.
    fn swipe(rate: f64, rest: usize) -> f32 {
        let mut ui = Ui::default();
        let screen = ui.load_screen(&DataPath::from_bytes(
            "list.json",
            &br#"{"screen":"list","layer":"menu","root":{"scroll":{"momentum":true,"style":{"size":[1000,1000]},"children":[
                {"box":{"id":"long","style":{"size":[1000,9000],"shrink":0}}}
            ]}}}"#[..], 0)).unwrap();
        ui.push(screen);
        ui.layout([1280, 720]);
        let mut input = Input::default();
        input.load_actions(&DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..], 0)).unwrap();
        let actions = MenuActions::new(&input);
        let mut index = 0;
        let mut frame = |events: &[(TouchPhase, f32)]| {
            for &(phase, y) in events {
                input.queue_touch(1, phase, Vec2::new(50., y));
            }
            index += 1;
            let time = FrameTime {
                now: f64::from(index) / rate,
                dt: (1. / rate) as f32,
                ..FrameTime::default()
            };
            input.sample(time);
            actions.dispatch(&input, &mut ui);
            ui.update(time, &NoRigs, glam::Mat4::IDENTITY);
            ui.layout([1280, 720]);
            ui.node_rect(ui.node(screen, "long").unwrap())
                .unwrap()
                .min
                .y
        };
        let moves = (rate / 5.).round() as usize;
        let at = |step: usize| 400. - 240. * step as f32 / moves as f32;
        frame(&[(TouchPhase::Started, at(0))]);
        let mut top = 0.;
        for step in 1..moves {
            top = frame(&[(TouchPhase::Moved, at(step))]);
        }
        // The list follows the finger through the last move.
        let let_go = top - 240. / moves as f32;
        let last = (TouchPhase::Moved, at(moves));
        let lift = (TouchPhase::Ended, at(moves));
        if rest == 0 {
            frame(&[last, lift]);
        } else {
            frame(&[last]);
            for _ in 1..rest {
                frame(&[]);
            }
            frame(&[lift]);
        }
        for _ in 0..rate as usize * 2 {
            top = frame(&[]);
        }
        let_go - top
    }

    #[test]
    fn a_swipe_coasts_as_far_at_every_frame_rate() {
        // 1,200 pixels a second carry a list 1,200 / 9 pixels.
        for rate in [10., 15., 30., 60., 120.] {
            for rest in [0, 1] {
                let far = swipe(rate, rest);
                assert!(
                    (far - 133.).abs() < 14.,
                    "{far} at {rate}, lifted {rest} frames after the last move"
                );
            }
            // On a slow frame rate 0.2 s is no more than the frame the lift may take.
            let rested = ((rate / 5.) as usize).max(3);
            let far = swipe(rate, rested);
            assert!(far.abs() < 1.5, "{far} after a rest at {rate}");
        }
    }

    #[test]
    fn a_list_coasts_when_the_last_move_and_the_lift_share_a_frame() {
        let mut ui = Ui::default();
        let screen = ui.load_screen(&DataPath::from_bytes(
            "list.json",
            &br#"{"screen":"list","layer":"menu","root":{"scroll":{"momentum":true,"style":{"size":[1000,1000]},"children":[
                {"box":{"id":"long","style":{"size":[1000,9000]}}}
            ]}}}"#[..], 0)).unwrap();
        ui.push(screen);
        ui.layout([1280, 720]);
        let mut input = Input::default();
        input.load_actions(&DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"menu":{"actions":{"ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#[..], 0)).unwrap();
        let actions = MenuActions::new(&input);
        let mut frame = |now: f64, events: &[(TouchPhase, f32)]| {
            for &(phase, y) in events {
                input.queue_touch(1, phase, Vec2::new(50., y));
            }
            let time = FrameTime {
                now,
                dt: 1. / 60.,
                ..FrameTime::default()
            };
            input.sample(time);
            actions.dispatch(&input, &mut ui);
            ui.layout([1280, 720]);
            ui.update(time, &NoRigs, glam::Mat4::IDENTITY);
            ui.layout([1280, 720]);
            ui.node_rect(ui.node(screen, "long").unwrap())
                .unwrap()
                .min
                .y
        };
        frame(0., &[(TouchPhase::Started, 90.)]);
        frame(1. / 60., &[(TouchPhase::Moved, 60.)]);
        let lifted = frame(
            2. / 60.,
            &[(TouchPhase::Moved, 30.), (TouchPhase::Ended, 30.)],
        );
        let later = (3..13).fold(0., |_, i| frame(f64::from(i) / 60., &[]));
        assert!(
            later < lifted - 5.,
            "the list stopped at {later}, lifted at {lifted}"
        );
    }

    #[test]
    fn return_never_submits_the_field_that_a_tap_opens_in_the_same_frame() {
        let mouse = r#""ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}"#;
        let enter =
            r#"{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]}"#;
        let escape =
            r#"{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]}"#;
        let menu = format!(r#"{{"menu":{{"actions":{{{mouse},"ui_accept":{enter}}}}}}}"#);
        let text = format!(
            r#"{{"pointer":{{"actions":{{{mouse}}}}},"menu":{{"actions":{{"ui_accept":{enter}}}}},"text":{{"active":false,"actions":{{"ui_text_accept":{enter},"ui_text_back":{escape}}}}}}}"#
        );
        for contexts in [menu, text] {
            let mut phone = Phone::new(
                r#"{"box":{"style":{"flex":"column"},"children":[
                {"text_input":{"id":"a","on":{"submit":"send_a"},"style":{"size":[400,80]}}},
                {"text_input":{"id":"b","on":{"submit":"send_b"},"style":{"size":[400,80]}}}]}}"#,
            );
            let doc = format!(r#"{{"contexts":{contexts}}}"#);
            phone
                .input
                .load_actions(&DataPath::from_bytes(
                    "actions.json",
                    doc.clone().into_bytes(),
                    0,
                ))
                .unwrap();
            phone.actions = MenuActions::new(&phone.input);
            phone.edit("a");
            phone.actions.set_contexts(&mut phone.input, true, &[]);
            phone.frame(&[]);
            let submit = |phone: &mut Phone, tap: Option<Vec2>| {
                phone.input.queue_key(KeyCode::Enter, true);
                phone.input.queue_key(KeyCode::Enter, false);
                match tap {
                    Some(at) => {
                        phone.frame(&[(1, TouchPhase::Started, at), (1, TouchPhase::Ended, at)])
                    }
                    None => phone.frame(&[]),
                };
                let ui = &phone.ui;
                ui.actions()
                    .iter()
                    .map(|action| ui.action_name(action.name).unwrap().to_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(submit(&mut phone, None), ["send_a"], "{doc}");
            let b = phone.at("b");
            assert!(submit(&mut phone, Some(b)).is_empty(), "{doc}");
            assert_eq!(phone.ui.editing_node(), phone.ui.node(phone.screen, "b"));
            assert_eq!(submit(&mut phone, None), ["send_b"], "{doc}");
        }
    }

    #[test]
    fn return_never_submits_the_field_that_tab_opens_in_the_same_frame() {
        let key = |name: &str| {
            format!(
                r#"{{"kind":"button","bindings":[{{"device":"keyboard_mouse","control":"{name}"}}]}}"#
            )
        };
        let doc = format!(
            r#"{{"contexts":{{"menu":{{"actions":{{"ui_accept":{},"ui_tab_next":{}}}}}}}}}"#,
            key("Enter"),
            key("F6")
        );
        let mut phone = Phone::new(
            r#"{"box":{"style":{"flex":"column"},"children":[
            {"text_input":{"id":"a","on":{"submit":"send_a"},"style":{"size":[400,80]}}},
            {"text_input":{"id":"b","on":{"submit":"send_b"},"style":{"size":[400,80]}}}]}}"#,
        );
        phone
            .input
            .load_actions(&DataPath::from_bytes("actions.json", doc.into_bytes(), 0))
            .unwrap();
        phone.actions = MenuActions::new(&phone.input);
        phone.edit("a");
        for code in [KeyCode::F6, KeyCode::Enter] {
            phone.input.queue_key(code, true);
            phone.input.queue_key(code, false);
        }
        assert_eq!(phone.frame(&[]), 0);
        assert_eq!(phone.ui.editing_node(), phone.ui.node(phone.screen, "b"));
    }

    #[test]
    fn a_swipe_that_returns_to_its_button_presses_nothing_however_its_events_share_frames() {
        use TouchPhase::{Ended, Moved, Started};
        let row = r#"{"button":{"on":{"activate":"buy"},"style":{"size":[800,300],"shrink":0}}}"#;
        let start = Vec2::new(100., 150.);
        let there_and_back = |way: Vec2, end: Vec2| {
            [
                (1, Started, start),
                (1, Moved, start + way * 0.5),
                (1, Moved, start + way),
                (1, Moved, end),
                (1, Ended, end),
            ]
        };
        for momentum in [false, true] {
            let fired = |events: &[(u64, TouchPhase, Vec2)], cut: usize| {
                let mut phone = Phone::new(&format!(
                    r#"{{"scroll":{{"momentum":{momentum},"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"style":{{"size":["100%","auto"],"flex":"column"}},"children":[{row},{row},{row},{row},{row},{row},{row},{row}]}}}}]}}}}"#
                ));
                phone.frame(&events[..cut]) + phone.frame(&events[cut..]) + phone.frame(&[])
            };
            let mut wrong = Vec::new();
            for end in [start, start + Vec2::new(4., 2.)] {
                let swipe = there_and_back(Vec2::new(0., -40.), end);
                let tapped = there_and_back(Vec2::new(0., -6.), end);
                let sideways = there_and_back(Vec2::new(-40., 0.), end);
                for cut in 0..swipe.len() {
                    if fired(&swipe, cut) != 0 {
                        wrong.push((end, cut));
                    }
                    assert_eq!(fired(&tapped, cut), 1, "a shaky tap, cut at {cut}");
                    assert_eq!(fired(&sideways, cut), 1, "sideways, cut at {cut}");
                }
            }
            assert!(wrong.is_empty(), "bought with a swipe: {wrong:?}");
        }
    }

    #[test]
    fn a_swipe_that_ends_beside_its_start_leaves_the_control_alone() {
        use TouchPhase::{Ended, Moved, Started};
        let start = Vec2::new(100., 150.);
        // Up and back, then lifted a little to the side.
        let swipe = [
            (1, Started, start),
            (1, Moved, start - Vec2::new(0., 20.)),
            (1, Moved, start - Vec2::new(0., 40.)),
            (1, Moved, start + Vec2::new(12., 0.)),
            (1, Ended, start + Vec2::new(12., 0.)),
        ];
        // Sideways first, then along the list to its end.
        let turned = [
            (1, Started, start),
            (1, Moved, start + Vec2::new(12., 0.)),
            (1, Moved, start + Vec2::new(12., -60.)),
            (1, Ended, start + Vec2::new(12., -60.)),
        ];
        for kind in ["button", "slider"] {
            let row = format!(
                r#"{{"{kind}":{{"on":{{"activate":"used"}},"style":{{"size":[800,300],"shrink":0}}}}}}"#
            );
            let used = |frames: &[&[(u64, TouchPhase, Vec2)]]| {
                let mut phone = Phone::new(&format!(
                    r#"{{"scroll":{{"style":{{"size":["100%","100%"]}},"children":[{{"box":{{"style":{{"size":["100%","auto"],"flex":"column"}},"children":[{}]}}}}]}}}}"#,
                    [row.as_str(); 8].join(",")
                ));
                frames
                    .iter()
                    .map(|events| phone.frame(events))
                    .sum::<usize>()
            };
            for cut in 0..swipe.len() {
                let frames = [&swipe[..cut], &swipe[cut..], &[]];
                assert_eq!(used(&frames), 0, "{kind}, cut at {cut}");
            }
            assert_eq!(used(&[&turned]), 0, "{kind}");
        }
    }

    #[test]
    fn a_list_coasts_when_the_lift_comes_a_frame_after_the_last_move() {
        use TouchPhase::{Ended, Moved, Started};
        // How far the list goes on after the lift, with `rest` frames in which the finger stays.
        let coasts = |rest: usize, aside: f32| {
            let mut phone = Phone::new(
                r#"{"scroll":{"momentum":true,"style":{"size":["100%","100%"]},"children":[
                {"box":{"id":"long","style":{"size":["100%",9000],"shrink":0}}}]}}"#,
            );
            let at = |y| Vec2::new(50., y);
            phone.frame(&[(1, Started, at(400.))]);
            phone.frame(&[(1, Moved, at(370.))]);
            phone.frame(&[(1, Moved, at(340.))]);
            for _ in 0..rest {
                phone.frame(&[]);
            }
            phone.frame(&[(1, Ended, at(340.) + Vec2::new(aside, 0.))]);
            let lifted = phone.at("long").y;
            for _ in 0..10 {
                phone.frame(&[]);
            }
            lifted - phone.at("long").y
        };
        for aside in [0., 1.] {
            assert_eq!(coasts(1, aside), 0., "a finger that rests stops the list");
            assert!(coasts(0, aside) > 5., "the list stopped with the lift");
        }
    }

    #[test]
    fn a_list_coasts_when_the_mouse_lets_go_a_pixel_aside() {
        use winit::event::{DeviceId, MouseButton};
        for turn in [0, 90] {
            let mut phone = Phone::new(&format!(
                r#"{{"scroll":{{"momentum":true,"style":{{"size":[1000,1000],"rotate":{turn}}},"children":[
                {{"box":{{"id":"long","style":{{"size":["100%",9000],"shrink":0}}}}}}]}}}}"#
            ));
            // Along the list, and across it.
            let (along, across) = if turn == 0 {
                (Vec2::Y, Vec2::X)
            } else {
                (Vec2::NEG_X, Vec2::Y)
            };
            let at = |along_by: f32| Vec2::splat(250.) - along * along_by;
            let button = |state| WindowEvent::MouseInput {
                device_id: DeviceId::dummy(),
                state,
                button: MouseButton::Left,
            };
            let mut frame = |place: Vec2, event: Option<WindowEvent>| {
                phone.input.queue_cursor(place);
                if let Some(event) = event {
                    phone.input.queue_window_event(&event);
                }
                phone.frame(&[]);
                phone.at("long").y
            };
            frame(at(0.), Some(button(ElementState::Pressed)));
            frame(at(30.), None);
            frame(at(60.), None);
            let end = at(60.) + across;
            let lifted = frame(end, Some(button(ElementState::Released)));
            let later = (0..10).fold(0., |_, _| frame(end, None));
            assert!(
                later < lifted - 5.,
                "turned by {turn}: stopped at {later}, lifted at {lifted}"
            );
        }
    }

    #[test]
    fn a_finger_that_scrolls_from_a_slider_keeps_its_value() {
        let start = Vec2::new(320., 60.);
        let up = |pixels: f32| start - Vec2::new(0., pixels);
        let (moved, down, lifted) = gesture("slider", false, &[start, up(6.), up(30.), up(50.)]);
        assert!(moved > 40., "the list follows: {moved}");
        assert!(down.is_empty() && lifted.is_empty(), "the value stays");

        let (moved, down, lifted) = gesture("slider", false, &[start, up(6.)]);
        assert_eq!(moved, 0.);
        assert!(down.is_empty(), "a tap waits until the finger lifts");
        assert_eq!(lifted.last(), Some(&Some(0.25)), "a tap sets the value");

        let sideways = start + Vec2::new(320., 4.);
        let (moved, down, _) = gesture("slider", false, &[start, sideways]);
        assert_eq!(moved, 0.);
        assert_eq!(down.last(), Some(&Some(0.5)), "sideways moves the slider");
    }
}
