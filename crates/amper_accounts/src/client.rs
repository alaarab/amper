//! Async HTTPS client. Keep one instance per service in the browser.
use crate::{Password, Token, api::*, ticket::Player};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reqwest::{Client, Method, Url};
use serde::Serialize;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Error {
    InvalidOrigin,
    Transport,
    Refused(Failure),
    NoSession,
    Storage,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidOrigin => {
                "Supply an HTTPS account service origin and a valid certificate."
            }
            Self::Transport => "Could not reach the account service.",
            Self::Refused(failure) => &failure.message,
            Self::NoSession => "Sign in first.",
            Self::Storage => "Could not save the session on this device.",
        })
    }
}
impl std::error::Error for Error {}

pub struct AccountService {
    http: Client,
    origin: String,
    token: Option<Token>,
    player: Option<Player>,
    #[cfg(not(target_arch = "wasm32"))]
    directory: PathBuf,
}
impl AccountService {
    /// Supply a bare HTTPS origin and the game's private config directory (ignored on web).
    pub fn new(origin: &str, directory: PathBuf) -> Result<Self, Error> {
        Self::build(origin, directory, None)
    }
    /// Trust only the supplied private CA for this service. Hostname checks still apply.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pinned(origin: &str, directory: PathBuf, ca_pem: &[u8]) -> Result<Self, Error> {
        Self::build(origin, directory, Some(ca_pem))
    }
    fn build(origin: &str, directory: PathBuf, ca: Option<&[u8]>) -> Result<Self, Error> {
        let url = Url::parse(origin).map_err(|_| Error::InvalidOrigin)?;
        if url.scheme() != "https"
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(Error::InvalidOrigin);
        }
        // A game run by `amper agent` never reaches a live account service.
        if !amper_debug::agent::may_connect(url.authority()) {
            return Err(Error::Transport);
        }
        let origin = url.origin().ascii_serialization();
        #[cfg(not(target_arch = "wasm32"))]
        let (http, token) = {
            let mut builder = Client::builder().redirect(reqwest::redirect::Policy::none());
            if let Some(pem) = ca {
                builder = builder.tls_built_in_root_certs(false).add_root_certificate(
                    reqwest::Certificate::from_pem(pem).map_err(|_| Error::InvalidOrigin)?,
                );
            }
            let token = match crate::remembered::load(&directory, &origin) {
                Some(crate::Remembered::Session(t)) => Some(t),
                _ => None,
            };
            (builder.build().map_err(|_| Error::Transport)?, token)
        };
        #[cfg(target_arch = "wasm32")]
        let (http, token) = {
            let _ = (directory, ca);
            (Client::new(), None)
        };
        Ok(Self {
            http,
            origin,
            token,
            player: None,
            #[cfg(not(target_arch = "wasm32"))]
            directory,
        })
    }
    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }
    pub fn remembered(&self) -> bool {
        self.token.is_some()
    }
    fn save(&mut self, session: Option<Session>) -> Result<(), Error> {
        (self.player, self.token) = match session {
            Some(s) => (Some(s.player), Some(s.token)),
            None => (None, None),
        };
        #[cfg(not(target_arch = "wasm32"))]
        crate::remembered::save(
            &self.directory,
            &self.origin,
            self.token.clone().map(crate::Remembered::Session).as_ref(),
        )
        .map_err(|_| Error::Storage)?;
        Ok(())
    }
    async fn send(
        &mut self,
        method: Method,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<reqwest::Response, Error> {
        let mut req = self
            .http
            .request(method, format!("{}/v1/{path}", self.origin))
            .timeout(std::time::Duration::from_secs(25))
            .json(&data);
        if auth {
            req = req
                .bearer_auth(B64.encode(self.token.as_ref().ok_or(Error::NoSession)?.as_bytes()));
        }
        let res = req.send().await.map_err(|_| Error::Transport)?;
        if res.status().is_success() {
            return Ok(res);
        }
        let failure = res.json::<Failure>().await.map_err(|_| Error::Transport)?;
        if auth && failure.code == "SessionExpired" {
            self.save(None)?
        }
        Err(Error::Refused(failure))
    }
    async fn login(
        &mut self,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<Player, Error> {
        let session: Session = self
            .send(Method::POST, path, auth, data)
            .await?
            .json()
            .await
            .map_err(|_| Error::Transport)?;
        let player = session.player.clone();
        self.save(Some(session))?;
        Ok(player)
    }
    pub async fn guest(&mut self) -> Result<Player, Error> {
        self.login("guests", false, ()).await
    }
    pub async fn resume(&mut self) -> Result<Player, Error> {
        self.login("sessions/resume", true, ()).await
    }
    pub async fn sign_in(&mut self, username: String, password: Password) -> Result<Player, Error> {
        self.login("sessions", false, Credentials { username, password })
            .await
    }
    pub async fn create(&mut self, username: String, password: Password) -> Result<Player, Error> {
        self.login("accounts", false, Credentials { username, password })
            .await
    }
    pub async fn claim(&mut self, username: String, password: Password) -> Result<Player, Error> {
        self.login("accounts", true, Credentials { username, password })
            .await
    }
    pub async fn change_password(
        &mut self,
        current: Password,
        replacement: Password,
    ) -> Result<Player, Error> {
        self.login(
            "password",
            true,
            Change {
                current,
                replacement,
            },
        )
        .await
    }
    pub async fn sign_out(&mut self) -> Result<(), Error> {
        self.send(Method::DELETE, "sessions", true, ()).await?;
        self.save(None)
    }
    pub async fn ticket(&mut self, game: &str) -> Result<String, Error> {
        Ok(self
            .send(
                Method::POST,
                "tickets",
                true,
                TicketRequest {
                    game: game.into(),
                    session: None,
                },
            )
            .await?
            .json::<Ticket>()
            .await
            .map_err(|_| Error::Transport)?
            .ticket)
    }
}
