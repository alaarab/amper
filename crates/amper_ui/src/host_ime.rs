//! Text entry through a platform text field: the field being edited is backed by a native
//! one, which owns the keyboard, so the platform's paste menu, dictation, autocorrection and
//! password AutoFill edit it, and the game's field mirrors it.

use serde::Deserialize;

/// What a text field holds, so the platform can offer saved usernames and passwords for it.
/// Set it with a `text_input`'s `autofill` property: `"off"`, `"username"`, `"password"` or
/// `"new_password"`. A `password` field without one is [`Autofill::Password`]; any other
/// field is [`Autofill::Off`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Autofill {
    /// Ordinary text: names, chat, search.
    #[default]
    Off,
    /// The account name on a sign-in or create-account form.
    Username,
    /// An existing account's password.
    Password,
    /// A password being chosen, on a create-account or change-password form. The platform
    /// may offer to generate a strong one.
    NewPassword,
}

impl Autofill {
    /// The field kinds that share a form with this one: AutoFill fills a username and its
    /// password together.
    pub(crate) fn partner(self) -> Option<&'static [Autofill]> {
        match self {
            Self::Off => None,
            Self::Username => Some(&[Self::Password, Self::NewPassword]),
            Self::Password | Self::NewPassword => Some(&[Self::Username]),
        }
    }
}

#[cfg(any(test, target_os = "ios"))]
pub use mirror::{HostField, HostIme, TextHost};

#[cfg(any(test, target_os = "ios"))]
mod mirror {
    use super::Autofill;
    use crate::{
        NodeRef, Rect, Ui,
        tree::{BrowserBatch, single_line},
        utf16::{from_utf16, utf16_len},
    };
    use amper_input::Input;
    use winit::keyboard::KeyCode;

