//! Startup marks for the browser bench: `performance.getEntriesByType("mark")` returns one entry per phase.
//!
//! The marks are cheap and browser only; the module is not compiled for native targets.

use std::cell::RefCell;

/// Records `name` once per page.
pub(crate) fn mark(name: &str) {
    record(name, None);
}

/// Records `name` once per page with the pipeline counts as its `detail` object.
pub(crate) fn mark_counts(name: &str, counts: amper_render::pipeline_stats::PipelineCounts) {
    let detail = js_sys::Object::new();
    for (key, value) in [
        ("renderPipelines", counts.render),
        ("computePipelines", counts.compute),
        ("shaderModules", counts.shader_modules),
        ("materials", counts.materials),
        ("post", counts.post),
        ("vfx", counts.vfx),
        ("ui", counts.ui),
        ("shell", counts.shell),
    ] {
        let _ = js_sys::Reflect::set(
            &detail,
            &key.into(),
            &wasm_bindgen::JsValue::from_f64(value as f64),
        );
    }
    record(name, Some(&detail));
}

/// Makes `bytes` of memory free, growing the page's memory in one step. The allocator otherwise
/// asks the browser for 64 KiB at a time as it runs out, and each of those takes a good part of
/// a millisecond. A phone that refuses this much at once still gets the memory piece by piece.
pub(crate) fn reserve_memory(bytes: usize) {
    let mut room = Vec::<u8>::new();
    if room.try_reserve_exact(bytes).is_err() {
        log::warn!("the browser did not reserve {} MiB at once", bytes >> 20);
    }
    drop(std::hint::black_box(room));
}

fn record(name: &str, detail: Option<&js_sys::Object>) {
    thread_local! {
        static MARKED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    MARKED.with(|marked| {
        let mut marked = marked.borrow_mut();
        if marked.iter().any(|entry| entry == name) {
            return;
        }
        if let Some(performance) = web_sys::window().and_then(|window| window.performance()) {
            if let Some(detail) = detail {
                let options = web_sys::PerformanceMarkOptions::new();
                options.set_detail(detail.as_ref());
                let _ = performance.mark_with_mark_options(name, &options);
            } else {
                let _ = performance.mark(name);
            }
        }
        marked.push(name.to_owned());
    });
}
