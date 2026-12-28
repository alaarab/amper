//! UIKit text fields behind the game's text entry, and the system pasteboard.
//!
//! While a game field is edited, a `UITextField` with clear text, caret and background sits
//! over it and holds the keyboard. UIKit then gives the player everything a native field
//! has: the edit menu's Paste on a long press, the QuickType bar, dictation, and password
//! AutoFill from the system and from installed password managers. The game draws the
//! field; the client mirrors the text and selection both ways.
//!
//! A second field sits over the form's other half (the password beside a username, or the
//! username beside a password) without taking touches, so an AutoFill that fills both finds
//! both. Each field's `textContentType` says what it holds.
//!
//! A native field has one role for its whole life. UIKit and password managers remember what
//! a field was for, and may fill it later than the player moves on, so each form gets new
//! fields, and moving between its two fields moves only the keyboard.

#![allow(unsafe_code)]

use objc2::{
    Encode, Encoding, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject, NSObject, Sel},
};
use objc2_foundation::NSString;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

/// Sends a UITextInput or UITextInputTraits message to a UITextField. UIKit forwards
/// some of these to an inner object, so the class has no method of that name and objc2's
/// debug check would reject the send; this calls `objc_msgSend` directly. The field is asked
/// first whether it responds, and a field that doesn't gets nothing (a zero result).
///
/// `field!(obj, "sel:with:", a: A, b: B => R)`; the types must match the method's.
macro_rules! field {
    ($obj:expr, $sel:literal $(, $arg:expr => $t:ty)* ; $ret:ty) => {{
        let obj: &AnyObject = $obj;
        let sel = Sel::register(
            std::ffi::CStr::from_bytes_with_nul(concat!($sel, "\0").as_bytes()).unwrap(),
        );
        let responds: bool = msg_send![obj, respondsToSelector: sel];
        if responds {
            let send: unsafe extern "C-unwind" fn(*const AnyObject, Sel $(, $t)*) -> $ret =
                std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn());
            Some(send(obj, sel $(, $arg)*))
        } else {
            None
        }
    }};
}

/// An object a UIKit getter returned (or nil), retained.
unsafe fn retained(object: Option<*mut AnyObject>) -> Option<Retained<AnyObject>> {
    // SAFETY: the caller passes a getter's result, a valid object or nil.
    object.and_then(|object| unsafe { Retained::retain(object) })
}

thread_local! {
    /// Return presses since the client last asked.
    static RETURNS: Cell<bool> = const { Cell::new(false) };
}

/// What a native field holds, as UIKit's text content types name it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Content {
    /// Ordinary text, with autocorrection.
    #[default]
    Plain,
    /// An account name or email address.
    Username,
    /// An existing password.
    Password,
    /// A password being chosen; iOS may offer a strong one.
    NewPassword,
}

/// One field to show: what it holds, whether its text is hidden, its spoken name, and
/// where the game draws it in physical pixels (x, y, width, height).
#[derive(Clone, Copy, Debug)]
pub struct Field<'a> {
    /// What the field holds, for AutoFill.
    pub content: Content,
    /// Whether the field hides its text.
    pub secure: bool,
    /// The field's accessible name.
    pub label: &'a str,
    /// Where the game draws the field: x, y, width and height in physical pixels.
    pub rect: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
// SAFETY: the layout matches CGRect (a CGPoint then a CGSize) on 64-bit iOS, where CGFloat
// is f64.
unsafe impl Encode for Rect {
    const ENCODING: Encoding = Encoding::Struct(
        "CGRect",
        &[
            Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]),
            Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]),
        ],
    );
}

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    static UITextContentTypeUsername: &'static NSString;
    static UITextContentTypePassword: &'static NSString;
    static UITextContentTypeNewPassword: &'static NSString;
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class adds no ivars.
    #[unsafe(super(NSObject))]
    #[name = "AmperTextFieldDelegate"]
    #[thread_kind = MainThreadOnly]
    struct Delegate;

    impl Delegate {
        // SAFETY: UIKit calls this on the main thread with the UITextField whose Return key
        // was pressed. Returning NO keeps the keyboard up; the game decides what Enter does.
        #[unsafe(method(textFieldShouldReturn:))]
        fn should_return(&self, _field: &AnyObject) -> bool {
            RETURNS.set(true);
            false
        }
    }
);

