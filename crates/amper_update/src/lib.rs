//! Self-update for a packaged game.
//!
//! The crate covers both ends of an update: a server can serve a release directory with
//! [`Release`], and a client can compare, download, verify and swap in a newer one. It owns no
//! transport and starts no threads; the game supplies a fetch function and decides when to
//! relaunch, so an update fits into its own loading screen.
//!
//! # Main types
//!
//! - [`Manifest`]: a version, certificate pins, regions and one [`FileEntry`] per file.
//! - [`Release`]: a directory served as `manifest.json` plus files addressed by hash.
//! - [`plan`]: the files a client lacks, computed without trusting local timestamps.
//! - [`download`]: fetch those files into a staging directory, checking size and hash.
//! - [`download_resumable`]: the same, but a try that fails keeps its bytes for the next one.
//! - [`apply`]: swap staged files into place, keeping a backup until the next start.
//! - [`recover`]: at every start, finish an update or repair one that stopped halfway.
//! - [`cleanup`]: remove backups and staging left by an earlier run.
//! - [`relaunch`]: start the new executable and exit the current one.
//! - [`Region`]: a server address with its certificate pin, for the client's server list.
//! - [`SideFile`]: a small signed file beside the release that changes more often than the build.
//!   It is signed at publish, and fetched, checked and never replaced by an older one.
//!
//! # Features
//!
//! - `http`: `http::HttpSource`, downloads from a plain HTTPS host (a CDN bucket holding the
//!   release directory), resuming a cut file with `Range`. Off by default.
//!
//! # Platform notes
//!
//! The program always has a whole file under its name. On Linux and macOS [`apply`] replaces it
//! in one rename. Windows refuses that while it runs: there the new program waits as
//! `<name>.update-new`, [`relaunch`] starts it under that name, and [`recover`] in the new
//! program takes the old name, in one rename, once the old program has closed. So a game calls
//! [`recover`] at the top of `main`.
//!
//! # Example
//!
//! Rejecting a path that would escape the install directory:
//!
//! ```
//! use amper_update::safe_path;
//!
//! assert!(safe_path("bin/game").is_some());
//! assert!(safe_path("../outside").is_none());
//! assert!(safe_path("/etc/passwd").is_none());
//! ```
//!
//! A release is a directory of files and a [Manifest] listing each one's path, size and SHA-256.
//! The game's server serves both read-only ([Release]): `GET /update/manifest.json` and
//! `GET /update/files/<sha256>`. Files are found by hash through the manifest, so a request can
//! never name a path. A client compares the server's manifest with what it has ([plan]),
//! downloads only the files that differ into a staging directory, checks each one's size and hash
//! while writing it ([download]), then swaps them in ([apply]). Every replaced file is kept as
//! `<name>.update-old` and put back if any later step fails, or at the next start if the process
//! stopped halfway. The caller then starts the new executable ([relaunch]) and exits; the next
//! start removes the old copies ([cleanup]).
//! A file an earlier release installed and the new one no longer lists is deleted.
//!
//! A game whose builds differ by platform keeps one release per platform ([Releases]), and each
//! client asks for its own ([PLATFORM], [manifest_path], [file_path]).
//!
//! The transport is the caller's: [download] takes a fetch function that writes one file's body.
//! With [download_resumable] that function also gets the byte to start at.
//!
//! Setting `AMPER_NO_UPDATE` ([NO_UPDATE_ENV]) turns updates off for the process: [plan] finds
//! nothing to fetch, and [download] and [apply] refuse. A build under test then stays the build
//! it is, even when the server offers another one.

mod client;
#[cfg(feature = "http")]
pub mod http;
mod manifest;
mod regions;
mod release;
mod side;
mod swap;

pub use client::{Plan, apply, cleanup, download, download_resumable, plan, relaunch};
pub use manifest::{FileEntry, Manifest, hash_file, safe_path};
pub use regions::{MAX_REGIONS, Region, check_regions, parse_regions, regions_json};
pub use release::{Release, Releases, Response};
pub use side::{MAX_SIDE_FILE, SideAnswer, SideCopy, SideFile, SideRefusal};
pub use swap::{Recovered, recover};

/// Where the server answers with the manifest.
pub const MANIFEST_PATH: &str = "/update/manifest.json";
/// Prefix of a file request; the rest of the path is the file's SHA-256 in lowercase hex.
pub const FILES_PREFIX: &str = "/update/files/";
/// This build's platform, as a server with one release per platform ([Releases]) names it.
pub const PLATFORM: &str = if cfg!(target_os = "windows") {
    "windows"
} else if cfg!(target_os = "macos") {
    "macos"
} else {
    "linux"
};

/// Where a server with one release per platform answers with `platform`'s manifest.
pub fn manifest_path(platform: &str) -> String {
    format!("/update/{platform}/manifest.json")
}

/// The request for the file with this SHA-256 in `platform`'s release.
pub fn file_path(platform: &str, sha256: &str) -> String {
    format!("/update/{platform}/files/{sha256}")
}

/// Set to any value except empty or `0` to turn updates off ([updates_off]).
pub const NO_UPDATE_ENV: &str = "AMPER_NO_UPDATE";

/// Whether [NO_UPDATE_ENV] turns updates off for this process. [plan] then returns an empty plan,
/// so a game reports its build as current, and [download] and [apply] fail without touching the
/// install.
pub fn updates_off() -> bool {
    std::env::var_os(NO_UPDATE_ENV).is_some_and(|value| !value.is_empty() && value != "0")
}

/// The manifest of the files in place, kept in the install directory.
pub const LOCAL_MANIFEST: &str = "update-manifest.json";
/// Downloads wait here, in the install directory, until every one has been checked.
pub const STAGING_DIR: &str = "update-staging";
/// Suffix of a new program that waits for the running one to close (Windows).
pub const NEW_SUFFIX: &str = ".update-new";
/// Suffix of a replaced file kept until the next start.
pub const OLD_SUFFIX: &str = ".update-old";
/// Suffix of a directory with the player's own files, after a release put a file in its place.
/// The updater never deletes it.
pub const KEPT_SUFFIX: &str = ".update-kept";
/// The largest manifest a client accepts.
pub const MAX_MANIFEST: u64 = 4 << 20;
/// The largest file a manifest may list.
pub const MAX_FILE: u64 = 2 << 30;
/// The most files a manifest may list.
pub const MAX_FILES: usize = 20_000;

#[cfg(test)]
mod tests;
