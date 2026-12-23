//! Password accounts supplement a game's existing account table and keep its account IDs.

use crate::{MAX_PASSWORD_BYTES, MIN_PASSWORD_CHARS, Password, Request, Token, names};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fmt,
    net::IpAddr,
};

const SESSION_SECONDS: i64 = 90 * 24 * 60 * 60;

#[derive(Debug)]
pub enum Error {
    Name(&'static str),
    WeakPassword,
    NameTaken,
    AlreadyClaimed,
    InvalidCredentials,
    SessionExpired,
    RateLimited,
    Unavailable,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Name(message) => message,
            Self::WeakPassword => {
                "Use at least 12 characters and at most 128 bytes, without control characters."
            }
            Self::NameTaken => "That username is already taken.",
            Self::AlreadyClaimed => "This guest account has a username. Sign in with its password.",
            Self::InvalidCredentials => "The username or password is incorrect.",
            Self::SessionExpired => "Your session has ended. Sign in again.",
            Self::RateLimited => "Too many attempts. Wait a moment and try again.",
            Self::Unavailable => "Account sign-in is unavailable.",
        })
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        // Keep SQL diagnostics, including bound values, out of authentication errors.
        Self::Unavailable
    }
}

#[derive(Debug)]
pub struct SignedIn {
    pub account: i64,
    pub username: String,
    /// A new token on create, sign in or password change. Resume keeps its original token.
    pub token: Option<Token>,
}

#[derive(Debug)]
pub enum Outcome {
    SignedIn(SignedIn),
    SignedOut,
}

pub fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("PRAGMA foreign_keys=ON;")?;
    db.execute_batch(include_str!("schema.sql"))
}

pub fn username(db: &Connection, account: i64) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT username FROM password_accounts WHERE account=?",
        [account],
        |row| row.get(0),
    )
    .optional()
}

/// Keep one per server. The caller provides epoch seconds and the transport's source address.
pub struct Accounts {
    dummy_hash: String,
    work_epoch: i64,
    work_used: u8,
    sources: Gate<IpAddr>,
    usernames: Gate<String>,
}

impl Accounts {
    pub fn new() -> Result<Self, Error> {
        Ok(Self {
            dummy_hash: hash(&Password::new("unused login password".into()))?,
            work_epoch: 0,
            work_used: 0,
            sources: Gate::new(12, 4096),
            usernames: Gate::new(5, 8192),
        })
    }

    #[cfg(feature = "service")]
    pub fn guest(
        &mut self,
        db: &mut Connection,
        source: IpAddr,
        now: i64,
    ) -> Result<SignedIn, Error> {
        self.sources.take(network(source), now)?;
        let mut token = Token([0; 32]);
        getrandom::fill(&mut token.0).map_err(|_| Error::Unavailable)?;
        let tx = db.transaction()?;
        tx.execute("DELETE FROM guest_sessions WHERE expires<=?", [now])?;
        let account = tx.query_row(
            "INSERT INTO accounts(created) VALUES(datetime(?, 'unixepoch')) RETURNING id",
            [now],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO guest_sessions(digest,account,expires) VALUES(?,?,?)",
            params![digest(&token), account, now + SESSION_SECONDS],
        )?;
        tx.commit()?;
        Ok(SignedIn {
            account,
            username: format!("Guest {account}"),
            token: Some(token),
        })
    }

    /// `guest` is an account ID whose device credential this connection has already proven.
    /// Games with guest progress retain that row and all its foreign-key relationships.
    pub fn handle(
        &mut self,
        db: &mut Connection,
        source: IpAddr,
        now: i64,
        request: Request,
        guest: Option<i64>,
    ) -> Result<Outcome, Error> {
        if let Request::SignOut { token } = request {
            db.execute(
                "DELETE FROM password_sessions WHERE digest=?",
                [digest(&token)],
            )?;
            db.execute(
                "DELETE FROM guest_sessions WHERE digest=?",
                [digest(&token)],
            )?;
            return Ok(Outcome::SignedOut);
        }

        let source = network(source);
        self.sources.take(source, now)?;
        let result = match request {
            Request::Create { username, password } => {
                let name = names::username(&username).map_err(Error::Name)?;
                self.create(db, now, name, &password, guest)
            }
            Request::SignIn { username, password } => {
                let name = names::username(&username).map_err(|_| Error::InvalidCredentials)?;
                self.sign_in(db, now, &name, &password)
            }
            Request::Resume { token } => session(db, now, &token),
            Request::ChangePassword {
                token,
                current,
                replacement,
            } => self.change_password(db, now, &token, &current, &replacement),
            Request::SignOut { .. } => unreachable!(),
        };
        if matches!(
            result,
            Err(Error::InvalidCredentials | Error::SessionExpired)
        ) {
            self.sources.failed(&source, now);
        }
        result.map(Outcome::SignedIn)
    }

