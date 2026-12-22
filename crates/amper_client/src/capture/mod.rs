//! Capture and instrumentation for the shared client frame driver.

pub mod trace;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod readback;

#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
mod session;
#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
mod video;

#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
pub use crate::headless::Image;
#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
pub use session::{CameraMatrices, Capture, FixedStep};
#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
pub use video::VideoPipe;

#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
pub(crate) mod startup;