    /// A native text field the platform shows for a game field.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct HostField<'a> {
        /// What the field holds, for the platform's AutoFill.
        pub autofill: Autofill,
        /// The game masks the field: the native one hides its text too.
        pub password: bool,
        /// The field's accessible name.
        pub label: &'a str,
        /// Where the game draws the field, in physical pixels.
        pub rect: Rect,
    }

    /// The platform side of [`HostIme`]: one native text field that holds the keyboard for
    /// the field being edited, and a second, untouchable one for its AutoFill partner.
    /// Selections are UTF-16 code unit offsets, start then end.
    pub trait TextHost {
        /// Show `field` empty with the keyboard, and `partner` beside it (or hide the second
        /// field).
        fn focus(&mut self, field: &HostField<'_>, partner: Option<&HostField<'_>>);
        /// Empty and hide the fields and drop the keyboard. Called again on later frames for as
        /// long as `holds_keyboard` says that it stayed.
        fn blur(&mut self);
        /// Whether anything native holds the keyboard. The platform may refuse to drop it, hand
        /// it to the partner field, or give it back after a system sheet or a pause.
        fn holds_keyboard(&mut self) -> bool;
        /// Keep the fields over where the game draws them now.
        fn place(&mut self, field: Rect, partner: Option<Rect>);
        /// The field's text, when it changed since the last `write` or `changed` call:
        /// typing, a paste, dictation or AutoFill.
        fn changed(&mut self, partner: bool) -> Option<&str>;
        /// Replace the field's text without reporting it as a change.
        fn write(&mut self, partner: bool, text: &str);
        /// The native field's selection as UTF-16 offsets, start then end.
        fn selection(&mut self) -> (u32, u32);
        /// Select UTF-16 offsets `start` to `end` in the native field.
        fn select(&mut self, selection: (u32, u32));
        /// Whether Return was pressed since the last call.
        fn take_return(&mut self) -> bool;
        /// Whether the platform closed the keyboard since `focus`, such as with its hide key.
        fn dismissed(&mut self) -> bool {
            false
        }
        /// Whether an input method is composing text that it has not committed.
        fn composing(&mut self) -> bool;
    }

    /// Keeps the field being edited and a native text field in step, like `WebIme` does with
    /// a browser's input element. Call [`HostIme::begin_frame`] before sampling input
    /// and [`HostIme::sync`] after layout.
    #[derive(Default)]
    pub struct HostIme {
        focused: Option<NodeRef>,
        partner: Option<NodeRef>,
        /// The value and UTF-16 selection last exchanged with the native field.
        mirror: String,
        selection: (u32, u32),
        partner_mirror: String,
        batch: BrowserBatch,
    }

    impl HostIme {
        /// Import native edits and Return before a queued tap can move focus.
        pub fn begin_frame(&mut self, ui: &mut Ui, input: &mut Input, host: &mut dyn TextHost) {
            ui.host_input(|ui| self.pull(ui, input, host));
        }

        /// Takes the native field's edits, moves it to the field being edited and writes
        /// the game's changes back. Return taps Enter into the action map, as Accept.
        pub fn sync(&mut self, ui: &mut Ui, input: &mut Input, host: &mut dyn TextHost) {
            self.begin_frame(ui, input, host);
            if self.focused.is_some() && ui.editing_node() == self.focused && host.dismissed() {
                ui.end_editing();
            }
            let focused = ui.editing_node();
            if focused != self.focused {
                self.focused = focused;
                self.partner = None;
                self.mirror.clear();
                self.partner_mirror.clear();
                self.selection = (u32::MAX, u32::MAX);
                self.batch = BrowserBatch::default();
                let Some(node) = focused else {
                    host.blur();
                    return;
                };
                let field = HostField {
                    autofill: ui.editing_autofill(),
                    password: ui.editing_password(),
                    label: ui.editing_label(),
                    rect: field_rect(ui, node),
                };
                let partner = ui.autofill_partner().map(|(node, password, autofill, _)| {
                    self.partner = Some(node);
                    HostField {
                        autofill,
                        password,
                        label: "",
                        rect: field_rect(ui, node),
                    }
                });
                host.focus(&field, partner.as_ref());
            }
            let Some(node) = focused else {
                // Nothing is being edited, so nobody could close a keyboard that is still up.
                if host.holds_keyboard() {
                    host.blur();
                }
                return;
            };
            host.place(
                field_rect(ui, node),
                self.partner.map(|partner| field_rect(ui, partner)),
            );
            if !host.composing() {
                self.exchange(ui, host);
                self.batch = BrowserBatch::default();
            }
        }

        fn pull(&mut self, ui: &mut Ui, input: &mut Input, host: &mut dyn TextHost) {
            let returned = host.take_return();
            // Edits typed against another field's value are stale.
            if self.focused.is_none() || ui.editing_node() != self.focused {
                return;
            }
            let selection = host.selection();
            if let Some(text) = host.changed(false) {
                ui.browser_input(
                    &mut self.batch,
                    &self.mirror,
                    text,
                    (from_utf16(text, selection.0), from_utf16(text, selection.1)),
                    true,
                );
                self.mirror.clear();
                self.mirror.push_str(text);
                self.selection = selection;
            }
            if let Some(partner) = self.partner
                && let Some(text) = host.changed(true)
            {
                ui.fill_text(partner, text);
                self.partner_mirror.clear();
                self.partner_mirror.push_str(text);
            }
            if returned {
                input.queue_key(KeyCode::Enter, true);
                input.queue_key(KeyCode::Enter, false);
            }
        }

        /// A field change (the game clearing it) goes to the native field; a caret the
        /// player moved there comes back to the field.
        fn exchange(&mut self, ui: &mut Ui, host: &mut dyn TextHost) {
            if let Some(partner) = self.partner
                && let Some((node, _, _, value)) = ui.autofill_partner()
                && node == partner
                && value != self.partner_mirror
            {
                self.partner_mirror.clear();
                self.partner_mirror.push_str(value);
                host.write(true, value);
            }
            let Some((value, range)) = ui.edit_value() else {
                return;
            };
            let line = single_line(value);
            let value = line.as_ref();
            let wanted = (
                utf16_len(&value[..range.start]),
                utf16_len(&value[..range.end]),
            );
            if value != self.mirror {
                self.mirror.clear();
                self.mirror.push_str(value);
                host.write(false, value);
                host.select(wanted);
                self.selection = wanted;
                return;
            }
            let native = host.selection();
            if native != self.selection {
                ui.browser_input(
                    &mut BrowserBatch::default(),
                    &self.mirror,
                    &self.mirror,
                    (
                        from_utf16(&self.mirror, native.0),
                        from_utf16(&self.mirror, native.1),
                    ),
                    false,
                );
                self.selection = native;
            } else if wanted != self.selection {
                host.select(wanted);
                self.selection = wanted;
            }
        }
    }

    fn field_rect(ui: &Ui, node: NodeRef) -> Rect {
        ui.node_rect(node).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rect, Ui};
    use amper_client_core::DataPath;
    use amper_input::Input;

    /// A native field pair that records what the mirror asked of it.
    #[derive(Default)]
    struct Fake {
        text: [String; 2],
        dirty: [bool; 2],
        selection: (u32, u32),
        returned: bool,
        dismissed: bool,
        focused: Option<(Autofill, bool, Option<Autofill>)>,
        blurred: u32,
        keyboard: bool,
        /// How many times the platform still refuses to drop the keyboard.
        refuses: u32,
    }

    impl Fake {
        /// The player (or AutoFill) edits a native field.
        fn type_in(&mut self, partner: bool, text: &str, caret: u32) {
            self.text[partner as usize] = text.to_owned();
            self.dirty[partner as usize] = true;
            if !partner {
                self.selection = (caret, caret);
            }
        }
    }

    impl TextHost for Fake {
        fn focus(&mut self, field: &HostField<'_>, partner: Option<&HostField<'_>>) {
            self.focused = Some((field.autofill, field.password, partner.map(|p| p.autofill)));
            self.text = Default::default();
            self.dirty = [false; 2];
            self.selection = (0, 0);
            self.keyboard = true;
        }
        fn blur(&mut self) {
            self.blurred += 1;
            if self.refuses > 0 {
                self.refuses -= 1;
            } else {
                self.keyboard = false;
            }
            self.focused = None;
            self.text = Default::default();
            self.dirty = [false; 2];
        }
        fn holds_keyboard(&mut self) -> bool {
            self.keyboard
        }
        fn place(&mut self, _: Rect, _: Option<Rect>) {}
        fn changed(&mut self, partner: bool) -> Option<&str> {
            std::mem::take(&mut self.dirty[partner as usize])
                .then_some(self.text[partner as usize].as_str())
        }
        fn write(&mut self, partner: bool, text: &str) {
            self.text[partner as usize] = text.to_owned();
        }
        fn selection(&mut self) -> (u32, u32) {
            self.selection
        }
        fn select(&mut self, selection: (u32, u32)) {
            self.selection = selection;
        }
        fn take_return(&mut self) -> bool {
            std::mem::take(&mut self.returned)
        }
        fn dismissed(&mut self) -> bool {
            std::mem::take(&mut self.dismissed)
        }
        fn composing(&mut self) -> bool {
            false
        }
    }

    fn form(fields: &str) -> (Ui, crate::ScreenId, Input) {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        ui.model().declare("user", crate::Kind::Text);
        ui.model().declare("pass", crate::Kind::Text);
        let doc = format!(
            r#"{{"screen":"sign_in","layer":"menu","root":{{"box":{{"style":{{"flex":"column"}},"children":[{fields}]}}}}}}"#
        );
        let screen = ui
            .load_screen(&DataPath::from_bytes("form.json", doc.into_bytes(), 0))
            .unwrap();
        ui.push(screen);
        ui.layout([1280, 720]);
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "actions.json",
                &br#"{"contexts":{"menu":{"actions":{"ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]}}}}}"#[..],
                0,
            ))
            .unwrap();
        (ui, screen, input)
    }

    const SIGN_IN: &str = r#"{"text_input":{"id":"user","bind":"user","autofill":"username","style":{"size":[240,48]}}},
        {"text_input":{"id":"pass","bind":"pass","password":true,"style":{"size":[240,48]}}}"#;

    #[test]
    fn autofill_defaults_from_the_password_flag() {
        let (mut ui, screen, _) = form(
            r#"{"text_input":{"id":"name","style":{"size":[240,48]}}},
            {"text_input":{"id":"pin","password":true,"style":{"size":[240,48]}}},
            {"text_input":{"id":"shown","autofill":"new_password","style":{"size":[240,48]}}},
            {"text_input":{"id":"hidden","password":true,"autofill":"off","style":{"size":[240,48]}}}"#,
        );
        let kinds = ["name", "pin", "shown", "hidden"].map(|name| {
            ui.focus(ui.node(screen, name).unwrap());
            (ui.editing_autofill(), ui.editing_password())
        });
        assert_eq!(
            kinds,
            [
                (Autofill::Off, false),
                (Autofill::Password, true),
                (Autofill::NewPassword, false),
                (Autofill::Off, true),
            ]
        );
        let error = ui
            .load_screen(&DataPath::from_bytes(
                "bad.json",
                &br#"{"screen":"bad","layer":"menu","root":{"text_input":{"autofill":"email"}}}"#[..],
                0,
            ))
            .unwrap_err();
        assert!(error.to_string().contains("email"), "{error}");
    }

    #[test]
    fn typing_paste_and_caret_moves_mirror_both_ways() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        let user = ui.model().find("user").unwrap();
        ui.model().set_text(user, "ab");
        ui.layout([1280, 720]);
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(
            host.focused,
            Some((Autofill::Username, false, Some(Autofill::Password)))
        );
        // The field's value and caret reach the native field.
        assert_eq!((host.text[0].as_str(), host.selection), ("ab", (2, 2)));

        // A paste from the edit menu lands in the field, emoji and all.
        host.type_in(false, "a😀b", 3);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(ui.edit_value(), Some(("a😀b", 5..5)));
        assert_eq!(ui.model().text(user), Some("a😀b"));

        // The player taps the native field to move the caret.
        host.selection = (1, 1);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(ui.edit_value(), Some(("a😀b", 1..1)));

        // The game clears the field; the native field follows.
        ui.model().replace_text(user, "");
        ui.layout([1280, 720]);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!((host.text[0].as_str(), host.selection), ("", (0, 0)));
    }

    #[test]
    fn autofill_fills_the_username_and_password_together() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "pass").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(
            host.focused,
            Some((Autofill::Password, true, Some(Autofill::Username)))
        );
        host.type_in(false, "hunter2", 7);
        host.type_in(true, "player@example.test", 0);
        host.returned = true;
        ime.sync(&mut ui, &mut input, &mut host);
        let model = ui.model();
        let (user, pass) = (model.find("user").unwrap(), model.find("pass").unwrap());
        assert_eq!(model.text(user), Some("player@example.test"));
        assert_eq!(model.text(pass), Some("hunter2"));
        // Return taps Enter, which the action map turns into Accept.
        input.sample(amper_client_core::FrameTime::default());
        assert_eq!(input.state().pressed(input.action("ui_accept")), 1);

        // Leaving the form drops the keyboard and the native text.
        ui.pop(crate::LayerName::Menu);
        ui.layout([1280, 720]);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!((host.blurred, host.focused), (1, None));
    }

    #[test]
    fn hiding_the_keyboard_stops_editing_and_keeps_the_text() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        host.type_in(false, "ada", 3);
        host.dismissed = true;
        ime.sync(&mut ui, &mut input, &mut host);
        assert!(!ui.is_editing());
        assert_eq!((host.blurred, host.focused), (1, None));
        let user = ui.model().find("user").unwrap();
        assert_eq!(ui.model().text(user), Some("ada"));
        // The field opens the keyboard again.
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        assert!(host.focused.is_some() && ui.is_editing());
    }

    #[test]
    fn a_touch_away_from_every_control_stops_editing() {
        use winit::event::TouchPhase;
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let actions = crate::MenuActions::new(&input);
        let [user, pass] = ["user", "pass"].map(|name| ui.node(screen, name).unwrap());
        let mut tap = |ui: &mut Ui, at: glam::Vec2| {
            for phase in [TouchPhase::Started, TouchPhase::Ended] {
                input.queue_touch(1, phase, at);
            }
            input.sample(amper_client_core::FrameTime::default());
            actions.dispatch(&input, ui);
            // The tap lasts one frame.
            input.sample(amper_client_core::FrameTime::default());
            actions.dispatch(&input, ui);
        };
        ui.focus(user);
        let inside = ui.node_rect(user).unwrap().center();
        tap(&mut ui, inside);
        assert_eq!(ui.editing_node(), Some(user));
        tap(&mut ui, glam::Vec2::new(1000., 600.));
        assert_eq!(ui.editing_node(), None);

        // A mouse click there leaves the field its keyboard.
        ui.focus(pass);
        ui.input(crate::UiInput::Pointer(glam::Vec2::new(1000., 600.)));
        ui.input(crate::UiInput::Press);
        assert_eq!(ui.editing_node(), Some(pass));
    }

    #[test]
    fn a_paste_and_return_reach_the_form_before_a_queued_tap_closes_it() {
        use winit::event::TouchPhase;
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        let actions = crate::MenuActions::new(&input);
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        host.type_in(false, "last edit", 9);
        host.returned = true;
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            input.queue_touch(1, phase, glam::Vec2::new(1000., 600.));
        }
        ime.begin_frame(&mut ui, &mut input, &mut host);
        input.sample(amper_client_core::FrameTime::default());
        actions.dispatch(&input, &mut ui);
        assert_eq!(input.state().pressed(input.action("ui_accept")), 1);
        assert!(!ui.is_editing());
        let user = ui.model().find("user").unwrap();
        assert_eq!(ui.model().text(user), Some("last edit"));
        ime.sync(&mut ui, &mut input, &mut host);
        input.sample(amper_client_core::FrameTime::default());
        assert_eq!(input.state().pressed(input.action("ui_accept")), 0);
        assert_eq!(host.blurred, 1);
    }

    #[test]
    fn the_keyboard_goes_with_the_screen_of_its_field() {
        for name in ["user", "pass"] {
            let (mut ui, screen, mut input) = form(SIGN_IN);
            let mut ime = HostIme::default();
            let mut host = Fake::default();
            ui.focus(ui.node(screen, name).unwrap());
            ime.sync(&mut ui, &mut input, &mut host);
            assert!(host.keyboard);
            ui.pop(crate::LayerName::Menu);
            ime.sync(&mut ui, &mut input, &mut host);
            assert!(!host.keyboard);
            for _ in 0..3 {
                ime.sync(&mut ui, &mut input, &mut host);
            }
            assert_eq!(host.blurred, 1);
        }
    }

    #[test]
    fn a_keyboard_without_a_field_is_closed_until_it_is_gone() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake {
            refuses: 2,
            ..Default::default()
        };
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.pop(crate::LayerName::Menu);
        for _ in 0..5 {
            ime.sync(&mut ui, &mut input, &mut host);
        }
        assert!(!host.keyboard);
        assert_eq!(host.blurred, 3);
        // The platform gives the keyboard back, as after a system sheet or a pause.
        host.keyboard = true;
        ime.sync(&mut ui, &mut input, &mut host);
        assert!(!host.keyboard);
    }

    #[test]
    fn a_new_finger_beside_the_field_ends_editing() {
        let (mut ui, screen, _) = form(SIGN_IN);
        let user = ui.node(screen, "user").unwrap();
        ui.focus(user);
        ui.touch_started(ui.node_rect(user).unwrap().center());
        assert!(ui.is_editing());
        ui.touch_started(glam::Vec2::new(1000., 600.));
        assert!(!ui.is_editing());
    }

    #[test]
    fn edits_for_a_field_that_lost_focus_are_dropped() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.focus(ui.node(screen, "pass").unwrap());
        host.type_in(false, "late", 4);
        ime.sync(&mut ui, &mut input, &mut host);
        let model = ui.model();
        assert_eq!(model.text(model.find("user").unwrap()), Some(""));
        assert_eq!(model.text(model.find("pass").unwrap()), Some(""));
        assert_eq!(host.text[0], "");
    }
}