    // Bound expensive work even when attempts come from many different sources.
    fn take_hash_budget(&mut self, now: i64) -> Result<(), Error> {
        if self.work_epoch != now {
            self.work_epoch = now;
            self.work_used = 0;
        }
        if self.work_used >= 8 {
            return Err(Error::RateLimited);
        }
        self.work_used += 1;
        Ok(())
    }

    fn create(
        &mut self,
        db: &mut Connection,
        now: i64,
        username: String,
        password: &Password,
        guest: Option<i64>,
    ) -> Result<SignedIn, Error> {
        validate_password(password)?;
        if guest
            .map(|id| self::username(db, id))
            .transpose()?
            .flatten()
            .is_some()
        {
            return Err(Error::AlreadyClaimed);
        }
        self.take_hash_budget(now)?;
        let encoded = hash(password)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let account = match guest {
            Some(id) => {
                if self::username(&tx, id)?.is_some() {
                    return Err(Error::AlreadyClaimed);
                }
                id
            }
            None => tx.query_row(
                "INSERT INTO accounts(created)
                 VALUES(strftime('%Y-%m-%dT%H:%M:%SZ', ?, 'unixepoch')) RETURNING id",
                [now],
                |row| row.get(0),
            )?,
        };
        if tx.execute(
            "INSERT INTO password_accounts(account,username,password_hash) VALUES(?,?,?)
             ON CONFLICT(username) DO NOTHING",
            params![account, username, encoded],
        )? == 0
        {
            return Err(Error::NameTaken);
        }
        tx.execute("DELETE FROM guest_sessions WHERE account=?", [account])?;
        let token = issue(&tx, now, account)?;
        tx.commit()?;
        Ok(SignedIn {
            account,
            username,
            token: Some(token),
        })
    }

    fn sign_in(
        &mut self,
        db: &mut Connection,
        now: i64,
        name: &str,
        password: &Password,
    ) -> Result<SignedIn, Error> {
        let key = name.to_ascii_lowercase();
        self.usernames.take(key.clone(), now)?;
        let record: Option<(i64, String, String)> = db
            .query_row(
                "SELECT account, username, password_hash FROM password_accounts WHERE username=?",
                [name],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        self.take_hash_budget(now)?;
        let encoded = record
            .as_ref()
            .map_or(self.dummy_hash.as_str(), |entry| &entry.2);
        let valid = verify(password, encoded);
        let Some((account, username, encoded)) = record.filter(|_| valid) else {
            self.usernames.failed(&key, now);
            return Err(Error::InvalidCredentials);
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // A simultaneous password change can finish during verification on a second server.
        let unchanged: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM password_accounts WHERE account=? AND password_hash=?)",
            params![account, encoded],
            |row| row.get(0),
        )?;
        if !unchanged {
            return Err(Error::InvalidCredentials);
        }
        let token = issue(&tx, now, account)?;
        tx.commit()?;
        self.usernames.clear(&key);
        Ok(SignedIn {
            account,
            username,
            token: Some(token),
        })
    }

    fn change_password(
        &mut self,
        db: &mut Connection,
        now: i64,
        token: &Token,
        current: &Password,
        replacement: &Password,
    ) -> Result<SignedIn, Error> {
        validate_password(replacement)?;
        let mut identity = session(db, now, token)?;
        let key = identity.username.to_ascii_lowercase();
        self.usernames.take(key.clone(), now)?;
        let previous: String = db.query_row(
            "SELECT password_hash FROM password_accounts WHERE account=?",
            [identity.account],
            |row| row.get(0),
        )?;
        self.take_hash_budget(now)?;
        if !verify(current, &previous) {
            self.usernames.failed(&key, now);
            return Err(Error::InvalidCredentials);
        }
        self.take_hash_budget(now)?;
        let encoded = hash(replacement)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        session(&tx, now, token)?;
        if tx.execute(
            "UPDATE password_accounts SET password_hash=? WHERE account=? AND password_hash=?",
            params![encoded, identity.account, previous],
        )? != 1
        {
            return Err(Error::SessionExpired);
        }
        tx.execute(
            "DELETE FROM password_sessions WHERE account=?",
            [identity.account],
        )?;
        identity.token = Some(issue(&tx, now, identity.account)?);
        tx.commit()?;
        self.usernames.clear(&key);
        Ok(identity)
    }
}

fn validate_password(password: &Password) -> Result<(), Error> {
    if password.0.len() > MAX_PASSWORD_BYTES
        || password.0.chars().count() < MIN_PASSWORD_CHARS
        || password.0.chars().any(char::is_control)
    {
        return Err(Error::WeakPassword);
    }
    Ok(())
}

