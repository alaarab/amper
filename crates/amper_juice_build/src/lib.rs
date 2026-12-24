//! Builds a game's rules in Juice into the game, for browsers, phones and every game that ships.
//! They become C, which clang or gcc compiles for the game's target.
//!
//! ```no_run
//! // build.rs
//! fn main() {
//!     amper_juice_build::rules("rules");
//! }
//! ```
//!
//! The game opens them with `Rules::open(amper_juice::code!("rules"))`.
#![allow(
    clippy::disallowed_methods,
    reason = "a build script reads and writes files"
)]
use std::path::Path;

/// What the rules get from Amper, as the file `amper.juice`.
pub const TYPES: &str = include_str!("amper.juice");

/// Builds in the rules in a folder, which is relative to the game's Cargo.toml. It also puts
/// `amper.juice` there, as `Rules::open` does. A mistake in the rules stops the build, with the
/// file and line.
pub fn rules(folder: &str) {
    write_types(folder.as_ref())
        .unwrap_or_else(|e| juice::build::stop(&format!("{folder}/amper.juice: {e}")));
    code(folder);
}

/// The same for code that doesn't use `amper.juice`, for `Code::script`.
pub fn code(folder: &str) {
    juice::build::folder(folder, folder).unwrap_or_else(|e| juice::build::stop(&e));
}

/// Puts `amper.juice` in a folder of rules, if it isn't there or is an old one.
///
/// # Errors
/// Fails if the file can't be written.
pub fn write_types(folder: &Path) -> std::io::Result<()> {
    let file = folder.join("amper.juice");
    if std::fs::read_to_string(&file).is_ok_and(|text| text == TYPES) {
        return Ok(());
    }
    std::fs::write(file, TYPES)
}
