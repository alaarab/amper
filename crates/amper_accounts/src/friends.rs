//! Version one of the shared social protocol.
use serde::{Deserialize, Serialize};

/// Changes refer to an existing relationship except for exact lookup.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum Change {
    /// Refresh the list and presence.
    Refresh,
    /// Exact username or #code.
    Request(
        /// Exact display name or share code.
        String,
    ),
    /// Accept an incoming request.
    Accept(
        /// Sender account ID.
        i64,
    ),
    /// Decline an incoming request.
    Decline(
        /// Sender account ID.
        i64,
    ),
    /// Cancel a still-pending request.
    Cancel(
        /// Recipient account ID.
        i64,
    ),
    /// Remove an accepted friend.
    Remove(
        /// Friend or recipient account ID.
        i64,
    ),
    /// Sever a relationship and refuse future requests.
    Block(
        /// Account to block.
        i64,
    ),
    /// Allow requests again.
    Unblock(
        /// Blocked account ID.
        i64,
    ),
}

/// The viewer's relationship with a player.
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum Status {
    /// Awaiting the viewer.
    Incoming,
    /// Awaiting the other player.
    Sent,
    /// Mutually accepted.
    Friends,
    /// Blocked by the viewer.
    Blocked,
}

/// One visible relationship.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Contact {
    /// Stable account ID.
    pub account: i64,
    /// Current display name.
    pub name: String,
    /// Relationship from the viewer's side.
    pub status: Status,
    /// Recent game for accepted friends only.
    pub game: Option<String>,
}

/// The viewer's private list.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct List {
    /// Share this code instead of a name.
    pub code: String,
    /// Friends, requests and the viewer's blocks.
    pub contacts: Vec<Contact>,
    /// Refused change, if any.
    pub error: Option<String>,
}

/// HTTPS request to /v1/friends.
#[derive(Serialize, Deserialize)]
pub struct Query {
    /// Private game credential sent only by the configured lobby over HTTPS.
    pub relay_key: String,
    /// Play ticket on first use, then the private social session.
    pub credential: String,
    /// Ticket audience.
    pub game: String,
    /// Operation to apply.
    pub change: Change,
}

/// HTTPS response. Never forward the session to players.
#[derive(Serialize, Deserialize)]
pub struct Reply {
    /// Whether the viewer is publishing this lobby's game.
    pub current_game: bool,
    /// Opaque credential scoped to this game.
    pub session: String,
    /// Player-facing result.
    pub list: List,
}
