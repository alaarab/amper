//! Browser fullscreen is a one-shot request. A failed request or Escape must not
//! make the next key press put the player back into fullscreen.
use std::cell::Cell;

#[derive(Default)]
pub(super) struct Fullscreen {
    pending: Cell<bool>,
    warned: Cell<bool>,
}

impl Fullscreen {
    fn queue(&self, wanted: bool, available: bool) {
        self.pending.set(wanted && available);
        if wanted && !available {
            self.failed("unavailable");
        }
    }

    fn gesture(
        &self,
        available: impl FnOnce() -> bool,
        request: impl FnOnce() -> Result<(), String>,
    ) {
        if self.pending.take() {
            if !available() {
                self.failed("unavailable");
            } else if let Err(error) = request() {
                self.failed(&error);
            }
        }
    }

    fn failed(&self, reason: &str) {
        if !self.warned.replace(true) {
            super::warn(&format!("browser fullscreen failed ({reason})"));
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::Fullscreen;
    use std::rc::Rc;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{Document, HtmlCanvasElement};

    fn property(object: &JsValue, key: &str) -> Option<JsValue> {
        js_sys::Reflect::get(object, &key.into()).ok()
    }

    fn enabled(doc: &Document) -> bool {
        ["fullscreenEnabled", "webkitFullscreenEnabled"]
            .iter()
            .any(|key| property(doc, key).and_then(|value| value.as_bool()) == Some(true))
    }

    impl Fullscreen {
        pub(in super::super) fn apply(self: &Rc<Self>, canvas: &HtmlCanvasElement, wanted: bool) {
            let doc = canvas.owner_document();
            let active = doc.as_ref().is_some_and(|doc| {
                ["fullscreenElement", "webkitFullscreenElement"]
                    .iter()
                    .any(|key| {
                        property(doc, key)
                            .is_some_and(|element| js_sys::Object::is(&element, canvas))
                    })
            });
            self.queue(wanted && !active, doc.as_ref().is_some_and(enabled));
            if !wanted
                && active
                && let Some(doc) = doc
                && let Err(error) = self.call(&doc, ["exitFullscreen", "webkitExitFullscreen"])
            {
                self.failed(&error);
            }
        }

        pub(in super::super) fn activate(self: &Rc<Self>, canvas: &HtmlCanvasElement) {
            self.gesture(
                || canvas.owner_document().as_ref().is_some_and(enabled),
                || self.call(canvas, ["requestFullscreen", "webkitRequestFullscreen"]),
            );
        }

        // Call synchronously inside the trusted event. Both a thrown exception and
        // a rejected promise are recoverable. Older WebKit returns undefined.
        fn call(self: &Rc<Self>, target: &JsValue, names: [&str; 2]) -> Result<(), String> {
            let method = names
                .into_iter()
                .find_map(|name| property(target, name)?.dyn_into::<js_sys::Function>().ok())
                .ok_or("missing fullscreen method")?;
            let result = method.call0(target).map_err(|error| format!("{error:?}"))?;
            if let Ok(promise) = result.dyn_into::<js_sys::Promise>() {
                let state = Rc::clone(self);
                wasm_bindgen_futures::spawn_local(async move {
                    if let Err(error) = wasm_bindgen_futures::JsFuture::from(promise).await {
                        state.failed(&format!("{error:?}"));
                    }
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_requires_support_and_one_gesture_and_does_not_retry_failure() {
        let state = Fullscreen::default();
        let attempts = Cell::new(0);
        let request = || {
            attempts.set(attempts.get() + 1);
            Err("denied".into())
        };
        state.queue(true, false);
        state.gesture(|| true, request);
        assert!(state.warned.get());
        assert_eq!(attempts.get(), 0);

        let state = Fullscreen::default();
        state.queue(true, true);
        assert_eq!(attempts.get(), 0);
        state.gesture(|| true, request);
        assert!(state.warned.get());
        state.gesture(|| true, request);
        assert_eq!(attempts.get(), 1);

        state.queue(true, true);
        state.gesture(|| false, request);
        state.queue(true, true);
        state.queue(false, true);
        state.gesture(|| true, request);
        assert_eq!(attempts.get(), 1);
    }
}
