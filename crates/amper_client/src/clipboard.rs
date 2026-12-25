//! The clipboard that text entry pastes from and copies to.

use crate::ui::Clipboard;

/// The window shell's clipboard, or a scripted one that never touches the system's.
pub(crate) enum HostClipboard {
    /// On the web the browser's clipboard belongs to `WebIme`'s input element.
    #[cfg(target_arch = "wasm32")]
    None,
    /// Scripted clients: text from `Headless::set_clipboard` or a copy from a field.
    Memory(Option<String>),
    /// The system clipboard, opened on the first paste or copy.
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    System(System),
    /// UIKit's general pasteboard.
    #[cfg(target_os = "ios")]
    Pasteboard,
}

impl HostClipboard {
    /// The window shell's clipboard on this platform.
    pub(crate) fn window() -> Self {
        #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
        return Self::System(System::default());
        #[cfg(target_os = "ios")]
        return Self::Pasteboard;
        #[cfg(not(any(
            target_arch = "wasm32",
            target_os = "windows",
            target_os = "macos",
            target_os = "linux",
            target_os = "ios"
        )))]
        return Self::Memory(None);
        #[cfg(target_arch = "wasm32")]
        Self::None
    }
}

impl Clipboard for HostClipboard {
    fn paste(&mut self) -> Option<String> {
        match self {
            #[cfg(target_arch = "wasm32")]
            Self::None => None,
            Self::Memory(text) => text.clone(),
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            Self::System(system) => system.paste(),
            #[cfg(target_os = "ios")]
            Self::Pasteboard => crate::platform::ios_text::pasteboard_text(),
        }
    }

    fn copy(&mut self, text: &str) {
        self.try_copy(text);
    }

    fn try_copy(&mut self, text: &str) -> bool {
        match self {
            #[cfg(target_arch = "wasm32")]
            Self::None => false,
            Self::Memory(slot) => {
                *slot = Some(text.to_owned());
                true
            }
            #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
            Self::System(system) => system.copy(text),
            #[cfg(target_os = "ios")]
            Self::Pasteboard => crate::platform::ios_text::try_set_pasteboard_text(text),
        }
    }
}

/// Opened lazily: nothing reaches the OS until a paste or copy shortcut. A clipboard that
/// fails to open stays closed, and a failed read or write does nothing; the first failure
/// logs one line and later ones are silent.
#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
#[derive(Default)]
pub(crate) struct System {
    clipboard: Option<arboard::Clipboard>,
    unavailable: bool,
    warned: bool,
}

#[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
impl System {
    fn open(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.clipboard.is_none() && !self.unavailable {
            amper_client_core::heap_scope!(Ui);
            match arboard::Clipboard::new() {
                Ok(clipboard) => self.clipboard = Some(clipboard),
                Err(error) => {
                    self.unavailable = true;
                    self.warn("clipboard unavailable", &error);
                }
            }
        }
        self.clipboard.as_mut()
    }

    fn paste(&mut self) -> Option<String> {
        amper_client_core::heap_scope!(Ui);
        match self.open()?.get_text() {
            Ok(text) => Some(text),
            // An empty clipboard, or one holding an image.
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => {
                self.warn("could not read the clipboard", &error);
                None
            }
        }
    }

    fn copy(&mut self, text: &str) -> bool {
        amper_client_core::heap_scope!(Ui);
        let Some(clipboard) = self.open() else {
            return false;
        };
        if let Err(error) = clipboard.set_text(text) {
            self.warn("could not write the clipboard", &error);
            return false;
        }
        true
    }

    fn warn(&mut self, what: &str, error: &arboard::Error) {
        if !std::mem::replace(&mut self.warned, true) {
            log::warn!("{what}: {error}");
        }
    }
}
