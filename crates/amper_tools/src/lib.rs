//! Verification tools: network simulation, trace comparison and visual golden reports.
//!
//! The tools are generic over a game's simulation and replicator. `netsim` runs a real match
//! and client sessions on a virtual clock with configurable latency, loss and jitter, then
//! reports bandwidth and corrections. `parity` compares JSONL traces byte-first and explains
//! the first semantic difference. `golden` renders a replay-backed scene and scores it against
//! reference images. Game-specific glue, such as a trace writer, lives with the game.
//!
//! # Main types
//!
//! - [`netsim`]: [`netsim::run_demo`] for a built-in match, [`netsim::run`] for your game,
//!   [`netsim::Config`], [`netsim::Report`] and link presets.
//! - [`parity`]: [`parity::first_difference`], [`parity::sha256`],
//!   [`parity::DigestWriter`] and [`parity::Difference`].
//! - `golden`: `command`, `render_command`, `SceneManifest` and score reports, with `golden`.
//! - `capture` on Unix records still images and tick-addressed clips.
//! - `editor` launches the desktop scene editor and supports native hot reload.
//!
//! # Features
//!
//! - `cli` (default): the `amper` command and its dependencies.
//! - `editor` (default): the `editor` module, project manager, plugins and hot reload.
//!   Games that use only `netsim`, `capture` or `golden` set `default-features = false`.
//! - `golden`: builds the `golden` module, which needs the client, PNG and glTF dependencies.
//!
//! # Platform notes
//!
//! The tools are native-only. `golden` can render without a display through the client's
//! headless mode, using a software Vulkan driver where no GPU is present.
//!
//! # Example
//!
//! Hashing a trace exactly as the parity tool does:
//!
//! ```
//! use amper_tools::parity;
//!
//! # fn main() -> std::io::Result<()> {
//! let digest = parity::sha256(&b"tick 0\n"[..])?;
//! assert_eq!(digest.len(), 64);
//! # Ok(())
//! # }
//! ```

#[cfg(all(
    feature = "editor",
    not(any(target_arch = "wasm32", target_os = "android"))
))]
pub mod editor;
pub mod netsim;
pub mod parity;

#[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
pub mod golden;

/// Whether verification is running under CI.
#[doc(hidden)]
pub fn in_ci() -> bool {
    std::env::var("CI").is_ok_and(|value| {
        !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
    })
}

#[cfg(unix)]
pub mod capture;
