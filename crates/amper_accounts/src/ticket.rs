//! Offline play credentials. Sign the exact ASCII prefix, including version and key id.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type Keys = BTreeMap<String, [u8; 32]>;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    pub account: i64,
    pub username: String,
    pub guest: bool,
}
#[derive(Serialize, Deserialize)]
struct Claims {
    #[serde(flatten)]
    player: Player,
    game: String,
    issued: i64,
    expires: i64,
    nonce: [u8; 16],
}
#[derive(Debug, PartialEq, Eq)]
pub enum TicketError {
    Invalid,
    UnknownKey,
    WrongGame,
    Expired,
    Future,
    Random,
}
use TicketError::*;

impl std::fmt::Display for TicketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Invalid => "Invalid play ticket or key id.",
            UnknownKey => "Unknown ticket signing key.",
            WrongGame => "Ticket issued for a different game.",
            Expired => "Play ticket expired.",
            Future => "Play ticket is not valid yet.",
            Random => "Cannot generate a ticket nonce.",
        })
    }
}
impl std::error::Error for TicketError {}

const LIFETIME: i64 = 300;
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
pub struct Signer {
    id: String,
    key: ed25519_dalek::SigningKey,
}

#[cfg(all(feature = "server", not(target_arch = "wasm32")))]
impl Signer {
    pub fn new(id: String, seed: &[u8; 32]) -> Result<Self, TicketError> {
        if !valid_id(&id) {
            return Err(Invalid);
        }
        Ok(Self {
            id,
            key: ed25519_dalek::SigningKey::from_bytes(seed),
        })
    }
    pub fn keys(&self) -> Keys {
        Keys::from([(self.id.clone(), self.key.verifying_key().to_bytes())])
    }
    pub fn sign(&self, player: Player, game: &str, now: i64) -> Result<String, TicketError> {
        use ed25519_dalek::Signer as _;
        if game.is_empty() || game.len() > 128 {
            return Err(Invalid);
        }
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| Random)?;
        let claims = Claims {
            player,
            game: game.into(),
            issued: now,
            expires: now.checked_add(LIFETIME).ok_or(Invalid)?,
            nonce,
        };
        let body = B64.encode(serde_json::to_vec(&claims).map_err(|_| Invalid)?);
        let prefix = format!("apt1.{}.{body}", self.id);
        let sig = self.key.sign(prefix.as_bytes());
        Ok(format!("{prefix}.{}", B64.encode(sig.to_bytes())))
    }
}

#[derive(Clone, Debug)]
pub struct Verifier(std::sync::Arc<Keys>);
impl Verifier {
    pub fn new(keys: Keys) -> Self {
        Self(keys.into())
    }
    /// Bind the trusted game id once at server startup.
    pub fn for_game(self, game: impl Into<String>) -> Audience {
        Audience(self, game.into())
    }
    pub fn verify(&self, ticket: &str, game: &str, now: i64) -> Result<Player, TicketError> {
        if ticket.len() > 4096 {
            return Err(Invalid);
        }
        let (prefix, sig) = ticket.rsplit_once('.').ok_or(Invalid)?;
        let (id, body) = prefix
            .strip_prefix("apt1.")
            .and_then(|s| s.split_once('.'))
            .ok_or(Invalid)?;
        if !valid_id(id) {
            return Err(Invalid);
        }
        let key =
            VerifyingKey::from_bytes(self.0.get(id).ok_or(UnknownKey)?).map_err(|_| Invalid)?;
        let signature =
            Signature::from_slice(&B64.decode(sig).map_err(|_| Invalid)?).map_err(|_| Invalid)?;
        key.verify_strict(prefix.as_bytes(), &signature)
            .map_err(|_| Invalid)?;
        let c: Claims =
            serde_json::from_slice(&B64.decode(body).map_err(|_| Invalid)?).map_err(|_| Invalid)?;
        if c.game != game || game.is_empty() {
            return Err(WrongGame);
        }
        if now < c.issued {
            return Err(Future);
        }
        if now >= c.expires || c.issued.checked_add(LIFETIME) != Some(c.expires) {
            return Err(Expired);
        }
        Ok(c.player)
    }
}
#[derive(Clone, Debug)]
pub struct Audience(Verifier, String);
impl Audience {
    pub fn verify(&self, ticket: &str, now: i64) -> Result<Player, TicketError> {
        self.0.verify(ticket, &self.1, now)
    }
}
