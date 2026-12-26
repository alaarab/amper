//! Builds a game's rules in Koob into the game, for browsers, phones and every game that ships.
//! They become C, which clang or gcc compiles for the game's target. The `main` of build.rs says:
//!
//! ```no_run
//! amper_koob_build::rules("rules");
//! ```
//!
//! The game opens them with `Rules::open(amper_koob::code!("rules"))`.
#![allow(
    clippy::disallowed_methods,
    reason = "a build script reads and writes files"
)]
use std::path::Path;
mod network;
pub use network::{Network, network};

/// What the rules get from Amper, as the file `amper.koob`.
pub const TYPES: &str = include_str!("amper.koob");

/// Builds in the rules in a folder, which is relative to the game's Cargo.toml. It also puts
/// `amper.koob` there, as `Rules::open` does. A mistake in the rules stops the build, with the
/// file and line.
pub fn rules(folder: &str) {
    write_types(folder.as_ref())
        .unwrap_or_else(|e| koob::build::stop(&format!("{folder}/amper.koob: {e}")));
    code(folder);
}

/// The same for code that doesn't use `amper.koob`, for `Code::script`.
pub fn code(folder: &str) {
    koob::build::folder(folder, folder).unwrap_or_else(|e| koob::build::stop(&e));
}

/// Puts `amper.koob` in a folder of rules, if it isn't there or is an old one.
///
/// # Errors
/// Fails if the file can't be written.
pub fn write_types(folder: &Path) -> std::io::Result<()> {
    let file = folder.join("amper.koob");
    if std::fs::read_to_string(&file).is_ok_and(|text| text == TYPES) {
        return Ok(());
    }
    std::fs::write(file, TYPES)
}