/// The two native fields, above winit's view. Main thread only.
pub struct TextFields {
    view: Retained<AnyObject>,
    /// The form's fields in reading order: a password comes after its username.
    fields: [Retained<AnyObject>; 2],
    /// Which of `fields` is edited; the other one is the partner.
    edited: usize,
    delegate: Retained<Delegate>,
    /// Each field's text as last written or read, to notice the player's changes cheaply.
    last: [Retained<NSString>; 2],
    /// Configured per field. UIKit can forward the secure-entry getter dynamically.
    masked: [bool; 2],
    read: String,
    frames: [Option<Rect>; 2],
    /// The edited field took the keyboard and nothing here has dropped it.
    took_keyboard: bool,
    /// Until when a missing keyboard is not the player's doing.
    away_until: Option<Instant>,
    /// How often the edited field asked for the keyboard in vain, and when it asked last.
    refused: Option<(u32, Instant)>,
    first: crate::ios::FirstInput,
}

/// How long the keyboard may take to come back after a sheet.
const RETURN_TIME: Duration = Duration::from_secs(1);

/// UIKit can refuse the keyboard for a moment. The field asks again this often, with this
/// much time between, before the editing ends and a new tap starts it again.
const ASKS: u32 = 4;
const ASK_AGAIN: Duration = Duration::from_millis(250);

impl TextFields {
    /// Adds two hidden fields above `window`'s view. `None` off the main thread or for a
    /// window with no UIKit view.
    pub fn new(window: &winit::window::Window) -> Option<Self> {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let mtm = MainThreadMarker::new()?;
        let RawWindowHandle::UiKit(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        let view = handle.ui_view.as_ptr().cast::<AnyObject>();
        // SAFETY: winit's view is a live UIView for as long as its window; retaining it keeps
        // it alive as long as the fields. The rest are plain UIKit calls on the main thread.
        unsafe {
            let view = Retained::retain(view)?;
            let delegate: Retained<Delegate> = msg_send![Delegate::alloc(mtm), init];
            let fields = [new_field(&view, &delegate)?, new_field(&view, &delegate)?];
            Some(Self {
                view,
                fields,
                edited: 0,
                delegate,
                last: [NSString::new(), NSString::new()],
                masked: [false; 2],
                read: String::new(),
                frames: [None; 2],
                took_keyboard: false,
                away_until: None,
                refused: None,
                first: Default::default(),
            })
        }
    }

    /// The index in `fields` of the edited field or of its partner.
    fn index(&self, partner: bool) -> usize {
        self.edited ^ usize::from(partner)
    }

    fn edited(&self) -> &AnyObject {
        &self.fields[self.edited]
    }

    /// Starts a form: shows a new `field` empty with the keyboard, and a new `partner` over
    /// the form's other half. The last form's fields are gone, with any fill still on its way
    /// to them.
    pub fn focus(&mut self, field: &Field<'_>, partner: Option<&Field<'_>>) {
        RETURNS.set(false);
        self.refused = None;
        self.away_until = None;
        // SAFETY: the view and the delegate are live, and this is the main thread.
        let made = unsafe {
            new_field(&self.view, &self.delegate).zip(new_field(&self.view, &self.delegate))
        };
        let Some((first, second)) = made else { return };
        let old = std::mem::replace(&mut self.fields, [first, second]);
        self.last = [NSString::new(), NSString::new()];
        self.frames = [None; 2];
        let password = matches!(field.content, Content::Password | Content::NewPassword);
        self.edited = usize::from(password && partner.is_some());
        self.masked = [false; 2];
        self.masked[self.edited] = field.secure;
        self.masked[self.edited ^ 1] = partner.is_some_and(|other| other.secure);
        // SAFETY: live UITextFields on the main thread.
        unsafe {
            configure(self.edited(), field);
            let _: () = msg_send![self.edited(), setUserInteractionEnabled: true];
            let _: () = msg_send![self.edited(), setHidden: false];
            if let Some(partner) = partner {
                let second = &*self.fields[self.index(true)];
                configure(second, partner);
                let _: () = msg_send![second, setHidden: false];
            }
        }
        self.place(field.rect, partner.map(|partner| partner.rect));
        // SAFETY: as above. The new field takes the keyboard before the old ones go, so that
        // it stays up.
        unsafe {
            self.ask();
            old.iter().for_each(|field| remove(field));
        }
    }

    /// Moves the keyboard to the partner, which becomes the edited field. Both keep their
    /// text, content type and secure entry. `label` is the spoken name of the field that is
    /// edited now.
    pub fn switch(&mut self, label: &str) {
        RETURNS.set(false);
        self.refused = None;
        let label = NSString::from_str(label);
        // SAFETY: live UITextFields on the main thread.
        unsafe {
            let _: () = msg_send![self.edited(), setUserInteractionEnabled: false];
            self.edited = self.index(true);
            let _: () = msg_send![self.edited(), setAccessibilityLabel: &*label];
            let _: () = msg_send![self.edited(), setUserInteractionEnabled: true];
        }
        self.ask();
    }

    /// Asks for the keyboard for the edited field, and remembers a refusal.
    fn ask(&mut self) {
        // SAFETY: a UIResponder call on a live UITextField on the main thread.
        self.took_keyboard = unsafe { msg_send![self.edited(), becomeFirstResponder] };
        self.refused = (!self.took_keyboard).then(|| {
            let before = self.refused.map_or(0, |(times, _)| times);
            (before + 1, Instant::now())
        });
        self.keyboard_changed(self.took_keyboard);
    }

    fn keyboard_changed(&mut self, focused: bool) {
        let masked = self.masked[self.edited];
        self.first.focus(focused, masked);
        // A switch or a successful retry may already have text and a selection.
        if focused && masked {
            // SAFETY: text returns an NSString or nil.
            let text: Option<Retained<NSString>> = unsafe { msg_send![self.edited(), text] };
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                let selection = self.selection();
                self.restore(false, &text);
                self.select(selection);
            }
        }
    }

