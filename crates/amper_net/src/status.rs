//! Protocol-independent server status and opt-in join compatibility.
//!
//! Register status and join compatibility together on the server:
//!
//! ```ignore
//! use amper_net::status::{Compat, ServerStatus};
//! use amper_net::transport::{ControlPolicy, ServerConfig};
//!
//! let compat = Compat {
//!     protocol: 3,
//!     fingerprint: Compat::fingerprint_of(&[rules_bytes, data_bytes]),
//! };
//! let control = ControlPolicy::without_chat(join_kind).with_compat(compat);
//! let config = ServerConfig::new(bind, certificates, control)
//!     .with_status(move || ServerStatus::new(build_id, compat));
//! ```
//!
//! A native client can read status before dialing a match:
//!
//! ```ignore
//! use amper_net::{client::Join, status::Compatibility, transport::fetch_status};
//!
//! let status = fetch_status(&dial.authority, pin)?;
//! match compat.verdict(&status) {
//!     Compatibility::Compatible => {
//!         let join = Join::connect(&dial, join_protocol).with_compat(compat);
//!     }
//!     Compatibility::UpdateAvailable => println!("update available"),
//!     Compatibility::Incompatible => println!("incompatible server"),
//! }
//! ```
//!
//! A client that opts in sends a 44-byte first control frame: the eight ASCII bytes
//! `AMPERC01`, a big-endian `u32` compatibility protocol, and the 32 raw fingerprint bytes.
//! A configured server consumes this preface before admitting the next control frame under
//! the game's usual first-kind policy. The game's join frame keeps its original layout.
//! A missing or different preface closes with code 8. Enable the preface on both peers.
//!
//! Browser clients with the `client-web` feature call `fetch_status(&dial).await`.
//! Browser HTTPS fallback uses CA trust and follows browser origin rules.

use crate::transport::parse_cert_hash;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The current status JSON schema.
pub const STATUS_SCHEMA: u32 = 1;

#[cfg(any(
    all(
        not(target_arch = "wasm32"),
        any(feature = "server", feature = "client-native")
    ),
    all(target_arch = "wasm32", feature = "client-web")
))]
pub(crate) const STATUS_PATH: &str = "/status";
/// Maximum status JSON size served and fetched.
#[cfg(any(
    all(
        not(target_arch = "wasm32"),
        any(feature = "server", feature = "client-native")
    ),
    all(target_arch = "wasm32", feature = "client-web")
))]
pub(crate) const STATUS_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ServerStatus {
    pub schema: u32,
    pub build: String,
    pub protocol: u32,
    /// The SHA-256 fingerprint as 64 hexadecimal digits.
    pub fingerprint: String,
    #[serde(default)]
    pub update: bool,
    #[serde(default)]
    pub game: serde_json::Value,
}

impl ServerStatus {
    /// Builds status with no update route and a null game payload.
    pub fn new(build: impl Into<String>, compat: Compat) -> Self {
        use std::fmt::Write as _;
        let mut fingerprint = String::with_capacity(64);
        for byte in compat.fingerprint {
            write!(fingerprint, "{byte:02x}").expect("writing into a String");
        }
        Self {
            schema: STATUS_SCHEMA,
            build: build.into(),
            protocol: compat.protocol,
            fingerprint,
            update: false,
            game: serde_json::Value::Null,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Compat {
    pub protocol: u32,
    pub fingerprint: [u8; 32],
}

impl Compat {
    /// Hashes each part in order, preceded by its length as a big-endian `u64`.
    pub fn fingerprint_of(parts: &[&[u8]]) -> [u8; 32] {
        let mut hash = Sha256::new();
        for part in parts {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        hash.finalize().into()
    }

    pub fn verdict(&self, status: &ServerStatus) -> Compatibility {
        if self.protocol == status.protocol
            && parse_cert_hash(&status.fingerprint) == Some(self.fingerprint)
        {
            Compatibility::Compatible
        } else if status.update {
            Compatibility::UpdateAvailable
        } else {
            Compatibility::Incompatible
        }
    }

    /// The 44-byte first control frame a client sends before its join when the server's
    /// [`ControlPolicy`](crate::transport::ControlPolicy) requires compatibility. `Join::with_compat`
    /// sends it for you; a game with its own handshake sends this frame first.
    pub fn join_preface(self) -> [u8; 44] {
        let mut preface = [0; 44];
        preface[..8].copy_from_slice(b"AMPERC01");
        preface[8..12].copy_from_slice(&self.protocol.to_be_bytes());
        preface[12..].copy_from_slice(&self.fingerprint);
        preface
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Compatibility {
    Compatible,
    UpdateAvailable,
    Incompatible,
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMPAT: Compat = Compat {
        protocol: 17,
        fingerprint: [0xab; 32],
    };

    #[test]
    fn status_json_tolerates_new_and_missing_fields() {
        let mut status = ServerStatus::new("build-42", COMPAT);
        status.update = true;
        status.game = serde_json::json!({"lobbies": ["public"]});
        let mut json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["fingerprint"], "ab".repeat(32));
        assert_eq!(
            serde_json::from_value::<ServerStatus>(json.clone()).unwrap(),
            status
        );

        json["schema"] = serde_json::json!(STATUS_SCHEMA + 1);
        json["futureField"] = serde_json::json!([1, 2]);
        json.as_object_mut().unwrap().remove("game");
        json.as_object_mut().unwrap().remove("update");
        status.schema += 1;
        status.game = serde_json::Value::Null;
        status.update = false;
        assert_eq!(
            serde_json::from_value::<ServerStatus>(json).unwrap(),
            status
        );
    }

    #[test]
    fn fingerprint_covers_bytes_and_part_boundaries() {
        let digest = Compat::fingerprint_of(&[b"ab", b"c"]);
        for parts in [
            [b"ac".as_slice(), b"c".as_slice()],
            [b"ab", b"d"],
            [b"a", b"bc"],
        ] {
            assert_ne!(digest, Compat::fingerprint_of(&parts));
        }
    }

    #[test]
    fn verdict_depends_on_compat_and_update() {
        for (protocol, fingerprint, matches) in [
            (17, "AB".repeat(32), true),
            (18, "ab".repeat(32), false),
            (17, "ac".repeat(32), false),
            (17, "malformed".into(), false),
        ] {
            for update in [false, true] {
                let mut status = ServerStatus::new("build-42", COMPAT);
                status.protocol = protocol;
                status.fingerprint = fingerprint.clone();
                status.update = update;
                let expected = match (matches, update) {
                    (true, _) => Compatibility::Compatible,
                    (false, true) => Compatibility::UpdateAvailable,
                    (false, false) => Compatibility::Incompatible,
                };
                assert_eq!(COMPAT.verdict(&status), expected);
            }
        }
    }
}
