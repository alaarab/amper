//! Browser canvas status attributes and the `amper-status` DOM event.

use super::SurfaceStatus;
use wasm_bindgen::JsValue;
use web_sys::{CustomEvent, CustomEventInit, HtmlCanvasElement};
use winit::{platform::web::WindowExtWebSys, window::Window};

impl SurfaceStatus {
    pub(crate) fn attribute(self) -> &'static str {
        match self {
            Self::Presenting => "presenting",
            Self::NotPresenting => "not-presenting",
            Self::Unchecked => "unchecked",
        }
    }
}

/// Sets the canvas status attribute on the window's canvas and dispatches the status event.
pub(crate) fn set_window_status(window: &Window, status: &str) {
    if let Some(canvas) = window.canvas() {
        set_canvas_status(&canvas, status);
    } else {
        log::warn!("client shell: missing application canvas for status {status}");
    }
}

/// Sets the canvas status attribute and dispatches the status event on an existing canvas.
pub(crate) fn set_canvas_status(canvas: &HtmlCanvasElement, status: &str) {
    if canvas.get_attribute("data-amper-status").as_deref() == Some(status) {
        return;
    }
    if let Err(error) = canvas.set_attribute("data-amper-status", status) {
        log::warn!("client shell: setting data-amper-status: {error:?}");
    }
    let init = CustomEventInit::new();
    init.set_detail(&JsValue::from_str(status));
    match CustomEvent::new_with_event_init_dict("amper-status", &init) {
        Ok(event) => {
            if let Err(error) = canvas.dispatch_event(&event) {
                log::warn!("client shell: dispatching amper-status: {error:?}");
            }
        }
        Err(error) => log::warn!("client shell: creating amper-status event: {error:?}"),
    }
}

/// Records a startup failure on the canvas and marks its status as failed.
pub(crate) fn set_window_failed(window: &Window, error: &str) {
    let Some(canvas) = window.canvas() else {
        return;
    };
    if let Err(error) = canvas.set_attribute("data-amper-error", error) {
        log::warn!("client shell: setting data-amper-error: {error:?}");
    }
    set_canvas_status(&canvas, "failed");
}

/// Publishes cumulative pipeline metrics on the canvas as `data-amper-pipelines`.
pub(crate) fn set_window_pipeline_stats(
    window: &Window,
    stats: crate::render::pipeline_stats::PipelineStartupStats,
) {
    if let Some(canvas) = window.canvas()
        && let Err(error) = canvas.set_attribute("data-amper-pipelines", &stats.to_string())
    {
        log::warn!("client shell: setting data-amper-pipelines: {error:?}");
    }
}

/// Shows (or with `None` clears) a loading-progress line for the page: the canvas
/// `data-amper-progress` attribute and an `amper-progress` event whose detail is the text.
pub(crate) fn set_window_progress(window: &Window, text: Option<&str>) {
    let Some(canvas) = window.canvas() else {
        return;
    };
    let result = match text {
        Some(text) => canvas.set_attribute("data-amper-progress", text),
        None => canvas.remove_attribute("data-amper-progress"),
    };
    if let Err(error) = result {
        log::warn!("client shell: setting data-amper-progress: {error:?}");
    }
    let init = CustomEventInit::new();
    init.set_detail(&JsValue::from_str(text.unwrap_or_default()));
    if let Ok(event) = CustomEvent::new_with_event_init_dict("amper-progress", &init)
        && let Err(error) = canvas.dispatch_event(&event)
    {
        log::warn!("client shell: dispatching amper-progress: {error:?}");
    }
}
