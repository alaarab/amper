//! Social services for one signed-in player. Account and party IDs are opaque.
use serde::{Deserialize, Serialize};

/// Queue actions and drain changes from the game loop.
pub trait LobbyService {
    fn send(&mut self, action: Action);
    fn poll(&mut self) -> Vec<Update>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Action {
    Refresh,
    Request(String),
    Accept(String),
    Remove(String),
    CreateParty,
    Advertise(bool),
    JoinFriend { account: String, party: String },
    Invite(String),
    Respond { token: String, accept: bool },
    Ready(bool),
    Transfer(String),
    Leave,
    Host(Listing),
    Close,
    Browse(u32),
    Ticket,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Listing {
    pub name: String,
    pub mode: String,
    pub region: String,
    pub protocol: u32,
    pub slots: u8,
    pub filled: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Friend {
    pub account: String,
    pub name: String,
    pub online: bool,
    pub advertised_party: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Party {
    pub id: String,
    pub leader: String,
    /// Account IDs and readiness in seat order.
    pub members: Vec<(String, bool)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub friends: Vec<Friend>,
    pub requests: Vec<String>,
    pub party: Option<Party>,
    /// Sender account and single-use response token.
    pub invites: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum Update {
    Social(Snapshot),
    Listings(Vec<(String, Listing)>),
    /// Opaque credential to pass to the match server.
    Ticket(String),
    Error(String),
}

/// Account social operations available on configured lobbies.
pub use amper_accounts::friends::{Change, Contact, List, Status};

/// Send this envelope instead of Action for the detailed account list.
#[derive(Serialize, Deserialize)]
pub enum SocialRequest {
    /// Version one.
    FriendsV1(
        /// Change to apply before reading the list.
        Change,
    ),
}

/// Detailed response to a versioned social request.
#[derive(Serialize, Deserialize)]
pub enum SocialReply {
    /// Version one. The snapshot includes local party advertisements.
    FriendsV1(
        /// Shared relationships and presence.
        List,
        /// Current lobby party and invitation state.
        Snapshot,
    ),
    /// The account service could not complete this request.
    UnavailableV1(
        /// Player-facing failure description.
        String,
    ),
}

/// Inspect a reassembled Ready reply before sending versioned requests.
/// A false result selects the original local Social screen and actions.
pub fn shared_friends(ready: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(ready)
        .ok()
        .is_some_and(|v| {
            v.as_array()
                .is_some_and(|entries| entries.iter().any(|u| u["Social"]["friends_v1"] == true))
        })
}