    /// Whether the partner has the keyboard, which only the platform gives it.
    pub fn partner_has_keyboard(&self) -> bool {
        let partner = &*self.fields[self.index(true)];
        // SAFETY: a UIResponder call on a live UITextField on the main thread.
        unsafe { msg_send![partner, isFirstResponder] }
    }

    /// The fields, then winit's view, which shows a keyboard too when UIKit makes it the
    /// first responder.
    fn responders(&self) -> [&AnyObject; 3] {
        [&self.fields[0], &self.fields[1], &self.view]
    }

    /// Whether one of the fields or winit's view has the keyboard.
    pub fn holds_keyboard(&self) -> bool {
        // SAFETY: UIResponder calls on live views on the main thread.
        self.responders()
            .into_iter()
            .any(|view| unsafe { msg_send![view, isFirstResponder] })
    }

    /// Empties and hides both fields and drops the keyboard, whichever of them has it.
    /// UIKit may refuse; `holds_keyboard` tells.
    pub fn blur(&mut self) {
        self.took_keyboard = false;
        self.first = Default::default();
        self.refused = None;
        // SAFETY: live views on the main thread.
        unsafe {
            for view in self.responders() {
                let holds: bool = msg_send![view, isFirstResponder];
                if holds {
                    let dropped: bool = msg_send![view, resignFirstResponder];
                    if !dropped {
                        let _: bool = msg_send![view, endEditing: true];
                    }
                }
            }
            for field in &self.fields {
                let _: () = msg_send![&**field, setHidden: true];
            }
        }
        self.write(false, "");
        self.write(true, "");
    }

