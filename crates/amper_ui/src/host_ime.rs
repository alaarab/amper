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
        ///
        /// This starts a new form. Nothing the platform still does for the last one, such as an
        /// AutoFill that arrives late, may reach these fields.
        fn focus(&mut self, field: &HostField<'_>, partner: Option<&HostField<'_>>);
        /// Editing moved to the partner on the same form: `field` was the partner and `partner`
        /// was edited. From here on `false` and `true` name them the new way round. A host with
        /// a native field for each keeps both as they are, with their text, and moves only the
        /// keyboard, because the platform may still be filling them. Return false to have
        /// `focus` called instead.
        fn switch(&mut self, field: &HostField<'_>, partner: &HostField<'_>) -> bool {
            let _ = (field, partner);
            false
        }
        /// Whether the platform moved the keyboard to the partner by itself, such as during an
        /// AutoFill. Editing then follows it.
        fn partner_has_keyboard(&mut self) -> bool {
            false
        }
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
        /// The last form's sign-in fields, after editing ended. A password manager's sheet takes
        /// the keyboard away, and its login may arrive only after that.
        left: [Option<NodeRef>; 2],
        /// What the edited field and its partner hold and whether they are masked.
        kinds: [(Autofill, bool); 2],
        /// The value and UTF-16 selection last exchanged with the native field.
        mirror: String,
        selection: (u32, u32),
        partner_mirror: String,
        /// What the platform filled into a field of the form while the game did not show it.
        late: Vec<(NodeRef, u64, String)>,
        opening: Option<u64>,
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
                match self.partner {
                    Some(partner) if host.partner_has_keyboard() => ui.focus(partner),
                    _ => {
                        ui.end_editing();
                    }
                }
            }
            let focused = ui.editing_node();
            // The other half of the form came later. AutoFill finds it only in a new form.
            let joined = focused.is_some()
                && ui
                    .autofill_partner()
                    .is_some_and(|(node, ..)| self.partner != Some(node))
                && !host.composing();
            if joined && focused == self.focused {
                // The new native field starts from the game's caret, so that takes over the player's.
                self.exchange(ui, host);
            }
            if focused != self.focused || joined {
                let old = (self.focused, self.partner);
                self.left = [None; 2];
                self.focused = focused;
                self.partner = None;
                let mirror = std::mem::take(&mut self.mirror);
                self.partner_mirror.clear();
                self.selection = (u32::MAX, u32::MAX);
                self.batch = BrowserBatch::default();
                let Some(node) = focused else {
                    if self.kinds[0].0 != Autofill::Off {
                        self.left = [old.0, old.1];
                    }
                    host.blur();
                    return;
                };
                self.opening = ui.form_opening(node);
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
                let kinds = [Some(&field), partner.as_ref()].map(|field| {
                    field
                        .map(|field| (field.autofill, field.password))
                        .unwrap_or_default()
                });
                let same_form =
                    old == (self.partner, self.focused) && self.kinds == [kinds[1], kinds[0]];
                self.kinds = kinds;
                let switched = same_form
                    && partner
                        .as_ref()
                        .is_some_and(|partner| host.switch(&field, partner));
                if switched {
                    // The native fields keep their text. The edited one gets the game's value
                    // again, with its caret.
                    self.partner_mirror = mirror;
                    if let Some((value, range)) = ui.edit_value() {
                        let line = single_line(value);
                        self.selection = (
                            utf16_len(&line[..range.start]),
                            utf16_len(&line[..range.end]),
                        );
                        self.mirror.push_str(&line);
                        host.write(false, &line);
                        host.select(self.selection);
                    }
                } else {
                    host.focus(&field, partner.as_ref());
                }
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

        /// Fills a field of the form, or keeps the text until the game shows the field.
        fn fill(&mut self, ui: &mut Ui, node: NodeRef, text: &str) {
            self.late.retain(|(waiting, ..)| *waiting != node);
            if !ui.fill_text(node, text)
                && let Some(opening) = self.opening
            {
                // A form has at most two fields. Keep the most recent fill for each.
                if self.late.len() == 2 {
                    self.late.remove(0);
                }
                self.late.push((node, opening, text.to_owned()));
            }
        }

        fn pull(&mut self, ui: &mut Ui, input: &mut Input, host: &mut dyn TextHost) {
            self.late.retain(|(node, opening, text)| {
                ui.form_opening(*node) == Some(*opening) && !ui.fill_text(*node, text)
            });
            let returned = host.take_return();
            // The native fields may still hold edits that have not reached our queue.
            if let Some(node) = self.focused.or(self.left[0])
                && ui.form_opening(node) != self.opening
            {
                if self.focused.take().is_some() {
                    host.blur();
                }
                self.left = [None; 2];
                self.partner = None;
                self.mirror.clear();
                self.partner_mirror.clear();
                return;
            }
            let editing = ui.editing_node();
            if self.focused.is_none() || editing != self.focused {
                // Editing ended, or moved to another field. A login that the platform wrote
                // meanwhile still belongs to the fields it wrote to. Other edits are stale.
                let form = if self.focused.is_none() {
                    self.left
                } else if self.kinds[0].0 != Autofill::Off {
                    [self.focused, self.partner]
                } else {
                    [None; 2]
                };
                for (node, second) in form.into_iter().zip([false, true]) {
                    if let Some(node) = node
                        && let Some(text) = host.changed(second)
                    {
                        self.fill(ui, node, text);
                    }
                }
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
                self.fill(ui, partner, text);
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
        /// Whether the host keeps a native field for each role.
        keeps_roles: bool,
        switched: u32,
        partner_keyboard: bool,
        /// How many times the platform still refuses to drop the keyboard.
        refuses: u32,
        /// How many forms were started.
        focuses: u32,
        composes: bool,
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
            self.focuses += 1;
            self.focused = Some((field.autofill, field.password, partner.map(|p| p.autofill)));
            self.text = Default::default();
            self.dirty = [false; 2];
            self.selection = (0, 0);
            self.keyboard = true;
        }
        fn switch(&mut self, field: &HostField<'_>, partner: &HostField<'_>) -> bool {
            if !self.keeps_roles {
                return false;
            }
            self.switched += 1;
            self.focused = Some((field.autofill, field.password, Some(partner.autofill)));
            self.text.swap(0, 1);
            self.dirty.swap(0, 1);
            self.selection = (0, 0);
            self.partner_keyboard = false;
            true
        }
        fn partner_has_keyboard(&mut self) -> bool {
            self.partner_keyboard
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
            self.composes
        }
    }

    fn form(fields: &str) -> (Ui, crate::ScreenId, Input) {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        ui.model().declare("user", crate::Kind::Text);
        ui.model().declare("pass", crate::Kind::Text);
        ui.model().declare("known", crate::Kind::Bool);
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
    fn a_password_field_that_appears_later_joins_the_form() {
        let doc = SIGN_IN.replace(r#""bind":"pass""#, r#""bind":"pass","visible":"known""#);
        assert_ne!(doc, SIGN_IN);
        let (mut ui, screen, mut input) = form(&doc);
        let known = ui.model().find("known").unwrap();
        ui.layout([1280, 720]);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(host.focused, Some((Autofill::Username, false, None)));
        host.type_in(false, "ada", 1);
        ime.sync(&mut ui, &mut input, &mut host);

        ui.model().set_bool(known, true);
        ui.layout([1280, 720]);
        // The last letter arrives in the same frame.
        host.type_in(false, "adam", 2);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(
            host.focused,
            Some((Autofill::Username, false, Some(Autofill::Password)))
        );
        assert_eq!((host.text[0].as_str(), host.selection), ("adam", (2, 2)));
        assert_eq!((host.focuses, host.blurred), (2, 0));
        fill(&mut host, true, "player", "hunter2");
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(values(&mut ui), ["player", "hunter2"]);

        // A field that hides and comes back is still the partner of the same form.
        for shown in [false, true] {
            ui.model().set_bool(known, shown);
            ui.layout([1280, 720]);
            ime.sync(&mut ui, &mut input, &mut host);
        }
        assert_eq!(host.focuses, 2);
    }

    #[test]
    fn a_form_that_grows_keeps_the_caret_that_the_player_moved() {
        let doc = SIGN_IN.replace(r#""bind":"pass""#, r#""bind":"pass","visible":"known""#);
        let (mut ui, screen, mut input) = form(&doc);
        let known = ui.model().find("known").unwrap();
        ui.layout([1280, 720]);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        host.type_in(false, "adam", 4);
        ime.sync(&mut ui, &mut input, &mut host);

        ui.model().set_bool(known, true);
        ui.layout([1280, 720]);
        host.selection = (1, 3);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(host.focuses, 2);
        assert_eq!((host.text[0].as_str(), host.selection), ("adam", (1, 3)));
        assert_eq!(ui.edit_value(), Some(("adam", 1..3)));
    }

    #[test]
    fn delayed_fills_expire_when_a_form_reopens_between_frames() {
        let doc = SIGN_IN.replace(r#""style""#, r#""visible":"known","style""#);
        for queued in [true, false] {
            let (mut ui, screen, mut input) = form(&doc);
            let known = ui.model().find("known").unwrap();
            let mut ime = HostIme::default();
            let mut host = Fake::default();
            ui.model().set_bool(known, true);
            ui.layout([1280, 720]);
            ui.focus(ui.node(screen, "user").unwrap());
            ime.sync(&mut ui, &mut input, &mut host);
            ui.end_editing();
            ui.model().set_bool(known, false);
            ui.layout([1280, 720]);
            ime.sync(&mut ui, &mut input, &mut host);
            fill(&mut host, true, "old", "late");
            if queued {
                ime.sync(&mut ui, &mut input, &mut host);
            }
            ui.pop(crate::LayerName::Menu);
            ui.push(screen);
            ui.model().set_bool(known, true);
            ui.layout([1280, 720]);
            ime.sync(&mut ui, &mut input, &mut host);
            assert_eq!(values(&mut ui), ["", ""], "queued = {queued}");
        }
    }

    #[test]
    fn both_hidden_fields_keep_a_late_fill() {
        let doc = SIGN_IN.replace(r#""style""#, r#""visible":"known","style""#);
        let (mut ui, screen, mut input) = form(&doc);
        let known = ui.model().find("known").unwrap();
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.model().set_bool(known, true);
        ui.layout([1280, 720]);
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.end_editing();
        ui.model().set_bool(known, false);
        ui.layout([1280, 720]);
        ime.sync(&mut ui, &mut input, &mut host);
        fill(&mut host, true, "player", "filled");
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(values(&mut ui), ["", ""]);
        ui.model().set_bool(known, true);
        ui.layout([1280, 720]);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(values(&mut ui), ["player", "filled"]);
    }

    #[test]
    fn a_password_filled_while_its_field_is_hidden_waits_for_it() {
        let doc = SIGN_IN.replace(r#""bind":"pass""#, r#""bind":"pass","visible":"known""#);
        // What happens to the form before the field shows again.
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Then {
            KeepsEditing,
            StopsEditing,
            /// The keyboard went before the password came.
            StoppedEditing,
            EditsThePassword,
            Closes,
        }
        use Then::*;
        for then in [
            KeepsEditing,
            StopsEditing,
            StoppedEditing,
            EditsThePassword,
            Closes,
        ] {
            let (mut ui, screen, mut input) = form(&doc);
            let known = ui.model().find("known").unwrap();
            let mut ime = HostIme::default();
            let mut host = Fake::default();
            let filled = std::cell::Cell::new(false);
            let mut show = |ui: &mut Ui, host: &mut Fake, shown: bool| {
                ui.model().set_bool(known, shown);
                ui.layout([1280, 720]);
                if shown && filled.get() && then == EditsThePassword {
                    ui.focus(ui.node(screen, "pass").unwrap());
                }
                ime.sync(ui, &mut input, host);
            };
            ui.model().set_bool(known, true);
            ui.layout([1280, 720]);
            ui.focus(ui.node(screen, "user").unwrap());
            show(&mut ui, &mut host, true);
            show(&mut ui, &mut host, false);
            if then == StoppedEditing {
                ui.end_editing();
                show(&mut ui, &mut host, false);
            }
            fill(&mut host, true, "player", "hunter2");
            filled.set(true);
            show(&mut ui, &mut host, false);
            assert_eq!(values(&mut ui), ["player", ""], "{then:?}");
            if then == StopsEditing {
                ui.end_editing();
            }
            if then == Closes {
                ui.pop(crate::LayerName::Menu);
            }
            for _ in 0..3 {
                show(&mut ui, &mut host, false);
            }
            if then == Closes {
                ui.push(screen);
            }
            for _ in 0..2 {
                show(&mut ui, &mut host, true);
            }
            let pass = if then == Closes { "" } else { "hunter2" };
            assert_eq!(values(&mut ui), ["player", pass], "{then:?}");
            if then == KeepsEditing {
                assert_eq!(host.text, ["player", "hunter2"]);
            }
            // It is filled once: the game may clear the field.
            let slot = ui.model().find("pass").unwrap();
            ui.model().set_text(slot, "");
            show(&mut ui, &mut host, true);
            assert_eq!(values(&mut ui)[1], "", "{then:?}");
        }
    }

    #[test]
    fn a_new_partner_waits_until_the_input_method_has_finished() {
        let doc = SIGN_IN.replace(r#""bind":"pass""#, r#""bind":"pass","visible":"known""#);
        let (mut ui, screen, mut input) = form(&doc);
        let known = ui.model().find("known").unwrap();
        ui.layout([1280, 720]);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.model().set_bool(known, true);
        ui.layout([1280, 720]);
        host.composes = true;
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(host.focuses, 1);
        host.composes = false;
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(host.focuses, 2);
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
    fn edits_for_a_field_that_lost_focus_stay_in_it() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.focus(ui.node(screen, "pass").unwrap());
        host.type_in(false, "late", 4);
        ime.sync(&mut ui, &mut input, &mut host);
        // The text stays in the field it was written to, and never reaches the other one.
        let model = ui.model();
        assert_eq!(model.text(model.find("user").unwrap()), Some("late"));
        assert_eq!(model.text(model.find("pass").unwrap()), Some(""));
        assert_eq!(host.text[0], "");
    }

    #[test]
    fn an_edit_of_ordinary_text_is_stale_once_editing_ended() {
        let (mut ui, screen, mut input) =
            form(r#"{"text_input":{"id":"chat","bind":"user","style":{"size":[240,48]}}}"#);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        ui.focus(ui.node(screen, "chat").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        ui.end_editing();
        for _ in 0..2 {
            host.type_in(false, "late correction", 4);
            ime.sync(&mut ui, &mut input, &mut host);
        }
        assert_eq!(values(&mut ui)[0], "");
    }

    #[test]
    fn a_login_that_arrives_after_the_keyboard_left_lands_by_role() {
        for user in [true, false] {
            for refuses in [0, 2] {
                let (mut ui, screen, mut input) = form(SIGN_IN);
                let mut ime = HostIme::default();
                let mut host = Fake {
                    keeps_roles: true,
                    ..Default::default()
                };
                let node = ui.node(screen, if user { "user" } else { "pass" }).unwrap();
                ui.focus(node);
                ime.sync(&mut ui, &mut input, &mut host);
                // The password manager's sheet takes the keyboard, and gives it back.
                host.dismissed = true;
                host.refuses = refuses;
                ime.sync(&mut ui, &mut input, &mut host);
                assert!(!ui.is_editing());
                host.keyboard = true;
                ime.sync(&mut ui, &mut input, &mut host);
                // The login may come in two parts.
                host.type_in(!user, "player", 6);
                ime.sync(&mut ui, &mut input, &mut host);
                host.type_in(user, "hunter2", 7);
                ime.sync(&mut ui, &mut input, &mut host);
                assert_eq!(values(&mut ui), ["player", "hunter2"]);
                // The game empties the form after signing in, and it stays empty.
                for name in ["user", "pass"] {
                    let slot = ui.model().find(name).unwrap();
                    ui.model().set_text(slot, "");
                }
                ime.sync(&mut ui, &mut input, &mut host);
                assert_eq!(values(&mut ui), ["", ""]);
            }
        }
    }

    #[test]
    fn leaving_the_game_keeps_the_last_letters_of_a_new_password() {
        let doc = SIGN_IN.replace(
            r#""password":true"#,
            r#""password":true,"autofill":"new_password""#,
        );
        assert_ne!(doc, SIGN_IN);
        let (mut ui, screen, mut input) = form(&doc);
        let mut ime = HostIme::default();
        let mut host = Fake::default();
        let node = ui.node(screen, "pass").unwrap();
        ui.focus(node);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(ui.editing_autofill(), Autofill::NewPassword);
        host.type_in(false, "hun", 3);
        ime.sync(&mut ui, &mut input, &mut host);
        // No frame reads this letter: the app is suspended, then goes to the background.
        host.type_in(false, "hunt", 4);
        assert!(ui.end_editing());
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(values(&mut ui)[1], "hunt");
        assert!(!host.keyboard);
        // The first tap after the return opens the keyboard, with the text in place.
        ui.focus(node);
        ime.sync(&mut ui, &mut input, &mut host);
        assert!(host.keyboard);
        assert_eq!(host.text[0], "hunt");
        host.type_in(false, "hunte", 5);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(values(&mut ui)[1], "hunte");
    }

    /// Fills by role: the native index of a role depends on which field is edited.
    fn fill(host: &mut Fake, editing_user: bool, user: &str, pass: &str) {
        host.type_in(!editing_user, user, user.len() as u32);
        host.type_in(editing_user, pass, pass.len() as u32);
    }

    fn values(ui: &mut Ui) -> [String; 2] {
        ["user", "pass"].map(|name| {
            let model = ui.model();
            let slot = model.find(name).unwrap();
            model.text(slot).unwrap_or_default().to_owned()
        })
    }

    #[test]
    fn a_login_lands_by_role_from_either_field_and_after_every_switch() {
        let create = SIGN_IN.replace(
            r#""password":true"#,
            r#""password":true,"autofill":"new_password""#,
        );
        for (doc, keeps_roles) in [(SIGN_IN, true), (create.as_str(), true), (SIGN_IN, false)] {
            for start_user in [true, false] {
                let (mut ui, screen, mut input) = form(doc);
                let mut ime = HostIme::default();
                let mut host = Fake {
                    keeps_roles,
                    ..Default::default()
                };
                let nodes = ["user", "pass"].map(|name| ui.node(screen, name).unwrap());
                let mut user = start_user;
                for round in 0..4 {
                    ui.focus(nodes[usize::from(!user)]);
                    ime.sync(&mut ui, &mut input, &mut host);
                    let login = [format!("name{round}"), format!("secret{round}")];
                    fill(&mut host, user, &login[0], &login[1]);
                    ime.sync(&mut ui, &mut input, &mut host);
                    assert_eq!(values(&mut ui), login);
                    // The next login arrives in the frame in which the player switches.
                    let login = [format!("late{round}"), format!("word{round}")];
                    fill(&mut host, user, &login[0], &login[1]);
                    user = !user;
                    ui.focus(nodes[usize::from(!user)]);
                    ime.sync(&mut ui, &mut input, &mut host);
                    assert_eq!(values(&mut ui), login);
                    if keeps_roles {
                        assert_eq!(host.text[usize::from(!user)], login[0]);
                        assert_eq!(host.text[usize::from(user)], login[1]);
                    }
                }
                assert_eq!(host.switched, if keeps_roles { 4 } else { 0 });
            }
        }
    }

    #[test]
    fn editing_follows_a_fill_that_moves_the_keyboard_to_the_other_field() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake {
            keeps_roles: true,
            ..Default::default()
        };
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        fill(&mut host, true, "player", "hunter2");
        host.dismissed = true;
        host.partner_keyboard = true;
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(ui.editing_node(), ui.node(screen, "pass"));
        assert_eq!(values(&mut ui), ["player", "hunter2"]);
        assert_eq!((host.blurred, host.switched), (0, 1));
    }

    #[test]
    fn a_value_the_game_clears_during_a_switch_leaves_the_native_field_too() {
        let (mut ui, screen, mut input) = form(SIGN_IN);
        let mut ime = HostIme::default();
        let mut host = Fake {
            keeps_roles: true,
            ..Default::default()
        };
        ui.focus(ui.node(screen, "user").unwrap());
        ime.sync(&mut ui, &mut input, &mut host);
        fill(&mut host, true, "player", "hunter2");
        ime.sync(&mut ui, &mut input, &mut host);
        let pass = ui.model().find("pass").unwrap();
        ui.focus(ui.node(screen, "pass").unwrap());
        ui.model().replace_text(pass, "");
        ui.layout([1280, 720]);
        ime.sync(&mut ui, &mut input, &mut host);
        ime.sync(&mut ui, &mut input, &mut host);
        assert_eq!(host.text, ["", "player"]);
        assert_eq!(values(&mut ui), ["player", ""]);
    }
}
