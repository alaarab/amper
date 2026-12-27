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
    /// The guest that a sign-in to another account replaced, for the next [`Self::guest`].
    waiting_guest: Option<Token>,
    /// Whether `token` has reached the disk.
    #[cfg(not(target_arch = "wasm32"))]
    saved: bool,
    #[cfg(not(target_arch = "wasm32"))]
    directory: PathBuf,
}

/// The name a waiting guest is remembered under, beside the origin's current session.
#[cfg(not(target_arch = "wasm32"))]
fn waiting(origin: &str) -> String {
    format!("{origin}/guest")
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
        let (http, token, waiting_guest) = {
            let mut builder = Client::builder().redirect(reqwest::redirect::Policy::none());
            if let Some(pem) = ca {
                builder = builder.tls_built_in_root_certs(false).add_root_certificate(
                    reqwest::Certificate::from_pem(pem).map_err(|_| Error::InvalidOrigin)?,
                );
            }
            let load = |name: &str| match crate::remembered::load(&directory, name) {
                Some(crate::Remembered::Session(t)) => Some(t),
                _ => None,
            };
            (
                builder.build().map_err(|_| Error::Transport)?,
                load(&origin),
                load(&waiting(&origin)),
            )
        };
        #[cfg(target_arch = "wasm32")]
        let (http, token, waiting_guest) = {
            let _ = (directory, ca);
            (Client::new(), None, None)
        };
        Ok(Self {
            http,
            origin,
            #[cfg(not(target_arch = "wasm32"))]
            saved: token.is_some(),
            token,
            player: None,
            waiting_guest,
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
    /// The session on this device's disk. Another running copy of the game may have put it there.
    fn stored(&self) -> Result<Option<Token>, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(crate::Remembered::Session(token)) =
            crate::remembered::read(&self.directory, &self.origin).map_err(|_| Error::Storage)?
        {
            return Ok(Some(token));
        }
        Ok(None)
    }
    fn save(&mut self, session: Option<Session>) -> Result<(), Error> {
        let (player, token) = match session {
            Some(s) => (Some(s.player), Some(s.token)),
            None => (None, None),
        };
        self.player = player;
        let previous = std::mem::replace(&mut self.token, token);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(token) = &self.token {
            // A resume keeps its token, so it needs no working disk.
            if self.saved && previous == self.token {
                return Ok(());
            }
            self.saved = false;
            self.write(&self.origin, Some(token))?;
            self.saved = true;
        } else if previous.is_some() && self.stored()? == previous {
            // Another copy's newer session stays.
            self.write(&self.origin, None)?;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = previous;
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn write(&self, name: &str, token: Option<&Token>) -> Result<(), Error> {
        crate::remembered::save(
            &self.directory,
            name,
            token.cloned().map(crate::Remembered::Session).as_ref(),
        )
        .map_err(|_| Error::Storage)
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        token: Option<&Token>,
        data: impl Serialize,
    ) -> Result<reqwest::Response, Error> {
        let mut req = self
            .http
            .request(method, format!("{}/v1/{path}", self.origin))
            .timeout(std::time::Duration::from_secs(25))
            .json(&data);
        if let Some(token) = token {
            req = req.bearer_auth(B64.encode(token.as_bytes()));
        }
        let res = req.send().await.map_err(|_| Error::Transport)?;
        if res.status().is_success() {
            return Ok(res);
        }
        Err(Error::Refused(
            res.json::<Failure>().await.map_err(|_| Error::Transport)?,
        ))
    }
    async fn send(
        &mut self,
        method: Method,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<reqwest::Response, Error> {
        let token = if auth {
            Some(self.token.clone().ok_or(Error::NoSession)?)
        } else {
            None
        };
        let result = self.request(method, path, token.as_ref(), data).await;
        if auth && matches!(&result, Err(Error::Refused(f)) if f.code == "SessionExpired") {
            self.save(None)?
        }
        result
    }
    async fn session(
        &mut self,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<Session, Error> {
        self.send(Method::POST, path, auth, data)
            .await?
            .json()
            .await
            .map_err(|_| Error::Transport)
    }
    /// The first of these sessions that is a guest's. Only the service's word that a session has
    /// ended rules one out: a guest has no password, so its token must not be dropped on a guess.
    async fn guest_among(
        &self,
        tokens: impl IntoIterator<Item = Option<Token>>,
    ) -> Result<Option<Session>, Error> {
        for token in tokens.into_iter().flatten() {
            let session = match &self.player {
                Some(player) if self.token.as_ref() == Some(&token) => Session {
                    player: player.clone(),
                    token,
                },
                _ => {
                    let resumed = self
                        .request(Method::POST, "sessions/resume", Some(&token), ())
                        .await;
                    match resumed {
                        Ok(res) => res.json().await.map_err(|_| Error::Transport)?,
                        Err(Error::Refused(f)) if f.code == "SessionExpired" => continue,
                        Err(error) => return Err(error),
                    }
                }
            };
            if session.player.guest {
                return Ok(Some(session));
            }
        }
        Ok(None)
    }
    /// Sign in and replace the session on this device. A guest it belonged to waits for the next
    /// [`Self::guest`].
    async fn login(
        &mut self,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<Player, Error> {
        let replaced = self
            .guest_among([self.stored()?, self.token.clone()])
            .await?;
        let session = self.session(path, auth, data).await?;
        let player = session.player.clone();
        if let Some(guest) = replaced.filter(|guest| guest.player.account != player.account) {
            #[cfg(not(target_arch = "wasm32"))]
            self.write(&waiting(&self.origin), Some(&guest.token))?;
            self.waiting_guest = Some(guest.token);
        }
        self.save(Some(session))?;
        Ok(player)
    }
    /// Play as this device's guest. A new one is made only if the service has none for the
    /// sessions kept here; while it cannot be asked, this fails and keeps them.
    pub async fn guest(&mut self) -> Result<Player, Error> {
        let stored = self.stored()?;
        let kept = [
            self.token.clone(),
            stored.clone(),
            self.waiting_guest.clone(),
        ];
        let session = match self.guest_among(kept).await? {
            Some(session) => session,
            None => {
                let new = self.session("guests", false, ()).await?;
                // Another copy may have made this device's guest in the meantime.
                let now = self.stored()?;
                if now == stored {
                    new
                } else {
                    self.guest_among([now]).await?.unwrap_or(new)
                }
            }
        };
        let player = session.player.clone();
        self.save(Some(session))?;
        Ok(player)
    }
    /// Sign in to the guest kept here, if any, after a resume that failed.
    #[cfg(feature = "screens")]
    pub(crate) async fn restore_guest(&mut self) -> Result<bool, Error> {
        let kept = [self.token.clone(), self.stored()?];
        let Some(session) = self.guest_among(kept).await? else {
            return Ok(false);
        };
        self.save(Some(session))?;
        Ok(true)
    }
    pub async fn resume(&mut self) -> Result<Player, Error> {
        let session = self.session("sessions/resume", true, ()).await?;
        let player = session.player.clone();
        self.save(Some(session))?;
        Ok(player)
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
