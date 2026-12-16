//! Developer-owned diagnostics. Capture locally, then ask on the next launch.
pub mod consent;
#[cfg(not(target_arch = "wasm32"))]
mod frames;
#[cfg(not(target_arch = "wasm32"))]
mod queue;
#[cfg(not(target_arch = "wasm32"))]
pub use queue::*;
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "windows"
))]
pub mod native;

/// Browser hosts can persist this text in their own storage and ask on restart.
/// The callback must not panic or attempt network delivery.
#[cfg(target_arch = "wasm32")]
pub fn install_browser_hook(save: impl Fn(&str) + Send + Sync + 'static) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        save(&info.to_string());
        previous(info);
    }));
}
