//! Async HTTPS client. Keep one instance per service in the browser.
use crate::{
    Password, Token,
    api::*,
    device::{Device, Replaced},
    ticket::Player,
};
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
    /// Whether `token` is the current session on the device.
    saved: bool,
    device: Device,
    /// Sessions that could not be stored when another one replaced them.
    unstored: Vec<Token>,
    /// A new guest that could not be stored. Nobody has played it, and it isn't signed in until it
    /// is stored.
    new_guest: Option<Session>,
}

/// How often [`AccountService::guest`] starts over because other copies store sessions meanwhile.
const GUEST_TRIES: usize = 4;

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
            let _ = ca;
            (Client::new(), None)
        };
        Ok(Self {
            http,
            device: Device::new(directory, origin.clone()),
            origin,
            saved: token.is_some(),
            token,
            player: None,
            unstored: Vec::new(),
            new_guest: None,
        })
    }
    pub fn player(&self) -> Option<&Player> {
        self.player.as_ref()
    }
    pub fn remembered(&self) -> bool {
        self.token.is_some()
    }
    /// The sessions that need no waiting place, because they are not a guest's or have ended. One
    /// call collects them, so that it asks the service once about each. A registered account's is
    /// known without asking.
    fn spent(&self) -> Vec<Token> {
        let account = self.player.as_ref().is_some_and(|player| !player.guest);
        self.token.iter().filter(|_| account).cloned().collect()
    }
    /// Sign in to this session and store it. A session it replaces waits on the device unless it is
    /// spent. If it cannot be stored, it is in use all the same, unless it `must_store`.
    fn install(
        &mut self,
        session: Session,
        spent: &[Token],
        known: Option<&[Token]>,
        must_store: bool,
    ) -> Result<Replaced, Error> {
        let new = session.token;
        // A resume keeps its token, so it needs no working disk.
        if self.saved && self.token.as_ref() == Some(&new) {
            self.player = Some(session.player);
            return Ok(Replaced::Yes);
        }
        let mut own = self.unstored.clone();
        own.extend(self.token.clone());
        own.retain(|token| *token != new && !spent.contains(token));
        let stored = self.device.replace(&new, &own, spent, known);
        if matches!(stored, Ok(Replaced::Changed)) {
            return Ok(Replaced::Changed);
        }
        if must_store && stored.is_err() {
            return Err(Error::Storage);
        }
        self.saved = stored.is_ok();
        self.unstored = if self.saved { Vec::new() } else { own };
        self.token = Some(new);
        self.player = Some(session.player);
        stored.map_err(|_| Error::Storage)
    }
    /// The service said that this session has ended. Another copy's newer one stays.
    fn forget(&mut self, token: &Token) {
        if self.token.as_ref() == Some(token) {
            self.token = None;
            self.player = None;
            self.saved = false;
        }
        self.unstored.retain(|held| held != token);
        // One that stays on the device is asked about again.
        let _ = self.device.forget(token);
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
        if let Some(token) = token
            && matches!(&result, Err(Error::Refused(f)) if f.code == "SessionExpired")
        {
            self.forget(&token);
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
    /// This session if it is a guest's. Only the service's word rules a guest out: a guest has no password,
    /// so its token must not be dropped on a guess. One that has ended is forgotten here.
    async fn ask(
        &mut self,
        token: &Token,
        spent: &mut Vec<Token>,
    ) -> Result<Option<Session>, Error> {
        match self
            .request(Method::POST, "sessions/resume", Some(token), ())
            .await
        {
            Ok(res) => {
                let session: Session = res.json().await.map_err(|_| Error::Transport)?;
                if session.player.guest {
                    return Ok(Some(session));
                }
                let _ = self.device.release(token);
                self.unstored.retain(|held| held != token);
            }
            Err(Error::Refused(f)) if f.code == "SessionExpired" => {
                self.forget(token);
            }
            Err(error) => return Err(error),
        }
        spent.push(token.clone());
        Ok(None)
    }
    /// The first guest among these sessions.
    async fn guest_among(
        &mut self,
        tokens: Vec<Token>,
        spent: &mut Vec<Token>,
    ) -> Result<Option<Session>, Error> {
        for token in tokens {
            if !spent.contains(&token)
                && let Some(session) = self.ask(&token, spent).await?
            {
                return Ok(Some(session));
            }
        }
        Ok(None)
    }
    /// Sign in with a password. This works whatever the disk says. A session it replaces waits
    /// unasked until [`Self::guest`] looks for a guest: the service counts each ended one as a failed
    /// attempt, and enough of them lock this player out.
    async fn login(
        &mut self,
        path: &str,
        auth: bool,
        data: impl Serialize,
    ) -> Result<Player, Error> {
        let session = self.session(path, auth, data).await?;
        let player = session.player.clone();
        let mut spent = self.spent();
        if auth {
            // The service has replaced this one itself.
            spent.extend(self.token.clone());
        }
        if self.install(session.clone(), &spent, None, false).is_err() && self.device.full() {
            // Only now is one asked about: the first that is no guest's makes room.
            for token in self.device.held().tokens {
                if !spent.contains(&token)
                    && !matches!(self.ask(&token, &mut spent).await, Ok(Some(_)))
                {
                    break;
                }
            }
            let _ = self.install(session, &spent, None, false);
        }
        Ok(player)
    }
    /// Play as this device's guest. A new one is made only if the service has none for the
    /// sessions kept here; while it cannot be asked, this fails and keeps them. Returns
    /// [`Error::Storage`] if the guest is not stored on the device, or if other copies of the game
    /// keep storing sessions. A new guest is then not signed in, and the next call tries to store
    /// the same one.
    pub async fn guest(&mut self) -> Result<Player, Error> {
        let mut spent = self.spent();
        // Whether this call has made `new_guest` or asked about it.
        let mut made_now = false;
        for _ in 0..GUEST_TRIES {
            let held = self.device.held();
            let mut tokens: Vec<_> = self.token.iter().cloned().collect();
            tokens.extend(held.tokens.iter().chain(&self.unstored).cloned());
            if let Some(kept) = self.guest_among(tokens, &mut spent).await? {
                let player = kept.player.clone();
                // Looked at again, because the service can take a while to answer.
                let on_device = self.device.held().tokens.contains(&kept.token);
                if self.token.as_ref() == Some(&kept.token) {
                    self.saved &= on_device;
                }
                let stored = self.install(kept, &spent, None, !on_device);
                return if on_device {
                    Ok(player)
                } else {
                    stored.map(|_| player)
                };
            }
            if held.unreadable {
                return Err(Error::Storage);
            }
            // One left by an earlier call may have ended since.
            let new = match self.new_guest.take() {
                Some(kept) if !made_now => {
                    self.new_guest = Some(kept.clone());
                    let current = self.ask(&kept.token, &mut spent).await?;
                    self.new_guest = None;
                    current
                }
                kept => kept,
            };
            made_now = true;
            let session = match new {
                Some(session) => session,
                None => self.session("guests", false, ()).await?,
            };
            self.new_guest = Some(session.clone());
            let player = session.player.clone();
            // Another copy may have made this device's guest in the meantime.
            if let Replaced::Yes = self.install(session, &spent, Some(&spent), true)? {
                self.new_guest = None;
                return Ok(player);
            }
        }
        Err(Error::Storage)
    }
    /// Sign in to the guest whose session is the current one here, if it is a guest's, after a
    /// resume that failed.
    #[cfg(feature = "screens")]
    pub(crate) async fn restore_guest(&mut self) -> Result<bool, Error> {
        if let Some(player) = &self.player {
            return Ok(player.guest);
        }
        let mut spent = self.spent();
        let own = self.token.iter().cloned().collect();
        let Some(session) = self.guest_among(own, &mut spent).await? else {
            return Ok(false);
        };
        let _ = self.install(session, &spent, None, false);
        Ok(true)
    }
    pub async fn resume(&mut self) -> Result<Player, Error> {
        let session = self.session("sessions/resume", true, ()).await?;
        let player = session.player.clone();
        let spent = self.spent();
        let _ = self.install(session, &spent, None, false);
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
        let token = self.token.clone().ok_or(Error::NoSession)?;
        self.send(Method::DELETE, "sessions", true, ()).await?;
        self.forget(&token);
        Ok(())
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
