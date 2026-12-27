//! Account names, credentials and password sign-in shared by clients and servers.
//!
//! The crate defines the request and reply types for a password account service, the secret
//! wrappers that keep passwords and session tokens out of logs, and the name policy used by
//! both ends. The optional `server` module implements the service over SQLite; the optional
//! `client-native` module remembers a session token between runs.
//!
//! # Main types
//!
//! - [`Password`]: a password that zeroes its bytes on drop and prints as `[private]`.
//! - [`Token`]: a 32-byte session token with the same handling.
//! - [`Request`] and [`Reply`]: create, sign in, resume, sign out and change password.
//! - [`Remembered`]: guest or a saved session token.
//! - [`names`]: display-name and room-name validation, reserved words and profanity.
//! - `server`: the account table, Argon2 verification, sessions and rate limits.
//! - `remembered`: load and save a session token in the client's config directory.
//!
//! # Features
//!
//! - `client`: the async HTTPS client on native and wasm, with native session storage.
//! - `screens`: the client plus themed sign-in and guest screens.
//! - `service`: the native HTTPS binary. See "Run your own account service" in the book.
//! - `ticket` verification is always available. Signing requires `server`.
//!
//! - `client-native`: builds the `remembered` module. Native clients only; not `wasm32`.
//! - `server`: builds the `server` module and its SQLite, Argon2 and random dependencies.
//!
//! The base types need no feature and build for native and `wasm32`.
//!
//! # Platform notes
//!
//! A browser client cannot write the remembered session file, so it keeps a token in memory
//! for the page's lifetime. The server module is native-only.
//!
//! # Example
//!
//! Validating a player name with the same rules a server applies:
//!
//! ```
//! use amper_accounts::names;
//!
//! assert!(names::player("Windrider").is_ok());
//! assert!(names::player("a").is_err());
//! ```

/// Shared account relationships and presence.
pub mod friends;
pub mod names;
#[cfg(all(feature = "client-native", not(target_arch = "wasm32")))]
pub mod remembered;
#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
pub mod server;

use serde::{Deserialize, Serialize};
use std::fmt;
use zeroize::Zeroize;

pub const MAX_PASSWORD_BYTES: usize = 128;
pub const MIN_PASSWORD_CHARS: usize = 12;

/// A password in memory. It zeroes its bytes on drop and its `Debug` output is `[private]`,
/// so it is safe to include in a request value that a log formats.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    pub fn new(value: String) -> Self {
        Self(value)
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[private]")
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// A session token. It zeroes its bytes on drop and prints as `[private]`; send it back only
/// in a [`Request`] that resumes or ends the session.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token([u8; 32]);

impl Token {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[private]")
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// One client request to the account service. Serialize it as JSON; unknown fields are
/// rejected so a typo fails instead of silently doing nothing.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Request {
    Create {
        username: String,
        password: Password,
    },
    SignIn {
        username: String,
        password: Password,
    },
    Resume {
        token: Token,
    },
    SignOut {
        token: Token,
    },
    ChangePassword {
        token: Token,
        current: Password,
        replacement: Password,
    },
}

/// The service's answer to a [`Request`]: signed in with an optional token, signed out, or
/// refused with a player-facing message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    SignedIn {
        username: String,
        token: Option<Token>,
    },
    SignedOut,
    Refused {
        message: String,
        expired: bool,
    },
}

/// What the client kept from the last run: no account, or a session token to resume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Remembered {
    Guest,
    Session(Token),
}
pub mod ticket;

#[cfg(any(feature = "service", feature = "client"))]
pub mod api;
#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
#[cfg_attr(target_arch = "wasm32", path = "device_web.rs")]
mod device;
#[cfg(feature = "screens")]
pub mod screens;
