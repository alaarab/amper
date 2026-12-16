#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
export function amper_graphics(event) { window.amper?.graphics?.(event); }
")]
extern "C" {
    pub(super) fn amper_graphics(event: &str);
}
