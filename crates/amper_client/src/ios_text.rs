//! Text entry on iOS: the field being edited is backed by a UIKit text field, so paste,
//! dictation and password AutoFill work, and `HostIme` mirrors it into the game's field.

use crate::input::Input;
use crate::platform::ios_text::{Content, Field, TextFields};
use crate::ui::{Autofill, HostField, HostIme, Rect, TextHost, Ui};

#[derive(Default)]
pub(crate) struct IosText {
    ime: HostIme,
    fields: Option<UiKit>,
    /// The fields could not be made; winit's own keyboard view is used instead.
    failed: bool,
}

impl IosText {
    pub(crate) fn begin_frame(&mut self, ui: &mut Ui, input: &mut Input) {
        if let Some(fields) = &mut self.fields {
            self.ime.begin_frame(ui, input, fields);
        }
    }

    /// Closes the keyboard of a new password as the app goes to the background. After the
    /// return UIKit shows no keyboard for such a field, although it still has the focus, and
    /// the next field for a new password gets none either.
    ///
    /// No frame has read the native fields since the app was suspended, so this takes over
    /// their last letters first.
    pub(crate) fn leave(&mut self, ui: &mut Ui, input: &mut Input) {
        if ui.editing_autofill() == Autofill::NewPassword
            && let Some(fields) = &mut self.fields
            && ui.end_editing()
        {
            self.ime.sync(ui, input, fields);
        }
    }

    /// Syncs the native fields with the field being edited. Returns false when they could
    /// not be made, and the caller falls back to the window's IME.
    pub(crate) fn sync(
        &mut self,
        window: &winit::window::Window,
        ui: &mut Ui,
        input: &mut Input,
    ) -> bool {
        if self.fields.is_none() && !self.failed {
            self.fields = TextFields::new(window).map(UiKit);
            self.failed = self.fields.is_none();
            if self.failed {
                log::warn!("iOS text fields unavailable; paste and AutoFill are off");
            }
        }
        let Some(fields) = &mut self.fields else {
            return false;
        };
        self.ime.sync(ui, input, fields);
        true
    }
}

struct UiKit(TextFields);

fn field<'a>(field: &HostField<'a>) -> Field<'a> {
    Field {
        content: content(field.autofill),
        secure: field.password,
        label: field.label,
        rect: rect(field.rect),
    }
}

fn content(autofill: Autofill) -> Content {
    match autofill {
        Autofill::Off => Content::Plain,
        Autofill::Username => Content::Username,
        Autofill::Password => Content::Password,
        Autofill::NewPassword => Content::NewPassword,
    }
}

fn rect(rect: Rect) -> [f32; 4] {
    [rect.min.x, rect.min.y, rect.size.x, rect.size.y]
}

impl TextHost for UiKit {
    fn focus(&mut self, primary: &HostField<'_>, partner: Option<&HostField<'_>>) {
        self.0.focus(&field(primary), partner.map(field).as_ref());
    }
    fn switch(&mut self, primary: &HostField<'_>, _: &HostField<'_>) -> bool {
        self.0.switch(primary.label);
        true
    }
    fn partner_has_keyboard(&mut self) -> bool {
        self.0.partner_has_keyboard()
    }
    fn blur(&mut self) {
        self.0.blur();
    }
    fn holds_keyboard(&mut self) -> bool {
        self.0.holds_keyboard()
    }
    fn place(&mut self, field: Rect, partner: Option<Rect>) {
        self.0.place(rect(field), partner.map(rect));
    }
    fn changed(&mut self, partner: bool) -> Option<&str> {
        self.0.changed(partner)
    }
    fn write(&mut self, partner: bool, text: &str) {
        self.0.write(partner, text);
    }
    fn selection(&mut self) -> (u32, u32) {
        self.0.selection()
    }
    fn select(&mut self, selection: (u32, u32)) {
        self.0.select(selection);
    }
    fn take_return(&mut self) -> bool {
        self.0.take_return()
    }
    fn dismissed(&mut self) -> bool {
        self.0.dismissed()
    }
    fn composing(&mut self) -> bool {
        self.0.composing()
    }
}
