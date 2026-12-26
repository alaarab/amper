//! Read-only data sent by a running game to the script panel.
use serde::{Deserialize, Serialize};

/// Which code produced the current World.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Version {
    /// The latest successful save.
    Live,
    /// Code compiled into the game.
    BuiltIn,
    /// A save failed and the last good code is still running.
    Previous,
}

/// A reload error. Some errors concern the whole program and have no location.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// File and one-based line. The file is relative to the rules folder, or its whole path if it
    /// is somewhere else.
    pub location: Option<(String, usize)>,
    /// Compiler or reload message.
    pub message: String,
}

/// One inspection of the running rules, independent of the compiler.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The running version, independent of the source open in the editor.
    pub version: Version,
    /// Errors from the last attempted reload.
    pub problems: Vec<Problem>,
    /// Field names and short values in declaration order.
    pub world: Vec<(String, String)>,
}

impl From<Snapshot> for serde_json::Value {
    fn from(snapshot: Snapshot) -> Self {
        serde_json::json!(snapshot)
    }
}
