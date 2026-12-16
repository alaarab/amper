//! Browser visibility notifications for the platform event loop.
use super::{Platform, PlatformKind};

#[cfg(target_arch = "wasm32")]
use {
    super::PlatformEvent,
    std::{cell::Cell, rc::Rc},
    wasm_bindgen::{JsCast, closure::Closure},
    web_sys::{Document, VisibilityState},
};

/// Browser adapter that forwards page visibility changes during polling.
pub struct Web {
    #[cfg(target_arch = "wasm32")]
    visibility: Option<Visibility>,
}

impl Platform for Web {
    fn kind(&self) -> PlatformKind {
        PlatformKind::Web
    }

    #[cfg(target_arch = "wasm32")]
    fn poll(&mut self, events: &mut Vec<PlatformEvent>) {
        let Some(visibility) = &mut self.visibility else {
            return;
        };
        let (visible, changed) = visibility.pending.replace((visibility.emitted, false));
        if changed {
            // A tab can hide and show while requestAnimationFrame is paused.
            if visible == visibility.emitted {
                events.push(PlatformEvent::Visibility(!visible));
            }
            events.push(PlatformEvent::Visibility(visible));
            visibility.emitted = visible;
        }
    }
}

impl Default for Web {
    fn default() -> Self {
        Self::new()
    }
}

impl Web {
    /// Subscribe to tab visibility changes, including changes between frames.
    pub fn new() -> Self {
        Self {
            #[cfg(target_arch = "wasm32")]
            visibility: Visibility::new(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
struct Visibility {
    doc: Document,
    callback: Closure<dyn FnMut()>,
    pending: Rc<Cell<(bool, bool)>>,
    emitted: bool,
}

#[cfg(target_arch = "wasm32")]
impl Visibility {
    fn new() -> Option<Self> {
        let doc = web_sys::window()?.document()?;
        let visible = doc.visibility_state() == VisibilityState::Visible;
        let pending = Rc::new(Cell::new((visible, !visible)));
        let callback = {
            let doc = doc.clone();
            let pending = pending.clone();
            Closure::new(move || {
                pending.set((doc.visibility_state() == VisibilityState::Visible, true))
            })
        };
        doc.add_event_listener_with_callback("visibilitychange", callback.as_ref().unchecked_ref())
            .ok()?;
        Some(Self {
            doc,
            callback,
            pending,
            emitted: true,
        })
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for Visibility {
    fn drop(&mut self) {
        let _ = self.doc.remove_event_listener_with_callback(
            "visibilitychange",
            self.callback.as_ref().unchecked_ref(),
        );
    }
}
