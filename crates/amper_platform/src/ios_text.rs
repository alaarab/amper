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

#![allow(unsafe_code)]

use objc2::{
    Encode, Encoding, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{AnyClass, AnyObject, NSObject},
};
use objc2_foundation::NSString;
use std::cell::Cell;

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
    Username,
    Password,
    /// A password being chosen; iOS may offer a strong one.
    NewPassword,
}

/// One field to show: what it holds, whether its text is hidden, its spoken name, and
/// where the game draws it in physical pixels (x, y, width, height).
#[derive(Clone, Copy, Debug)]
pub struct Field<'a> {
    pub content: Content,
    pub secure: bool,
    pub label: &'a str,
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

/// The two native fields, added to winit's view. Main thread only.
pub struct TextFields {
    view: Retained<AnyObject>,
    fields: [Retained<AnyObject>; 2],
    _delegate: Retained<Delegate>,
    /// Each field's text as last written or read, to notice the player's changes cheaply.
    last: [Retained<NSString>; 2],
    read: String,
    frames: [Option<Rect>; 2],
    shown: bool,
}

impl TextFields {
    /// Adds two hidden fields to `window`'s view. `None` off the main thread or for a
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
            let clear: Retained<AnyObject> = msg_send![class(c"UIColor")?, clearColor];
            let make = || -> Option<Retained<AnyObject>> {
                let field: Retained<AnyObject> = msg_send![class(c"UITextField")?, new];
                let _: () = msg_send![&*field, setTextColor: &*clear];
                let _: () = msg_send![&*field, setTintColor: &*clear];
                let _: () = msg_send![&*field, setBackgroundColor: &*clear];
                // UITextBorderStyleNone.
                let _: () = msg_send![&*field, setBorderStyle: 0isize];
                let _: () = msg_send![&*field, setDelegate: &*delegate];
                let _: () = msg_send![&*field, setHidden: true];
                let _: () = msg_send![&*view, addSubview: &*field];
                Some(field)
            };
            let fields = [make()?, make()?];
            Some(Self {
                view,
                fields,
                _delegate: delegate,
                last: [NSString::new(), NSString::new()],
                read: String::new(),
                frames: [None; 2],
                shown: false,
            })
        }
    }

    /// Shows `field` empty with the keyboard, and `partner` over the form's other half.
    pub fn focus(&mut self, field: &Field<'_>, partner: Option<&Field<'_>>) {
        RETURNS.set(false);
        let [primary, second] = &self.fields;
        // SAFETY: both fields are live UITextFields; all calls are on the main thread.
        unsafe {
            // A field changes its keyboard and content type only while it has no keyboard.
            let _: bool = msg_send![&**primary, resignFirstResponder];
            configure(primary, field);
            let _: () = msg_send![&**primary, setUserInteractionEnabled: true];
            let _: () = msg_send![&**primary, setHidden: false];
            match partner {
                Some(partner) => {
                    configure(second, partner);
                    let _: () = msg_send![&**second, setUserInteractionEnabled: false];
                    let _: () = msg_send![&**second, setHidden: false];
                }
                None => {
                    let _: () = msg_send![&**second, setHidden: true];
                }
            }
        }
        self.write(false, "");
        self.write(true, "");
        self.frames = [None; 2];
        self.place(field.rect, partner.map(|partner| partner.rect));
        // SAFETY: as above.
        let _: bool = unsafe { msg_send![&*self.fields[0], becomeFirstResponder] };
        self.shown = true;
    }

    /// Empties and hides both fields and drops the keyboard.
    pub fn blur(&mut self) {
        if !std::mem::take(&mut self.shown) {
            return;
        }
        // SAFETY: live UITextFields on the main thread.
        unsafe {
            let _: bool = msg_send![&*self.fields[0], resignFirstResponder];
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
        for (i, rect) in [Some(field), partner].into_iter().enumerate() {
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
        let i = usize::from(partner);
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
        self.read = text.to_string();
        self.last[i] = text;
        Some(&self.read)
    }

    /// Replaces the field's text without it counting as the player's change.
    pub fn write(&mut self, partner: bool, text: &str) {
        let i = usize::from(partner);
        let text = NSString::from_str(text);
        // SAFETY: a live UITextField on the main thread.
        unsafe {
            let _: () = msg_send![&*self.fields[i], setText: &*text];
        }
        self.last[i] = text;
    }

    /// The edited field's selection as UTF-16 offsets, start then end.
    pub fn selection(&self) -> (u32, u32) {
        let field = &*self.fields[0];
        // SAFETY: UITextInput calls on a live UITextField on the main thread; positions come
        // from the same field.
        autoreleasepool(|_| unsafe {
            let range: Option<Retained<AnyObject>> = msg_send![field, selectedTextRange];
            let Some(range) = range else {
                return (0, 0);
            };
            let begin: Retained<AnyObject> = msg_send![field, beginningOfDocument];
            let start: Retained<AnyObject> = msg_send![&*range, start];
            let end: Retained<AnyObject> = msg_send![&*range, end];
            let offset = |to: &AnyObject| -> u32 {
                let offset: isize = msg_send![field, offsetFromPosition: &*begin, toPosition: to];
                offset.max(0) as u32
            };
            (offset(&start), offset(&end))
        })
    }

    /// Selects UTF-16 offsets `start` to `end` in the edited field.
    pub fn select(&mut self, (start, end): (u32, u32)) {
        let field = &*self.fields[0];
        // SAFETY: as in `selection`; UIKit returns nil for an offset past the text.
        autoreleasepool(|_| unsafe {
            let begin: Retained<AnyObject> = msg_send![field, beginningOfDocument];
            let position = |offset: u32| -> Option<Retained<AnyObject>> {
                msg_send![field, positionFromPosition: &*begin, offset: offset as isize]
            };
            let (Some(from), Some(to)) = (position(start), position(end)) else {
                return;
            };
            let range: Option<Retained<AnyObject>> =
                msg_send![field, textRangeFromPosition: &*from, toPosition: &*to];
            let _: () = msg_send![field, setSelectedTextRange: range.as_deref()];
        });
    }

    /// Whether Return was pressed since the last call.
    pub fn take_return(&mut self) -> bool {
        RETURNS.replace(false)
    }

    /// Whether an input method is composing text it has not committed.
    pub fn composing(&self) -> bool {
        // SAFETY: a UITextInput call on a live UITextField on the main thread.
        autoreleasepool(|_| unsafe {
            let marked: Option<Retained<AnyObject>> = msg_send![&*self.fields[0], markedTextRange];
            marked.is_some()
        })
    }
}

impl Drop for TextFields {
    fn drop(&mut self) {
        // SAFETY: live UITextFields on the main thread.
        unsafe {
            let _: bool = msg_send![&*self.fields[0], resignFirstResponder];
            for field in &self.fields {
                let _: () = msg_send![&**field, setDelegate: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&**field, removeFromSuperview];
            }
        }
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
        let _: () = msg_send![field, setTextContentType: content];
        let _: () = msg_send![field, setSecureTextEntry: spec.secure];
        // UITextAutocapitalizationTypeNone or Sentences.
        let _: () =
            msg_send![field, setAutocapitalizationType: if credential { 0isize } else { 2 }];
        // UITextAutocorrectionTypeNo or Default, and the same for spell checking.
        let correction: isize = if credential { 1 } else { 0 };
        let _: () = msg_send![field, setAutocorrectionType: correction];
        let _: () = msg_send![field, setSpellCheckingType: correction];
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
    let Some(pasteboard) = class(c"UIPasteboard") else {
        return;
    };
    let text = NSString::from_str(text);
    // SAFETY: as in `pasteboard_text`; `setString:` copies the NSString.
    autoreleasepool(|_| unsafe {
        let general: Option<Retained<AnyObject>> = msg_send![pasteboard, generalPasteboard];
        if let Some(general) = general {
            let _: () = msg_send![&*general, setString: &*text];
        }
    });
}
