//! Self-hosted account service. All addresses and secrets come from the operator.
use amper_accounts::{
    Request, Token,
    api::*,
    server::{self, Accounts, Error, Outcome, SignedIn},
    ticket::{Keys, Player, Signer},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use rusqlite::Connection;
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tower_http::cors::CorsLayer;

type LobbyKeys = std::collections::BTreeMap<String, String>;
struct Service {
    lobby_keys: LobbyKeys,
    accounts: Accounts,
    db: Connection,
    signer: Signer,
    verifier: amper_accounts::ticket::Verifier,
}
#[derive(Clone)]
struct App {
    service: Arc<Mutex<Service>>,
    capacity: Arc<tokio::sync::Semaphore>,
}

fn failure(e: Error) -> Response {
    let (status, code) = match e {
        Error::AlreadyClaimed => (409, "AlreadyClaimed"),
        Error::NameTaken => (409, "NameTaken"),
        Error::Name(_) => (400, "Name"),
        Error::WeakPassword => (400, "WeakPassword"),
        Error::InvalidCredentials => (401, "InvalidCredentials"),
        Error::SessionExpired => (401, "SessionExpired"),
        Error::RateLimited => (429, "RateLimited"),
        Error::Unavailable => (503, "Unavailable"),
    };
    (
        StatusCode::from_u16(status).unwrap(),
        Json(Failure {
            code: code.into(),
            message: e.to_string(),
        }),
    )
        .into_response()
}

impl Service {
    fn handle(
        &mut self,
        ip: IpAddr,
        path: &str,
        method: Method,
        bearer: Option<Token>,
        body: Bytes,
        now: i64,
    ) -> Result<Response, Error> {
        let Self {
            lobby_keys,
            db,
            accounts,
            signer,
            verifier,
        } = self;
        let mut run = |request, guest| accounts.handle(db, ip, now, request, guest);
        let token = || bearer.clone().ok_or(Error::SessionExpired);
        let bad = || StatusCode::BAD_REQUEST.into_response();
        let outcome = match path {
            "/v1/friends" => {
                use server::friends::FriendStore;
                let Ok(query) = serde_json::from_slice::<amper_accounts::friends::Query>(&body)
                else {
                    return Ok(bad());
                };
                use sha2::{Digest, Sha256};
                let key = lobby_keys
                    .get(&query.game)
                    .ok_or(Error::InvalidCredentials)?;
                if key.len() < 32 || Sha256::digest(key) != Sha256::digest(&query.relay_key) {
                    return Err(Error::InvalidCredentials);
                }
                return Ok(Json(db.friends(verifier, query, now)?).into_response());
            }
            "/v1/guests" => Outcome::SignedIn(accounts.guest(db, ip, now)?),
            "/v1/accounts" | "/v1/sessions" if method == Method::POST => {
                let Ok(Credentials { username, password }) = serde_json::from_slice(&body) else {
                    return Ok(bad());
                };
                if path == "/v1/accounts" {
                    let guest = if let Some(token) = bearer.clone() {
                        let Outcome::SignedIn(s) = run(Request::Resume { token }, None)? else {
                            unreachable!()
                        };
                        Some(s.account)
                    } else {
                        None
                    };
                    run(Request::Create { username, password }, guest)?
                } else {
                    run(Request::SignIn { username, password }, None)?
                }
            }
            "/v1/sessions" => run(Request::SignOut { token: token()? }, None)?,
            "/v1/password" => {
                let Ok(Change {
                    current,
                    replacement,
                }) = serde_json::from_slice(&body)
                else {
                    return Ok(bad());
                };
                run(
                    Request::ChangePassword {
                        token: token()?,
                        current,
                        replacement,
                    },
                    None,
                )?
            }
            "/v1/sessions/resume" => run(Request::Resume { token: token()? }, None)?,
            "/v1/tickets" => {
                let Ok(TicketRequest { game, session }) = serde_json::from_slice(&body) else {
                    return Ok(bad());
                };
                if game.is_empty() || game.len() > 128 {
                    return Ok(bad());
                }
                let login = session.or(bearer).ok_or(Error::SessionExpired)?;
                let Outcome::SignedIn(s) = run(
                    Request::Resume {
                        token: login.clone(),
                    },
                    None,
                )?
                else {
                    unreachable!()
                };
                let ticket = signer
                    .sign_login(player(db, &s)?, &game, now, &login)
                    .map_err(|_| Error::Unavailable)?;
                if lobby_keys.contains_key(&game) {
                    server::friends::grant(db, &login, &ticket, &game, now)?;
                }
                return Ok(Json(Ticket { ticket }).into_response());
            }
            _ => return Ok(StatusCode::NOT_FOUND.into_response()),
        };
        Ok(match outcome {
            Outcome::SignedOut => StatusCode::NO_CONTENT.into_response(),
            Outcome::SignedIn(s) => Json(Session {
                player: player(db, &s)?,
                token: s.token.or(bearer).ok_or(Error::Unavailable)?,
            })
            .into_response(),
        })
    }
}
fn player(db: &Connection, s: &SignedIn) -> Result<Player, Error> {
    Ok(Player {
        account: s.account,
        username: s.username.clone(),
        guest: server::username(db, s.account)?.is_none(),
    })
}

#[allow(clippy::disallowed_methods)] // Session expiry uses UTC.
async fn dispatch(
    State(app): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    uri: Uri,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let bearer = if let Some(h) = headers.get("authorization") {
        let Some(bytes) = h
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("Bearer "))
            .and_then(|s| B64.decode(s).ok())
            .and_then(|v| v.try_into().ok())
        else {
            return failure(Error::SessionExpired);
        };
        Some(Token::from_bytes(bytes))
    } else {
        None
    };
    let Ok(permit) = app.capacity.try_acquire_owned() else {
        return failure(Error::RateLimited);
    };
    let response = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut service = app.service.lock().map_err(|_| Error::Unavailable)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Unavailable)?
            .as_secs() as i64;
        // The panic is on the log. Its transaction rolls back, and the lock stays usable for the
        // next request.
        let handle = || service.handle(addr.ip(), uri.path(), method, bearer, body, now);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(handle))
            .unwrap_or(Err(Error::Unavailable))
    })
    .await
    .unwrap_or(Err(Error::Unavailable))
    .unwrap_or_else(failure);
    ([("cache-control", "no-store")], response).into_response()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let seed = zeroize::Zeroizing::new(std::fs::read(env::var("ACCOUNT_SEED")?)?);
    let signer = Signer::new(env::var("ACCOUNT_KID")?, seed.as_slice().try_into()?)
        .map_err(|_| "Invalid key id")?;
    let mut keys: Keys = match env::var("ACCOUNT_PUBLIC_KEYS") {
        Ok(file) => serde_json::from_slice(&std::fs::read(file)?)?,
        Err(_) => Keys::new(),
    };
    for (id, key) in signer.keys() {
        if keys.insert(id, key).is_some_and(|old| old != key) {
            return Err("Key id reused".into());
        }
    }
    if env::args().nth(1).as_deref() == Some("--public-keys") {
        println!("{}", serde_json::to_string(&keys)?);
        return Ok(());
    }
    let addr: SocketAddr = env::var("ACCOUNT_BIND")?.parse()?;
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(
        env::var("ACCOUNT_CERT")?,
        env::var("ACCOUNT_TLS_KEY")?,
    )
    .await?;
    let db = Connection::open(env::var("ACCOUNT_DB")?)?;
    server::initialize(&db)?;
    let lobby_keys = match env::var_os("ACCOUNT_LOBBY_KEYS") {
        Some(path) => serde_json::from_slice::<LobbyKeys>(&std::fs::read(path)?)?,
        None => LobbyKeys::new(),
    };
    if lobby_keys.values().any(|key| key.len() < 32) {
        return Err("lobby keys require at least 32 characters".into());
    }
    let app = router(db, signer, keys, lobby_keys)?;
    axum_server::bind_rustls(addr, tls)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await?;
    Ok(())
}

