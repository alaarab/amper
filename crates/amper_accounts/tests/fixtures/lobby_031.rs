//! Frozen wire types from v0.3.1, used by the legacy compatibility tests.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Action {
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
pub(super) struct Listing {
    pub name: String,
    pub mode: String,
    pub region: String,
    pub protocol: u32,
    pub slots: u8,
    pub filled: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Friend {
    pub account: String,
    pub name: String,
    pub online: bool,
    pub advertised_party: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Party {
    pub id: String,
    pub leader: String,
    /// Account IDs and readiness in seat order.
    pub members: Vec<(String, bool)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub friends: Vec<Friend>,
    pub requests: Vec<String>,
    pub party: Option<Party>,
    /// Sender account and single-use response token.
    pub invites: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum Update {
    Social(Snapshot),
    Listings(Vec<(String, Listing)>),
    /// Opaque credential to pass to the match server.
    Ticket(String),
    Error(String),
}