    /// Keeps the fields over the game's, given in physical pixels.
    pub fn place(&mut self, field: [f32; 4], partner: Option<[f32; 4]>) {
        // SAFETY: winit's view is a live UIView on the main thread.
        let scale: f64 = unsafe { msg_send![&*self.view, contentScaleFactor] };
        let scale = if scale > 0. { scale } else { 1. };
        for (second, rect) in [(false, Some(field)), (true, partner)] {
            let i = self.index(second);
            let Some([x, y, width, height]) = rect else {
                continue;
            };
            let frame = Rect {
                x: f64::from(x) / scale,
                y: f64::from(y) / scale,
                width: (f64::from(width) / scale).max(1.),
                height: (f64::from(height) / scale).max(1.),
            };
            if self.frames[i] != Some(frame) {
                self.frames[i] = Some(frame);
                // SAFETY: a live UITextField on the main thread; the font is a UIFont or nil.
                unsafe {
                    let _: () = msg_send![&*self.fields[i], setFrame: frame];
                    // Taps place the caret near where the game draws that character.
                    if let Some(font) = class(c"UIFont") {
                        let font: Option<Retained<AnyObject>> =
                            msg_send![font, systemFontOfSize: (frame.height * 0.5).max(8.)];
                        let _: () = msg_send![&*self.fields[i], setFont: font.as_deref()];
                    }
                }
            }
        }
    }

    /// The field's text, when the player changed it since the last `write` or `changed`.
    pub fn changed(&mut self, partner: bool) -> Option<&str> {
        let i = self.index(partner);
        let field = &self.fields[i];
        // SAFETY: `text` returns the field's NSString (or nil); comparing it allocates
        // nothing.
        let text: Retained<NSString> = autoreleasepool(|_| unsafe {
            let text: Option<Retained<NSString>> = msg_send![&**field, text];
            text.unwrap_or_default()
        });
        if text.isEqualToString(&self.last[i]) {
            return None;
        }
        self.first.changed(partner);
        self.read = text.to_string();
        self.last[i] = text;
        Some(&self.read)
    }

    /// Replaces the field's text without it counting as the player's change.
    pub fn write(&mut self, partner: bool, text: &str) {
        let i = self.index(partner);
        let text = NSString::from_str(text);
        self.restore(partner, &text);
        self.last[i] = text;
    }

    fn restore(&self, partner: bool, text: &NSString) {
        let field = &*self.fields[self.index(partner)];
        // SAFETY: UITextField implements UIKeyInput. Both calls run on the main thread.
        unsafe {
            if self.first.insert(partner, text.is_empty()) {
                // Use the first insertion to restore the value, so the next key appends
                // or replaces just the selected range.
                let _: () = msg_send![field, setText: &*NSString::new()];
                let _: () = msg_send![field, insertText: text];
            } else {
                let _: () = msg_send![field, setText: text];
            }
        }
    }

    /// The edited field's selection as UTF-16 offsets, start then end.
    pub fn selection(&self) -> (u32, u32) {
        let field = self.edited();
        // SAFETY: UITextInput calls on a live UITextField on the main thread; positions come
        // from the same field.
        autoreleasepool(|_| unsafe {
            let range = retained(field!(field, "selectedTextRange"; *mut AnyObject));
            let begin = retained(field!(field, "beginningOfDocument"; *mut AnyObject));
            let (Some(range), Some(begin)) = (range, begin) else {
                return (0, 0);
            };
            let start: Retained<AnyObject> = msg_send![&*range, start];
            let end: Retained<AnyObject> = msg_send![&*range, end];
            let offset = |to: &AnyObject| -> u32 {
                let begin: *const AnyObject = &*begin;
                let offset = field!(
                    field, "offsetFromPosition:toPosition:",
                    begin => *const AnyObject, to => *const AnyObject; isize
                );
                offset.unwrap_or(0).max(0) as u32
            };
            (offset(&start), offset(&end))
        })
    }

    /// Selects UTF-16 offsets `start` to `end` in the edited field.
    pub fn select(&mut self, (start, end): (u32, u32)) {
        let field = self.edited();
        // SAFETY: as in `selection`; UIKit returns nil for an offset past the text.
        autoreleasepool(|_| unsafe {
            let Some(begin) = retained(field!(field, "beginningOfDocument"; *mut AnyObject)) else {
                return;
            };
            let position = |offset: u32| -> Option<Retained<AnyObject>> {
                let begin: *const AnyObject = &*begin;
                retained(field!(
                    field, "positionFromPosition:offset:",
                    begin => *const AnyObject, offset as isize => isize; *mut AnyObject
                ))
            };
            let (Some(from), Some(to)) = (position(start), position(end)) else {
                return;
            };
            let (from, to): (*const AnyObject, *const AnyObject) = (&*from, &*to);
            let range = retained(field!(
                field, "textRangeFromPosition:toPosition:",
                from => *const AnyObject, to => *const AnyObject; *mut AnyObject
            ));
            let range = range
                .as_deref()
                .map_or(std::ptr::null(), |r| r as *const AnyObject);
            field!(field, "setSelectedTextRange:", range => *const AnyObject; ());
        });
    }