fn router(
    db: Connection,
    signer: Signer,
    keys: Keys,
    lobby_keys: LobbyKeys,
) -> Result<Router, Error> {
    let verifier = amper_accounts::ticket::Verifier::new(keys.clone());
    let state = App {
        service: Arc::new(Mutex::new(Service {
            lobby_keys,
            accounts: Accounts::new()?,
            db,
            signer,
            verifier,
        })),
        capacity: Arc::new(tokio::sync::Semaphore::new(32)),
    };
    Ok(Router::new()
        .route("/v1/keys", get(move || async move { Json(keys) }))
        .route("/v1/guests", post(dispatch))
        .route("/v1/accounts", post(dispatch))
        .route("/v1/sessions", post(dispatch).delete(dispatch))
        .route("/v1/sessions/resume", post(dispatch))
        .route("/v1/password", post(dispatch))
        .route("/v1/tickets", post(dispatch))
        .route("/v1/friends", post(dispatch))
        .layer(DefaultBodyLimit::max(4096))
        .layer(tower_http::timeout::TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(20),
        ))
        .layer(CorsLayer::permissive())
        .with_state(state))
}

#[cfg(all(test, feature = "client"))]
#[tokio::test]
async fn https_session_and_guest_claim() {
    use amper_accounts::{
        Password,
        client::{AccountService, Error as ClientError},
        ticket::Verifier,
    };
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem().into_bytes();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(
        pem.clone(),
        cert.signing_key.serialize_pem().into_bytes(),
    )
    .await
    .unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let db = Connection::open_in_memory().unwrap();
    server::initialize(&db).unwrap();
    let signer = Signer::new("first".into(), &[3; 32]).unwrap();
    let verifier = Verifier::new(signer.keys());
    let keys = signer.keys();
    let app = router(
        db,
        signer,
        keys,
        LobbyKeys::from([("arena".into(), "a".repeat(64))]),
    )
    .unwrap();
    let task = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let client = || AccountService::pinned(&origin, dir.path().into(), &pem).unwrap();
    let mut c = client();
    let password = || Password::new("one long password".into());
    let name = || "River".to_owned();
    let created = c.create(name(), password()).await.unwrap();
    c.sign_out().await.unwrap();
    assert!(!client().remembered());
    assert_eq!(c.sign_in(name(), password()).await.unwrap(), created);
    let mut c = client();
    assert_eq!(c.resume().await.unwrap(), created);
    let ticket = c.ticket("arena").await.unwrap();
    // wall-clock: epoch shared with the running HTTPS service
    #[allow(clippy::disallowed_methods)]
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(verifier.verify(&ticket, "arena", now).unwrap(), created);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap();
    let check = |credential| {
        http.post(format!("{origin}/v1/friends"))
            .json(&amper_accounts::friends::Query {
                relay_key: "a".repeat(64),
                game: "arena".into(),
                credential,
                change: amper_accounts::friends::Change::Refresh,
            })
            .send()
    };
    let active = check(ticket.clone())
        .await
        .unwrap()
        .json::<amper_accounts::friends::Reply>()
        .await
        .unwrap()
        .session;
    assert_eq!(check(ticket).await.unwrap().status().as_u16(), 401);
    let unclaimed = c.ticket("arena").await.unwrap();
    c.change_password(password(), Password::new("different long password".into()))
        .await
        .unwrap();
    for revoked in [active, unclaimed] {
        assert_eq!(check(revoked).await.unwrap().status().as_u16(), 401);
    }
    c.sign_out().await.unwrap();
    let guest = c.guest().await.unwrap();
    assert!(guest.guest);
    let mut c = client();
    assert_eq!(c.resume().await.unwrap(), guest);
    let claimed = c.claim("Meadow".into(), password()).await.unwrap();
    assert_eq!(claimed.account, guest.account);
    assert!(!claimed.guest);
    assert!(
        matches!(c.claim("Another".into(),password()).await,Err(ClientError::Refused(e)) if e.code=="AlreadyClaimed")
    );
    task.abort();
}

#[cfg(all(test, feature = "client"))]
#[path = "../tests/online/self_host.rs"]
mod self_host;

#[cfg(all(test, feature = "screens"))]
#[path = "../tests/online/kept_guest.rs"]
mod kept_guest;
