//! JSON bodies shared by the HTTPS endpoints and the client.
use crate::{Password, Token, ticket::Player};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub username: String,
    pub password: Password,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub current: Password,
    pub replacement: Password,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub player: Player,
    pub token: Token,
}
#[derive(Serialize, Deserialize)]
pub struct TicketRequest {
    pub game: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Token>,
}
#[derive(Serialize, Deserialize)]
pub struct Ticket {
    pub ticket: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
}