    /// Whether Return was pressed since the last call.
    pub fn take_return(&mut self) -> bool {
        RETURNS.replace(false)
    }

    /// Whether the player closed the keyboard since `focus`, such as with iPad's hide key.
    /// A sheet over the game, such as a password manager's, takes the keyboard too. That does
    /// not count, nor does the time the keyboard needs to come back. A keyboard that UIKit
    /// keeps refusing counts as closed.
    pub fn dismissed(&mut self) -> bool {
        // SAFETY: a UIResponder call on a live UITextField on the main thread.
        let has_it: bool = unsafe { msg_send![self.edited(), isFirstResponder] };
        if self.covered() {
            self.away_until = Some(Instant::now() + RETURN_TIME);
            return false;
        }
        if has_it {
            self.away_until = None;
        } else if self.away_until.is_some_and(|until| Instant::now() < until)
            && !self.partner_has_keyboard()
        {
            return false;
        }
        if has_it || self.partner_has_keyboard() {
            self.refused = None;
        } else if let Some((times, last)) = self.refused {
            if last.elapsed() < ASK_AGAIN {
                return false;
            }
            if times >= ASKS {
                self.refused = None;
                return true;
            }
            self.ask();
            return false;
        }
        // The keyboard may also come up after `focus` was told no.
        let had_it = std::mem::replace(&mut self.took_keyboard, has_it);
        if has_it && !had_it {
            self.keyboard_changed(true);
        }
        had_it && !has_it
    }

    /// Whether the app is inactive or something is presented over the game.
    fn covered(&self) -> bool {
        // SAFETY: UIKit getters on the main thread; each may return nil.
        unsafe {
            if let Some(app) = class(c"UIApplication") {
                let app: Option<Retained<AnyObject>> = msg_send![app, sharedApplication];
                // UIApplicationStateActive is 0.
                let state: isize = app.map_or(0, |app| msg_send![&*app, applicationState]);
                if state != 0 {
                    return true;
                }
            }
            let window: Option<Retained<AnyObject>> = msg_send![&*self.view, window];
            let Some(window) = window else { return false };
            let root: Option<Retained<AnyObject>> = msg_send![&*window, rootViewController];
            let Some(root) = root else { return false };
            let shown: Option<Retained<AnyObject>> = msg_send![&*root, presentedViewController];
            shown.is_some()
        }
    }

    /// Whether an input method is composing text it has not committed.
    pub fn composing(&self) -> bool {
        // SAFETY: a UITextInput call on a live UITextField on the main thread.
        autoreleasepool(|_| unsafe {
            field!(self.edited(), "markedTextRange"; *mut AnyObject)
                .is_some_and(|marked| !marked.is_null())
        })
    }
}

impl Drop for TextFields {
    fn drop(&mut self) {
        // SAFETY: live UITextFields on the main thread.
        unsafe {
            self.fields.iter().for_each(|field| remove(field));
        }
    }
}

/// A hidden field with clear text above `view`, which takes no touches yet.
///
/// It goes beside the view, into its window. Winit's view takes typed text itself, and iOS fills
/// only the edited field of a form inside such a view: the other half of the login is lost.
///
/// # Safety
///
/// `view` is a live UIView and this runs on the main thread.
unsafe fn new_field(view: &AnyObject, delegate: &Delegate) -> Option<Retained<AnyObject>> {
    // SAFETY: the caller's guarantee; plain UIKit calls.
    unsafe {
        let clear: Retained<AnyObject> = msg_send![class(c"UIColor")?, clearColor];
        let field: Retained<AnyObject> = msg_send![class(c"UITextField")?, new];
        let _: () = msg_send![&*field, setTextColor: &*clear];
        let _: () = msg_send![&*field, setTintColor: &*clear];
        let _: () = msg_send![&*field, setBackgroundColor: &*clear];
        // UITextBorderStyleNone.
        let _: () = msg_send![&*field, setBorderStyle: 0isize];
        let _: () = msg_send![&*field, setDelegate: delegate];
        let _: () = msg_send![&*field, setHidden: true];
        let _: () = msg_send![&*field, setUserInteractionEnabled: false];
        let window: Option<Retained<AnyObject>> = msg_send![view, window];
        let parent = window.as_deref().unwrap_or(view);
        let _: () = msg_send![parent, addSubview: &*field];
        Some(field)
    }
}