fn hash(password: &Password) -> Result<String, Error> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Unavailable)?;
    let salt = SaltString::encode_b64(&random).map_err(|_| Error::Unavailable)?;
    // RustCrypto defaults to Argon2id v19, m=19456 KiB, t=2, p=1.
    Argon2::default()
        .hash_password(password.0.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| Error::Unavailable)
}

fn verify(password: &Password, encoded: &str) -> bool {
    password.0.len() <= MAX_PASSWORD_BYTES
        && PasswordHash::new(encoded).is_ok_and(|hash| {
            // PasswordVerifier compares the derived and stored outputs in constant time.
            Argon2::default()
                .verify_password(password.0.as_bytes(), &hash)
                .is_ok()
        })
}

fn digest(token: &Token) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn issue(db: &Connection, now: i64, account: i64) -> Result<Token, Error> {
    let mut token = Token([0; 32]);
    getrandom::fill(&mut token.0).map_err(|_| Error::Unavailable)?;
    db.execute("DELETE FROM password_sessions WHERE expires<=?", [now])?;
    db.execute(
        "INSERT INTO password_sessions(digest,account,expires) VALUES(?,?,?)",
        params![digest(&token), account, now + SESSION_SECONDS],
    )?;
    Ok(token)
}

fn session(db: &Connection, now: i64, token: &Token) -> Result<SignedIn, Error> {
    db.query_row(
        "SELECT p.account,p.username FROM password_sessions s
         JOIN password_accounts p ON p.account=s.account WHERE s.digest=?1 AND s.expires>?2
         UNION ALL SELECT account,'Guest ' || account FROM guest_sessions WHERE digest=?1 AND expires>?2",
        params![digest(token), now],
        |row| {
            Ok(SignedIn {
                account: row.get(0)?,
                username: row.get(1)?,
                token: None,
            })
        },
    )
    .optional()?
    .ok_or(Error::SessionExpired)
}

/// The address an attempt counts against: an IPv6 /64, the smallest block a provider hands to one
/// subscriber, or an IPv4 address.
fn network(source: IpAddr) -> IpAddr {
    match source.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) & !u128::from(u64::MAX)).into()),
        ip => ip,
    }
}

struct Gate<K> {
    buckets: BTreeMap<K, Bucket>,
    attempts: u8,
    capacity: usize,
}

#[derive(Default)]
struct Bucket {
    window: i64,
    blocked_until: i64,
    used: u8,
    failures: u8,
    seen: i64,
}

impl<K: Ord + Clone> Gate<K> {
    fn new(attempts: u8, capacity: usize) -> Self {
        Self {
            buckets: BTreeMap::new(),
            attempts,
            capacity,
        }
    }

    fn take(&mut self, key: K, now: i64) -> Result<(), Error> {
        if self.buckets.len() >= self.capacity && !self.buckets.contains_key(&key) {
            self.buckets.retain(|_, bucket| bucket.seen + 900 > now);
            // Still full: a newcomer takes the place of whoever tried longest ago, never of one
            // that is locked out.
            if self.buckets.len() >= self.capacity
                && let Some(oldest) = self
                    .buckets
                    .iter()
                    .filter(|(_, bucket)| bucket.blocked_until <= now)
                    .min_by_key(|(_, bucket)| bucket.seen)
                    .map(|(key, _)| key.clone())
            {
                self.buckets.remove(&oldest);
            }
        }
        let full = self.buckets.len() >= self.capacity;
        let bucket = match self.buckets.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) if !full => entry.insert(Bucket::default()),
            Entry::Vacant(_) => return Err(Error::RateLimited),
        };
        if bucket.blocked_until > now {
            return Err(Error::RateLimited);
        }
        if bucket.seen + 900 <= now {
            *bucket = Bucket::default();
        }
        if bucket.window <= now {
            bucket.window = now + 60;
            bucket.used = 0;
        }
        if bucket.used >= self.attempts {
            return Err(Error::RateLimited);
        }
        bucket.used += 1;
        bucket.seen = now;
        Ok(())
    }

    fn failed(&mut self, key: &K, now: i64) {
        let bucket = self.buckets.get_mut(key).expect("attempt reserved");
        bucket.failures = bucket.failures.saturating_add(1);
        if bucket.failures >= 4 {
            bucket.blocked_until = now + (15 << (bucket.failures - 4).min(5));
        }
    }

    fn clear(&mut self, key: &K) {
        self.buckets.remove(key);
    }
}

#[cfg(test)]
mod tests;

/// Transactional friend storage in the existing account database.
pub mod friends;