/// Empties `field` and takes it off the screen for good.
///
/// # Safety
///
/// `field` is a live UITextField and this runs on the main thread.
unsafe fn remove(field: &AnyObject) {
    // SAFETY: the caller's guarantee.
    unsafe {
        let _: () = msg_send![field, setDelegate: std::ptr::null::<AnyObject>()];
        let _: bool = msg_send![field, resignFirstResponder];
        let _: () = msg_send![field, removeFromSuperview];
        let _: () = msg_send![field, setText: std::ptr::null::<NSString>()];
    }
}

/// Sets what `field` holds, and the keyboard and corrections that suit it.
///
/// # Safety
///
/// `field` is a live UITextField and this runs on the main thread.
unsafe fn configure(field: &AnyObject, spec: &Field<'_>) {
    let credential = spec.content != Content::Plain;
    // SAFETY: the content type constants are UIKit's immutable NSStrings.
    let content: Option<&NSString> = unsafe {
        match spec.content {
            Content::Plain => None,
            Content::Username => Some(UITextContentTypeUsername),
            Content::Password => Some(UITextContentTypePassword),
            Content::NewPassword => Some(UITextContentTypeNewPassword),
        }
    };
    let label = NSString::from_str(spec.label);
    // SAFETY: the caller's guarantee; the setters take an NSString or nil and integers from
    // UIKit's enums.
    unsafe {
        let content = content.map_or(std::ptr::null(), |c| c as *const NSString);
        field!(field, "setTextContentType:", content => *const NSString; ());
        field!(field, "setSecureTextEntry:", spec.secure => bool; ());
        // UITextAutocapitalizationTypeNone or Sentences.
        let capitalize: isize = if credential { 0 } else { 2 };
        field!(field, "setAutocapitalizationType:", capitalize => isize; ());
        // UITextAutocorrectionTypeNo or Default, and the same for spell checking.
        let correction: isize = if credential { 1 } else { 0 };
        field!(field, "setAutocorrectionType:", correction => isize; ());
        field!(field, "setSpellCheckingType:", correction => isize; ());
        let _: () = msg_send![field, setAccessibilityLabel: &*label];
    }
}

fn class(name: &std::ffi::CStr) -> Option<&'static AnyClass> {
    AnyClass::get(name)
}

/// The system pasteboard's text, or `None` when it holds none. iOS may ask the player to
/// allow the paste.
pub fn pasteboard_text() -> Option<String> {
    let pasteboard = class(c"UIPasteboard")?;
    // SAFETY: the general pasteboard is a process-wide UIKit object; `string` returns an
    // NSString or nil.
    autoreleasepool(|_| unsafe {
        let general: Option<Retained<AnyObject>> = msg_send![pasteboard, generalPasteboard];
        let text: Option<Retained<NSString>> = msg_send![&*general?, string];
        text.map(|text| text.to_string())
    })
}

/// Puts `text` on the system pasteboard.
pub fn set_pasteboard_text(text: &str) {
    try_set_pasteboard_text(text);
}

/// Returns whether the pasteboard was available for the write.
pub fn try_set_pasteboard_text(text: &str) -> bool {
    let Some(pasteboard) = class(c"UIPasteboard") else {
        return false;
    };
    let text = NSString::from_str(text);
    // SAFETY: as in `pasteboard_text`; `setString:` copies the NSString.
    autoreleasepool(|_| unsafe {
        let general: Option<Retained<AnyObject>> = msg_send![pasteboard, generalPasteboard];
        let Some(general) = general else {
            return false;
        };
        let _: () = msg_send![&*general, setString: &*text];
        true
    })
}
