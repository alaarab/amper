use super::*;
use amper_accounts::{Password, client::AccountService};
use amper_lobby::authenticated::{Lobby, PROTOCOL};
use amper_net::{
    client::{Join, JoinError, JoinState},
    lobby::{Action, Update},
    transport::*,
};

fn fresh() -> Signer {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    Signer::new("first".into(), &seed).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn signed_lobby() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem().into_bytes();
    let key = cert.signing_key.serialize_pem().into_bytes();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(pem.clone(), key.clone())
        .await
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let db = Connection::open_in_memory().unwrap();
    server::initialize(&db).unwrap();
    let mut signing_seed = [0; 32];
    getrandom::fill(&mut signing_seed).unwrap();
    let signer = Signer::new("first".into(), &signing_seed).unwrap();
    let keys = signer.keys();
    let app = router(db, signer, keys, LobbyKeys::new()).unwrap();
    let accounts = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("cert.pem");
    let key_path = dir.path().join("key.pem");
    std::fs::write(&cert_path, &pem).unwrap();
    std::fs::write(&key_path, key).unwrap();
    let keys: Keys = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap()
        .get(format!("{origin}/v1/keys"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut lobby = Lobby::bind(
        "127.0.0.1:0".parse().unwrap(),
        CertificateConfig::pem(&cert_path, key_path),
        keys,
        "arena".into(),
    )
    .unwrap();
    let mut config = ConnectConfig::new(lobby.local_addr().to_string());
    config.cert_hash = Some(pem_cert_hash(&cert_path).unwrap());
    let mut client = AccountService::pinned(&origin, dir.path().into(), &pem).unwrap();
    let password = || Password::new("one long password".into());
    let player = client.create("River".into(), password()).await.unwrap();
    client.sign_out().await.unwrap();
    assert_eq!(
        client.sign_in("River".into(), password()).await.unwrap(),
        player
    );
    let ticket = client.ticket("arena").await.unwrap();
    let mut join = |ticket: String| {
        let mut join = Join::new(connect(&config), PROTOCOL).with_ticket(ticket);
        for _ in 0..2000 {
            lobby.poll();
            match join.poll() {
                Ok(amper_net::client::JoinState::Seat(_)) => return join.ready(),
                Ok(amper_net::client::JoinState::Closed(c)) => return Err(JoinError::Closed(c)),
                Err(e) => return Err(e),
                // wall-clock: poll backoff for loopback I/O
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        panic!("lobby join timed out")
    };
    #[allow(clippy::disallowed_methods)]
    // wall-clock: epoch shared with the ticket verifier
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let local = Signer::new("first".into(), &signing_seed).unwrap();
    let mut guest = player.clone();
    guest.guest = true;
    for invalid in [
        local.sign(guest, "arena", now).unwrap(),
        local.sign(player.clone(), "another", now).unwrap(),
        fresh().sign(player.clone(), "arena", now).unwrap(),
        local.sign(player.clone(), "arena", now - 301).unwrap(),
    ] {
        assert!(
            matches!(join(invalid),Err(JoinError::Closed(c)) if c.code==close_code::UNAUTHORIZED)
        );
    }
    let mut socket = join(ticket).unwrap();
    socket
        .send_frame(
            Channel::Control,
            &serde_json::to_vec(&Action::CreateParty).unwrap(),
        )
        .unwrap();
    for _ in 0..2000 {
        lobby.poll();
        let mut joined = false;
        socket.poll(&mut |event| {
            if let Received::Frame(Channel::Control, data) = event {
                for update in serde_json::from_slice::<Vec<Update>>(data).unwrap() {
                    if let Update::Social(s) = update
                        && let Some(p) = s.party
                    {
                        assert_eq!(p.leader, player.account.to_string());
                        joined = true;
                    }
                }
            }
        });
        if joined {
            accounts.abort();
            return;
        }
        // wall-clock: poll backoff for loopback I/O
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("party update timed out");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_friends() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let pem = cert.cert.pem().into_bytes();
    let key = cert.signing_key.serialize_pem().into_bytes();
    let tls = axum_server::tls_rustls::RustlsConfig::from_pem(pem.clone(), key.clone())
        .await
        .unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let db = Connection::open_in_memory().unwrap();
    server::initialize(&db).unwrap();
    let mut signing_seed = [0; 32];
    getrandom::fill(&mut signing_seed).unwrap();
    let signer = Signer::new("first".into(), &signing_seed).unwrap();
    let keys = signer.keys();
    let lobby_keys = LobbyKeys::from([
        ("One".into(), "a".repeat(64)),
        ("Two".into(), "b".repeat(64)),
    ]);
    let app = router(db, signer, keys.clone(), lobby_keys.clone()).unwrap();
    let accounts = tokio::spawn(async move {
        axum_server::from_tcp_rustls(listener, tls)
            .unwrap()
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let cert_path = dir.path().join("cert.pem");
    let key_path = dir.path().join("key.pem");
    std::fs::write(&cert_path, &pem).unwrap();
    std::fs::write(&key_path, key).unwrap();
    use amper_net::lobby::{Change::*, Status};
    let bind = |game: &str| {
        Lobby::bind_shared(
            "127.0.0.1:0".parse().unwrap(),
            CertificateConfig::pem(&cert_path, &key_path),
            keys.clone(),
            game.into(),
            &origin,
            lobby_keys[game].clone(),
            Some(&pem),
        )
        .unwrap()
    };
    let mut one = bind("One");
    let mut two = bind("Two");
    let client = |sub| AccountService::pinned(&origin, dir.path().join(sub), &pem).unwrap();
    let mut a = client("a");
    let mut b = client("b");
    let password = || Password::new("one long password".into());
    let river = a.create("River".into(), password()).await.unwrap().account;
    let lake = b.create("Lake".into(), password()).await.unwrap().account;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
        .build()
        .unwrap();
    for credential in [
        "apt1.forged".to_owned(),
        a.ticket("Two").await.unwrap(),
        "unknown session".into(),
    ] {
        let reply = http
            .post(format!("{origin}/v1/friends"))
            .json(&amper_accounts::friends::Query {
                relay_key: lobby_keys["One"].clone(),
                game: "One".into(),
                credential,
                change: Refresh,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status().as_u16(), 401);
    }
    let spoof = http
        .post(format!("{origin}/v1/friends"))
        .json(&amper_accounts::friends::Query {
            relay_key: lobby_keys["Two"].clone(),
            credential: a.ticket("One").await.unwrap(),
            game: "One".into(),
            change: Refresh,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(spoof.status().as_u16(), 401);
    let join = |lobby: &mut Lobby, ticket, empty: bool| {
        let mut config = ConnectConfig::new(lobby.local_addr().to_string());
        config.cert_hash = Some(pem_cert_hash(&cert_path).unwrap());
        let mut join = Join::new(connect(&config), PROTOCOL).with_ticket(ticket);
        for _ in 0..2000 {
            lobby.poll();
            if let amper_net::client::JoinState::Seat(_) = join.poll().unwrap() {
                let mut socket = join.ready().unwrap();
                let initial = exchange(lobby, &mut *socket, None);
                assert!(amper_net::lobby::shared_friends(&initial));
                if empty {
                    assert_eq!(
                        serde_json::to_value(
                            serde_json::from_slice::<Vec<Update>>(&initial).unwrap()
                        )
                        .unwrap(),
                        serde_json::json!([{"Social":{"friends":[],"requests":[],"party":null,"invites":[]}}])
                    );
                }
                return socket;
            }
            // wall-clock: loopback I/O
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("shared lobby join timed out")
    };
    let mut first = join(&mut one, a.ticket("One").await.unwrap(), true);
    let numeric = serde_json::to_vec(&Action::Request(lake.to_string())).unwrap();
    let absent = exchange(&mut one, &mut *first, Some(&numeric));
    let mut stranger = join(&mut one, b.ticket("One").await.unwrap(), true);
    assert_eq!(absent, exchange(&mut one, &mut *first, Some(&numeric)));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&absent).unwrap()[..],
        [Update::Error(e),Update::Social(_)] if e=="unknown guest")
    );
    for bad in ["invalid", "9223372036854775808"] {
        for (action, error) in [
            (Action::Accept(bad.into()), "no request"),
            (Action::Remove(bad.into()), "not friends"),
        ] {
            let bytes = serde_json::to_vec(&action).unwrap();
            let reply = exchange(&mut one, &mut *first, Some(&bytes));
            assert!(
                matches!(&serde_json::from_slice::<Vec<Update>>(&reply).unwrap()[..],
                [Update::Error(e),Update::Social(_)] if e==error)
            );
        }
    }
    assert!(social(&mut one, &mut *first, Refresh).0.contacts.is_empty());
    assert!(
        social(&mut one, &mut *stranger, Refresh)
            .0
            .contacts
            .is_empty()
    );
    drop(stranger);
    // The newer ticket selects Two as Lake's active game.

    let mut second = join(&mut two, b.ticket("Two").await.unwrap(), true);
    let code = social(&mut two, &mut *second, Refresh).0.code;
    let sent = exchange(&mut one, &mut *first, Some(br#"{"Request":"Lake"}"#));
    assert!(matches!(
        &serde_json::from_slice::<Vec<Update>>(&sent).unwrap()[..],
        [Update::Social(_)]
    ));
    assert_eq!(
        social(&mut two, &mut *second, Refresh).0.contacts[0].status,
        Status::Incoming
    );
    assert!(
        social(&mut two, &mut *second, Decline(river))
            .0
            .contacts
            .is_empty()
    );
    assert_eq!(
        social(&mut one, &mut *first, Request(code)).0.contacts[0].status,
        Status::Sent
    );
    assert_eq!(
        social(&mut two, &mut *second, Accept(river)).0.contacts[0]
            .game
            .as_deref(),
        Some("One")
    );
    let (list, snapshot) = social(&mut one, &mut *first, Refresh);
    assert_eq!(list.contacts[0].game.as_deref(), Some("Two"));
    assert!(snapshot.friends[0].advertised_party.is_none());
    // Both players now have an older session in Two. The newer One
    // connection must disable both directions of party joining there.
    let mut older = join(&mut two, a.ticket("Two").await.unwrap(), false);
    social(&mut two, &mut *older, Refresh);
    exchange(&mut two, &mut *second, Some(br#""CreateParty""#));
    exchange(&mut two, &mut *second, Some(br#"{"Advertise":true}"#));
    let former = social(&mut two, &mut *older, Refresh).1.friends[0]
        .advertised_party
        .clone()
        .unwrap();
    drop(first);
    drop(one);
    let mut one = bind("One");
    let mut first = join(&mut one, a.ticket("One").await.unwrap(), false);
    assert_eq!(
        social(&mut one, &mut *first, Refresh).0.contacts[0].account,
        lake
    );
    assert!(
        social(&mut two, &mut *older, Refresh).1.friends[0]
            .advertised_party
            .is_none()
    );
    let stale = serde_json::to_vec(&Action::JoinFriend {
        account: lake.to_string(),
        party: former,
    })
    .unwrap();
    let denied = exchange(&mut two, &mut *older, Some(&stale));
    assert!(matches!(
        serde_json::from_slice::<Vec<Update>>(&denied)
            .unwrap()
            .first(),
        Some(Update::Error(_))
    ));
    let mut same = join(&mut one, b.ticket("One").await.unwrap(), false);
    social(&mut one, &mut *same, Refresh);
    exchange(&mut one, &mut *same, Some(br#""CreateParty""#));
    exchange(&mut one, &mut *same, Some(br#"{"Advertise":true}"#));
    let party = social(&mut one, &mut *first, Refresh).1.friends[0]
        .advertised_party
        .clone()
        .unwrap();
    let action = serde_json::to_vec(&Action::JoinFriend {
        account: lake.to_string(),
        party,
    })
    .unwrap();
    let joined = exchange(&mut one, &mut *first, Some(&action));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&joined).unwrap()[..],[Update::Social(s)] if s.party.as_ref().unwrap().members.len()==2)
    );
    exchange(&mut one, &mut *first, Some(br#""Leave""#));
    let invite = serde_json::to_vec(&Action::Invite(river.to_string())).unwrap();
    exchange(&mut one, &mut *same, Some(&invite));
    let token = social(&mut one, &mut *first, Refresh).1.invites[0]
        .1
        .clone();
    social(&mut one, &mut *same, Block(river));
    let accept = serde_json::to_vec(&Action::Respond {
        token,
        accept: true,
    })
    .unwrap();
    let denied = exchange(&mut one, &mut *first, Some(&accept));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&denied).unwrap()[..],
        [Update::Error(_),Update::Social(s)] if s.party.is_none() && s.invites.is_empty())
    );
    social(&mut one, &mut *same, Unblock(river));
    social(&mut one, &mut *first, Request("Lake".into()));
    social(&mut one, &mut *same, Accept(river));
    assert!(
        social(&mut one, &mut *first, Remove(lake))
            .0
            .contacts
            .is_empty()
    );
    social(&mut one, &mut *first, Request("Lake".into()));
    social(&mut two, &mut *second, Block(river));
    assert!(social(&mut one, &mut *first, Refresh).0.contacts.is_empty());
    assert!(
        social(&mut one, &mut *first, Request("Lake".into()))
            .0
            .error
            .is_some()
    );
    exchange(&mut one, &mut *first, Some(br#""Leave""#));
    let refused = exchange(&mut one, &mut *first, Some(&action));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&refused).unwrap()[..],[Update::Error(_),Update::Social(s)] if s.party.is_none())
    );
    a.sign_out().await.unwrap();
    let expired = exchange(&mut one, &mut *first, Some(br#""Refresh""#));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&expired).unwrap()[..],[Update::Error(message),Update::Social(_)] if message=="Reconnect with a new play ticket.")
    );
    accounts.abort();
    let local = exchange(&mut one, &mut *first, Some(br#""CreateParty""#));
    assert!(
        matches!(&serde_json::from_slice::<Vec<Update>>(&local).unwrap()[..],[Update::Social(s)] if s.party.is_some())
    );
}

fn exchange(lobby: &mut Lobby, socket: &mut dyn Transport, bytes: Option<&[u8]>) -> Vec<u8> {
    if let Some(bytes) = bytes {
        socket.send_frame(Channel::Control, bytes).unwrap();
    }
    let mut buffer = Vec::new();
    for _ in 0..2000 {
        lobby.poll();
        let mut reply = None;
        socket.poll(&mut |event| {
            if let Received::Frame(Channel::Control, data) = event {
                reply = Some(data.to_vec())
            }
        });
        if let Some(reply) = reply {
            if let Some(chunk) = reply.strip_prefix(&amper_lobby::authenticated::MORE) {
                buffer.extend_from_slice(chunk);
                socket
                    .send_frame(Channel::Control, &amper_lobby::authenticated::NEXT)
                    .unwrap();
                continue;
            }
            buffer.extend(reply);
            return buffer;
        }
        // wall-clock: loopback I/O
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("social reply timed out")
}

fn social(
    lobby: &mut Lobby,
    socket: &mut dyn Transport,
    change: amper_net::lobby::Change,
) -> (amper_net::lobby::List, amper_net::lobby::Snapshot) {
    use amper_net::lobby::{SocialReply, SocialRequest};
    let bytes = serde_json::to_vec(&SocialRequest::FriendsV1(change)).unwrap();
    let result = exchange(lobby, socket, Some(&bytes));
    match serde_json::from_slice(&result).unwrap() {
        SocialReply::FriendsV1(list, snapshot) => (list, snapshot),
        SocialReply::UnavailableV1(message) => panic!("{message}"),
    }
}

// A real HTTPS listener with the selected account routes, plus the same offline
// ticket signer and native transport used by the authenticated lobby.
struct RelayFixture {
    lobby: Lobby,
    signer: Signer,
    last_ticket: String,
    config: ConnectConfig,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

impl Drop for RelayFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl RelayFixture {
    async fn new(app: Router) -> Self {
        Self::bind(app, true).await
    }

    async fn bind(app: Router, shared: bool) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let pem = cert.cert.pem().into_bytes();
        let key = cert.signing_key.serialize_pem().into_bytes();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(pem.clone(), key.clone())
            .await
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum_server::from_tcp_rustls(listener, tls)
                .unwrap()
                .serve(app.into_make_service())
                .await
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let cert_path = dir.path().join("cert.pem");
        let key_path = dir.path().join("key.pem");
        std::fs::write(&cert_path, &pem).unwrap();
        std::fs::write(&key_path, key).unwrap();
        let signer = fresh();
        let addr = "127.0.0.1:0".parse().unwrap();
        let cert = CertificateConfig::pem(&cert_path, key_path);
        let lobby = if shared {
            Lobby::bind_shared(
                addr,
                cert,
                signer.keys(),
                "One".into(),
                &origin,
                "x".repeat(64),
                Some(&pem),
            )
        } else {
            Lobby::bind(addr, cert, signer.keys(), "One".into())
        }
        .unwrap();
        let mut config = ConnectConfig::new(lobby.local_addr().to_string());
        config.cert_hash = Some(pem_cert_hash(&cert_path).unwrap());
        Self {
            lobby,
            signer,
            last_ticket: String::new(),
            config,
            task,
            _dir: dir,
        }
    }

    fn dial(&mut self, account: i64) -> Join {
        #[allow(clippy::disallowed_methods)]
        // wall-clock: epoch shared with the running ticket verifier
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ticket = self
            .signer
            .sign(
                Player {
                    account,
                    username: format!("User{account}"),
                    guest: false,
                },
                "One",
                now,
            )
            .unwrap();
        self.last_ticket = ticket.clone();
        Join::new(connect(&self.config), PROTOCOL).with_ticket(ticket)
    }

    fn join(&mut self, account: i64, shared: bool) -> Box<dyn Transport> {
        self.join_account(account, shared, false)
    }

    /// The lobby sees the previous link close on another thread. Only a reconnect
    /// may retry while that notification is in flight.
    fn rejoin(&mut self, account: i64) -> Box<dyn Transport> {
        self.join_account(account, true, true)
    }

    fn join_account(&mut self, account: i64, shared: bool, reconnect: bool) -> Box<dyn Transport> {
        let mut join = self.dial(account);
        for _ in 0..2000 {
            self.lobby.poll();
            let state = join.poll();
            if let Ok(JoinState::Closed(close)) | Err(JoinError::Closed(close)) = state {
                assert_eq!(
                    (close.reason, close.is_full()),
                    (CloseReason::Refused, false)
                );
                assert!(reconnect, "unexpected refusal on initial join");
                join = self.dial(account);
                continue;
            }
            if let JoinState::Seat(_) = state.unwrap() {
                let mut socket = join.ready().unwrap();
                let ready = exchange(&mut self.lobby, &mut *socket, None);
                assert_eq!(amper_net::lobby::shared_friends(&ready), shared);
                if !shared {
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&ready).unwrap(),
                        serde_json::json!([{"Social":{"friends":[],"requests":[],"party":null,"invites":[]}}])
                    );
                }
                return socket;
            }
            // wall-clock: poll backoff for loopback I/O
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("relay fixture join timed out")
    }

    fn action(&mut self, socket: &mut dyn Transport, action: Action) -> Vec<Update> {
        let bytes = serde_json::to_vec(&action).unwrap();
        serde_json::from_slice(&exchange(&mut self.lobby, socket, Some(&bytes))).unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[should_panic(expected = "unexpected refusal on initial join")]
async fn an_initial_join_does_not_retry_a_duplicate_account() {
    let mut fixture = RelayFixture::bind(Router::new(), false).await;
    let _connected = fixture.join(1, false);
    let _duplicate = fixture.join(1, false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_friends_route_keeps_legacy_workflow() {
    for app in [
        Router::new().route("/v1/keys", get(|| async { "{}" })),
        Router::new().route("/v1/friends", get(|| async { "{}" })),
    ] {
        let mut fixture = RelayFixture::new(app).await;
        let mut a = fixture.join(1, false);
        let mut b = fixture.join(2, false);
        fixture.action(&mut *a, Action::Request("2".into()));
        assert!(
            matches!(&fixture.action(&mut *b,Action::Refresh)[..],[Update::Social(s)] if s.requests==["1"])
        );
        assert!(
            matches!(&fixture.action(&mut *b,Action::Accept("1".into()))[..],[Update::Social(s)] if s.friends[0].account=="1")
        );
        assert!(
            matches!(&fixture.action(&mut *a,Action::Remove("2".into()))[..],[Update::Social(s)] if s.friends.is_empty())
        );
        assert!(
            matches!(&fixture.action(&mut *b,Action::Refresh)[..],[Update::Social(s)] if s.friends.is_empty())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_social_does_not_hold_leave_or_browse() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(tokio::sync::Notify::new());
    let started = entered.clone();
    let gate = release.clone();
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| async move {
            if body.get("credential").is_some() && !started.swap(true, Ordering::SeqCst) {
                let _ = tokio::time::timeout(Duration::from_secs(8), gate.notified()).await;
            }
            StatusCode::SERVICE_UNAVAILABLE
        }),
    );
    let mut fixture = RelayFixture::new(app).await;
    let mut player = fixture.join(1, true);
    let mut stranger = fixture.join(2, true);
    fixture.action(&mut *player, Action::CreateParty);
    player
        .send_frame(Channel::Control, br#""Refresh""#)
        .unwrap();
    for _ in 0..1000 {
        fixture.lobby.poll();
        if entered.load(Ordering::SeqCst) {
            break;
        }
        // wall-clock: poll backoff for the HTTPS request to reach the test server
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        entered.load(Ordering::SeqCst),
        "timed out waiting for social request"
    );
    #[allow(clippy::disallowed_methods)]
    // wall-clock: real time is the latency regression under test
    let start = std::time::Instant::now();
    assert!(
        matches!(&fixture.action(&mut *player,Action::Leave)[..],[Update::Social(s)] if s.party.is_none())
    );
    assert!(matches!(
        &fixture.action(&mut *player, Action::Browse(1))[..],
        [Update::Listings(_), Update::Social(_)]
    ));
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "Leave and Browse exceeded one second"
    );
    release.notify_one();
    let failure = exchange(&mut fixture.lobby, &mut *player, None);
    assert!(matches!(
        &serde_json::from_slice::<Vec<Update>>(&failure).unwrap()[..],
        [Update::Error(_), Update::Social(_)]
    ));
    assert!(matches!(
        &fixture.action(&mut *player, Action::Refresh)[..],
        [Update::Social(_)]
    ));
    assert!(matches!(
        &fixture.action(&mut *player, Action::Request("User2".into()))[..],
        [Update::Error(_), Update::Social(_)]
    ));
    assert!(
        matches!(&fixture.action(&mut *stranger,Action::Refresh)[..],[Update::Error(_),Update::Social(s)] if s.requests.is_empty())
    );
}

fn account_reply(count: usize) -> amper_accounts::friends::Reply {
    use amper_accounts::friends::{Contact, List, Reply, Status};
    Reply {
        current_game: true,
        session: "session".into(),
        list: List {
            code: "#1234567890".into(),
            error: None,
            contacts: (2..count + 2)
                .map(|id| Contact {
                    account: id as i64,
                    name: format!("Friend{id}"),
                    status: Status::Friends,
                    game: Some("One".into()),
                })
                .collect(),
        },
    }
}

// Keep every control frame, including local replies that arrive in the same
// transport poll as the final Social chunk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_actions_during_social_chunks() {
    use amper_lobby::authenticated::{MORE, NEXT};
    use amper_net::lobby::{Change, SocialReply, SocialRequest};
    let app = Router::new().route("/v1/friends", post(|| async { Json(account_reply(500)) }));
    let mut f = RelayFixture::new(app).await;
    let mut client = f.join(1, true);
    for after_chunk in [1, 2] {
        f.action(&mut *client, Action::CreateParty);
        let refresh = serde_json::to_vec(&SocialRequest::FriendsV1(Change::Refresh)).unwrap();
        client.send_frame(Channel::Control, &refresh).unwrap();
        let mut chunks = 0;
        let mut bytes = Vec::new();
        let mut replies = Vec::new();
        for _ in 0..3000 {
            f.lobby.poll();
            let mut frames = Vec::new();
            client.poll(&mut |event| match event {
                Received::Frame(Channel::Control, data) => frames.push(data.to_vec()),
                Received::Closed(c) => panic!("unexpected close {c:?}"),
                _ => {}
            });
            for frame in frames {
                if let Some(part) = frame.strip_prefix(&MORE) {
                    chunks += 1;
                    bytes.extend_from_slice(part);
                    if chunks == after_chunk {
                        for action in [Action::Leave, Action::Browse(1)] {
                            client
                                .send_frame(Channel::Control, &serde_json::to_vec(&action).unwrap())
                                .unwrap();
                        }
                    }
                    client.send_frame(Channel::Control, &NEXT).unwrap();
                } else {
                    bytes.extend(frame);
                    replies.push(std::mem::take(&mut bytes));
                }
            }
            if replies.len() == 3 {
                break;
            }
            // wall-clock: poll backoff for loopback I/O
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(replies.len(), 3, "timed out waiting for queued actions");
        assert!(chunks >= 2);
        let SocialReply::FriendsV1(list, snapshot) = serde_json::from_slice(&replies[0]).unwrap()
        else {
            panic!("expected Social")
        };
        assert_eq!(list.contacts, account_reply(500).list.contacts);
        assert!(snapshot.party.is_some());
        assert!(
            matches!(&serde_json::from_slice::<Vec<Update>>(&replies[1]).unwrap()[..],[Update::Social(s)] if s.party.is_none())
        );
        assert!(
            matches!(&serde_json::from_slice::<Vec<Update>>(&replies[2]).unwrap()[..],[Update::Listings(_),Update::Social(s)] if s.party.is_none())
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_only_keeps_031_chunk_refusal() {
    use amper_lobby::authenticated::{MORE, NEXT};
    use amper_net::lobby::Listing;
    let mut f = RelayFixture::bind(Router::new(), false).await;
    let mut hosts = Vec::new();
    for id in 1..=4 {
        let mut host = f.join(id, false);
        f.action(
            &mut *host,
            Action::Host(Listing {
                name: "x".repeat(3000),
                mode: "".into(),
                region: "".into(),
                protocol: 1,
                slots: 4,
                filled: 1,
            }),
        );
        hosts.push(host);
    }
    for after_chunk in [1, 2] {
        let mut client = f.join(10 + after_chunk, false);
        client
            .send_frame(Channel::Control, br#"{"Browse":1}"#)
            .unwrap();
        let mut chunks = 0;
        let mut closed = None;
        for _ in 0..2000 {
            f.lobby.poll();
            let mut more = false;
            client.poll(&mut |event| match event {
                Received::Closed(c) => closed = Some(c.code),
                Received::Frame(Channel::Control, data) => {
                    assert!(data.starts_with(&MORE));
                    more = true;
                }
                _ => {}
            });
            if closed.is_some() {
                break;
            }
            if more {
                chunks += 1;
                let bytes: &[u8] = if chunks == after_chunk {
                    br#""Leave""#
                } else {
                    &NEXT
                };
                client.send_frame(Channel::Control, bytes).unwrap();
            }
            // wall-clock: poll backoff for loopback I/O
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(chunks, after_chunk);
        assert_eq!(
            closed,
            Some(close_code::REFUSED),
            "expected 0.3.1 refusal before deadline"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relay_response_limits() {
    use amper_net::lobby::{Change, SocialReply, SocialRequest};
    use axum::body::{Body, Bytes};
    use futures_util::{StreamExt, stream};
    for case in 0..4 {
        let app = Router::new().route(
            "/v1/friends",
            post(move || async move {
                let mut valid = serde_json::to_vec(&account_reply(1)).unwrap();
                match case {
                    0 => Body::from(serde_json::to_vec(&account_reply(501)).unwrap()),
                    1 => {
                        valid.resize(600_000, b' ');
                        Body::from(valid)
                    }
                    2 => {
                        valid.resize(600_000, b' ');
                        let parts = valid
                            .chunks(8192)
                            .map(|part| {
                                Ok::<_, std::convert::Infallible>(Bytes::copy_from_slice(part))
                            })
                            .collect::<Vec<_>>();
                        // No Content-Length and no EOF before the request timeout.
                        Body::from_stream(stream::iter(parts).chain(stream::once(async {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(15),
                                std::future::pending::<()>(),
                            )
                            .await;
                            Ok(Bytes::new())
                        })))
                    }
                    _ => Body::from_stream(stream::iter([valid, vec![]]).then(|part| async move {
                        // Hold EOF beyond the relay deadline even after a valid JSON value.
                        if part.is_empty() {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(15),
                                std::future::pending::<()>(),
                            )
                            .await;
                        }
                        Ok::<_, std::convert::Infallible>(Bytes::from(part))
                    })),
                }
            }),
        );
        let mut f = RelayFixture::new(app).await;
        let mut player = f.join(1, true);
        let request = serde_json::to_vec(&SocialRequest::FriendsV1(Change::Refresh)).unwrap();
        // wall-clock: real time distinguishes early rejection from the HTTPS timeout
        let start = tokio::time::Instant::now();
        let reply = exchange(&mut f.lobby, &mut *player, Some(&request));
        if case == 2 {
            assert!(
                start.elapsed() < Duration::from_secs(4),
                "oversized body reached the five-second relay deadline"
            );
        }
        assert!(
            matches!(
                serde_json::from_slice(&reply).unwrap(),
                SocialReply::UnavailableV1(_)
            ),
            "case {case}"
        );
        f.action(&mut *player, Action::Browse(1));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_route_after_probe_outage_stays_shared() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    const CHILD: &str = "AMPER_TEST_ROUTE_LOG";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("stderr");
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "self_host::missing_route_after_probe_outage_stays_shared",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        for _ in 0..1500 {
            if let Some(status) = child.try_wait().unwrap() {
                let output = std::fs::read_to_string(log).unwrap();
                assert!(status.success(), "{output}");
                let lines: Vec<_> = output
                    .lines()
                    .filter(|line| line.contains("account service does not have shared friends"))
                    .collect();
                assert_eq!(lines.len(), 2, "{output}");
                assert!(lines[0].contains("404") && lines[1].contains("405"));
                return;
            }
            // wall-clock: poll backoff for diagnostic subprocess
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        panic!("diagnostic subprocess timed out");
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let app = Router::new().route(
        "/v1/friends",
        post(move || {
            let n = count.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                    1 | 5 => StatusCode::NOT_FOUND.into_response(),
                    3 => Json(account_reply(0)).into_response(),
                    _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
                }
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    let mut player = f.join(1, true);
    for step in 1..=5 {
        if step == 3 {
            assert!(matches!(
                &f.action(&mut *player, Action::Refresh)[..],
                [Update::Social(_)]
            ));
        } else {
            assert!(
                matches!(&f.action(&mut *player,Action::Request("User2".into()))[..],
                [Update::Error(message),Update::Social(_)] if message=="Account service unavailable")
            );
        }
    }
    let _other = f.join(2, true);
    assert_eq!(calls.load(Ordering::SeqCst), 6);
}

// Frozen v0.3.1 client messages and decoder. Do not use current wire types.
#[path = "../fixtures/lobby_031.rs"]
mod legacy;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_outage_notice_after_rate_limit() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| {
            let count = calls.clone();
            async move {
                if body.get("credential").is_none() {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                match count.fetch_add(1, Ordering::SeqCst) {
                    1 => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    3 => Json(account_reply(0)).into_response(),
                    _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                }
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    let mut player = f.join(1, true);
    let request = serde_json::to_vec(&legacy::Action::Refresh).unwrap();
    let unavailable = Some("Account service unavailable");
    for notice in [
        unavailable,
        Some("Too many requests. Try again in a minute."),
        None,
        None,
        unavailable,
    ] {
        let bytes = exchange(&mut f.lobby, &mut *player, Some(&request));
        let updates = serde_json::from_slice::<Vec<legacy::Update>>(&bytes).unwrap();
        assert_eq!(
            match updates.first() {
                Some(legacy::Update::Error(message)) => Some(message.as_str()),
                _ => None,
            },
            notice
        );
        assert!(matches!(updates.last(), Some(legacy::Update::Social(_))));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lost_ticket_response_requires_a_new_ticket() {
    use axum::response::IntoResponse;
    let claimed = Arc::new(std::sync::Mutex::new(None));
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| {
            let state = claimed.clone();
            async move {
                let Some(ticket) = body.get("credential") else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let mut used = state.lock().unwrap();
                match used.as_ref() {
                    None => {
                        *used = Some(ticket.clone());
                        "truncated".into_response()
                    }
                    Some(old) if old == ticket => StatusCode::UNAUTHORIZED.into_response(),
                    _ => Json(account_reply(0)).into_response(),
                }
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    let mut player = f.join(1, true);
    for expected in [
        "Invalid account response",
        "Reconnect with a new play ticket.",
    ] {
        assert!(
            matches!(&f.action(&mut *player,Action::Refresh)[..],[Update::Error(msg),_] if msg==expected)
        );
    }
    drop(player);
    let mut fresh = f.rejoin(1);
    assert!(matches!(
        &f.action(&mut *fresh, Action::Refresh)[..],
        [Update::Social(_)]
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn route_changes_only_apply_after_reprobe() {
    use axum::response::IntoResponse;
    use std::sync::atomic::{AtomicBool, Ordering};
    let enabled = Arc::new(AtomicBool::new(false));
    use std::sync::atomic::AtomicUsize;
    fn wait_for_probe(f: &mut RelayFixture, probes: &AtomicUsize, n: usize) {
        for _ in 0..2000 {
            f.lobby.poll();
            if probes.load(Ordering::SeqCst) == n {
                return;
            }
            // wall-clock: poll backoff for disconnect and reprobe
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("periodic probe {n} timed out");
    }
    let probes = Arc::new(AtomicUsize::new(0));
    let count = probes.clone();
    let route = enabled.clone();
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| {
            if body.get("credential").is_none() {
                count.fetch_add(1, Ordering::SeqCst);
            }
            let shared = route.load(Ordering::SeqCst);
            async move {
                if shared {
                    Json(account_reply(0)).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    // Only the admission clock advances. Axum and the HTTPS relay run on
    // their original workers so the endpoint still answers real requests.
    tokio::task::block_in_place(|| {
        tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap().block_on(async {
            let mut player=f.join(1,false);
            enabled.store(true,Ordering::SeqCst);
            tokio::time::advance(Duration::from_secs(301)).await;
            let mut friend=f.join(2,false);
            let request=serde_json::to_vec(&legacy::Action::Request("2".into())).unwrap();
            exchange(&mut f.lobby,&mut *player,Some(&request));
            assert!(matches!(&f.action(&mut *friend,Action::Refresh)[..],[Update::Social(s)] if s.requests==["1"]));
            drop((player,friend));
            wait_for_probe(&mut f,&probes,2);
            let mut player=f.join(3,true);
            assert!(matches!(&f.action(&mut *player,Action::Refresh)[..],[Update::Social(_)]));
            enabled.store(false,Ordering::SeqCst);
            tokio::time::advance(Duration::from_secs(301)).await;
            let friend=f.join(4,true);
            assert!(matches!(&f.action(&mut *player,Action::Refresh)[..],[Update::Error(_),_]));
            drop((player,friend));
            wait_for_probe(&mut f,&probes,3);
            let _player=f.join(5,false);
        });
    });
}

fn large_listing() -> Action {
    Action::Host(amper_net::lobby::Listing {
        name: "x".repeat(3000),
        mode: String::new(),
        region: String::new(),
        protocol: 1,
        slots: 4,
        filled: 1,
    })
}

fn next_control(f: &mut RelayFixture, socket: &mut dyn Transport) -> Vec<Vec<u8>> {
    for _ in 0..2000 {
        f.lobby.poll();
        let mut frames = Vec::new();
        socket.poll(&mut |event| match event {
            Received::Frame(Channel::Control, data) => frames.push(data.to_vec()),
            Received::Closed(c) => panic!("unexpected close {c:?}"),
            _ => {}
        });
        if !frames.is_empty() {
            return frames;
        }
        // wall-clock: poll backoff for loopback transport
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("control reply timed out")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queued_refresh_uses_session_after_chunked_accept() {
    use amper_lobby::authenticated::{MORE, NEXT};
    use amper_net::lobby::{Change, SocialReply, SocialRequest};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let calls = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let expected = Arc::new(std::sync::OnceLock::<String>::new());
    let ticket = expected.clone();
    let observed = calls.clone();
    let gate = release.clone();
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| {
            let ticket = ticket.clone();
            let calls = observed.clone();
            let gate = gate.clone();
            async move {
                let Some(credential) = body.get("credential") else {
                    return Json(account_reply(0));
                };
                let change: Change = serde_json::from_value(body["change"].clone()).unwrap();
                if change == Change::Remove(1) {
                    return Json(account_reply(0));
                }
                match calls.fetch_add(1, SeqCst) {
                    0 => {
                        assert_eq!(change, Change::Accept(3));
                        assert_eq!(credential.as_str(), Some(ticket.get().unwrap().as_str()));
                        let old = account_reply(2);
                        tokio::time::timeout(Duration::from_secs(8), gate.notified())
                            .await
                            .unwrap();
                        Json(old)
                    }
                    1 => {
                        assert_eq!(change, Change::Refresh);
                        assert_eq!(credential, "session");
                        Json(account_reply(0))
                    }
                    _ => panic!("unexpected account request"),
                }
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    let mut a = f.join(1, true);
    expected.set(f.last_ticket.clone()).unwrap();
    let mut b = f.join(2, true);
    let mut c = f.join(3, true);
    f.action(&mut *c, Action::CreateParty);
    f.action(&mut *c, Action::Advertise(true));
    f.action(&mut *a, large_listing());
    f.action(&mut *b, large_listing());
    for change in [Change::Accept(3), Change::Refresh] {
        let request = serde_json::to_vec(&SocialRequest::FriendsV1(change)).unwrap();
        a.send_frame(Channel::Control, &request).unwrap();
    }
    a.send_frame(Channel::Control, br#"{"Browse":1}"#).unwrap();
    assert!(next_control(&mut f, &mut *a)[0].starts_with(&MORE));
    social(&mut f.lobby, &mut *b, Change::Remove(1));
    f.action(&mut *b, Action::CreateParty);
    f.action(&mut *b, Action::Advertise(true));
    // Exercise the order where Browse drains first. The full-queue test
    // below witnesses the opposite order through the recipient's inbox.
    a.send_frame(Channel::Control, &NEXT).unwrap();
    let mut frames = next_control(&mut f, &mut *a);
    assert_eq!(frames.len(), 1);
    release.notify_one();
    for _ in 0..2 {
        frames.extend(next_control(&mut f, &mut *a));
        if frames.len() >= 3 {
            break;
        }
    }
    assert_eq!(frames.len(), 3);
    assert!(!frames[0].starts_with(&MORE));
    for (frame, count) in frames[1..].iter().zip([2, 0]) {
        let SocialReply::FriendsV1(list, state) = serde_json::from_slice(frame).unwrap() else {
            panic!("account request failed")
        };
        assert_eq!(list.contacts.len(), count);
        if count == 2 {
            assert!(state.friends[1].advertised_party.is_some());
            assert!(list.contacts[0].game.is_none());
            assert!(!state.friends[0].online && state.friends[0].advertised_party.is_none());
        }
    }
    assert_eq!(calls.load(SeqCst), 2);
}

// Hold the first account call until Browse has started. Observing the
// invitation on the second socket proves the reply is held before NEXT.
async fn held_invite(queued: usize) -> (RelayFixture, Box<dyn Transport>, Box<dyn Transport>) {
    use amper_lobby::authenticated::MORE;
    use amper_net::lobby::{Change, SocialRequest};
    let release = Arc::new(tokio::sync::Notify::new());
    let gate = release.clone();
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let app = Router::new().route(
        "/v1/friends",
        post(move |Json(body): Json<serde_json::Value>| {
            let gate = gate.clone();
            let first = first.clone();
            async move {
                if body.get("credential").is_none() {
                    return Json(account_reply(0));
                }
                if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::timeout(Duration::from_secs(8), gate.notified())
                        .await
                        .unwrap();
                }
                let mut result = account_reply(2);
                if let Change::Accept(id) = serde_json::from_value(body["change"].clone()).unwrap()
                {
                    assert_eq!(body["credential"], "session");
                    result.list.code = id.to_string();
                }
                Json(result)
            }
        }),
    );
    let mut f = RelayFixture::new(app).await;
    let mut a = f.join(2, true);
    let mut b = f.join(3, true);
    f.action(&mut *a, large_listing());
    f.action(&mut *b, large_listing());
    f.action(&mut *a, Action::CreateParty);
    f.action(&mut *b, Action::CreateParty);
    f.action(&mut *b, Action::Advertise(true));
    a.send_frame(Channel::Control, br#"{"Invite":"3"}"#)
        .unwrap();
    for id in 1..=queued {
        let bytes =
            serde_json::to_vec(&SocialRequest::FriendsV1(Change::Accept(id as i64))).unwrap();
        a.send_frame(Channel::Control, &bytes).unwrap();
    }
    a.send_frame(Channel::Control, br#"{"Browse":1}"#).unwrap();
    assert!(next_control(&mut f, &mut *a)[0].starts_with(&MORE));
    release.notify_one();
    for _ in 0..32 {
        if matches!(f.action(&mut *b,Action::Refresh).last(),Some(Update::Social(s)) if !s.invites.is_empty())
        {
            return (f, a, b);
        }
    }
    panic!("invite did not complete behind Browse");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_queue_drains_in_order_across_final_next() {
    use amper_lobby::authenticated::{MORE, NEXT};
    use amper_net::lobby::{Change, SocialReply, SocialRequest};
    let (mut f, mut a, mut b) = held_invite(8).await;
    f.action(&mut *b, Action::Leave);
    let last = serde_json::to_vec(&SocialRequest::FriendsV1(Change::Accept(9))).unwrap();
    a.send_frame(Channel::Control, &NEXT).unwrap();
    a.send_frame(Channel::Control, &last).unwrap();
    let mut frames = Vec::new();
    for _ in 0..11 {
        frames.extend(next_control(&mut f, &mut *a));
        if frames.len() >= 11 {
            break;
        }
    }
    assert_eq!(frames.len(), 11);
    assert!(!frames[0].starts_with(&MORE));
    let held: Vec<Update> = serde_json::from_slice(&frames[1]).unwrap();
    assert!(matches!(&held[..],[Update::Social(s)] if s.friends[1].advertised_party.is_some()));
    for (id, frame) in (1..=9).zip(&frames[2..]) {
        let SocialReply::FriendsV1(list, _) = serde_json::from_slice(frame).unwrap() else {
            panic!("queued action failed")
        };
        assert_eq!(list.code, id.to_string());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_drops_held_invite_reply() {
    let (mut f, a, mut b) = held_invite(0).await;
    drop(a);
    let mut rejoined = f.rejoin(2);
    assert!(
        matches!(&f.action(&mut *rejoined,Action::Refresh)[..],[Update::Social(s)] if s.party.is_none())
    );
    assert!(
        matches!(&f.action(&mut *b,Action::Refresh)[..],[Update::Social(s)] if s.invites.is_empty())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deferred_action_boundaries() {
    use amper_lobby::authenticated::{MORE, NEXT};
    let app = Router::new().route("/v1/friends", post(|| async { Json(account_reply(0)) }));
    let mut f = RelayFixture::new(app).await;
    let mut a = f.join(1, true);
    let mut b = f.join(2, true);
    f.action(&mut *a, large_listing());
    f.action(&mut *b, large_listing());
    let browse = br#"{"Browse":1}"#;
    for case in 0..4 {
        let mut player = f.join(case + 3, true);
        player.send_frame(Channel::Control, browse).unwrap();
        assert!(next_control(&mut f, &mut *player)[0].starts_with(&MORE));
        player.send_frame(Channel::Control, browse).unwrap();
        if case == 0 {
            player
                .send_frame(Channel::Control, br#""CreateParty""#)
                .unwrap();
            drop(player);
            let mut rejoined = f.rejoin(3);
            assert!(
                matches!(&f.action(&mut *rejoined,Action::Refresh)[..],[Update::Social(s)] if s.party.is_none())
            );
            continue;
        }
        if case == 1 {
            player
                .send_frame(Channel::Control, br#""Refresh""#)
                .unwrap();
        } else {
            for _ in 0..6 {
                player.send_frame(Channel::Control, br#""Leave""#).unwrap();
            }
            player
                .send_frame(Channel::Control, br#""CreateParty""#)
                .unwrap();
            if case == 2 {
                player.send_frame(Channel::Control, br#""Leave""#).unwrap();
            } else {
                // At exactly eight, the deferred Browse must finish before
                // even the first Leave can run.
                player.send_frame(Channel::Control, &NEXT).unwrap();
                let mut frames = next_control(&mut f, &mut *player);
                assert!(!frames[0].starts_with(&MORE));
                if frames.len() == 1 {
                    frames.extend(next_control(&mut f, &mut *player));
                }
                assert!(frames[1].starts_with(&MORE));
                assert_eq!(frames.len(), 2);
                player.send_frame(Channel::Control, &NEXT).unwrap();
                let mut frames = Vec::new();
                for _ in 0..8 {
                    frames.extend(next_control(&mut f, &mut *player));
                    if frames.len() >= 8 {
                        break;
                    }
                }
                assert_eq!(frames.len(), 8);
                assert!(
                    matches!(&serde_json::from_slice::<Vec<Update>>(&frames[7]).unwrap()[..],[Update::Social(s)] if s.party.is_some())
                );
                continue;
            }
        }
        let mut closed = None;
        for _ in 0..2000 {
            f.lobby.poll();
            player.poll(&mut |event| {
                if let Received::Closed(c) = event {
                    closed = Some(c.code)
                }
            });
            if closed.is_some() {
                break;
            }
            // wall-clock: poll backoff for peer refusal
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            closed,
            Some(close_code::REFUSED),
            "case {case} refusal timed out"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_player_past_the_lobby_limit_is_told_it_is_full() {
    use amper_net::{
        client::{JoinError, JoinState},
        transport::CloseReason,
    };
    let mut fixture = RelayFixture::new(Router::new()).await;
    let cert_path = fixture._dir.path().join("cert.pem");
    fixture.lobby = Lobby::bind_with_limit(
        "127.0.0.1:0".parse().unwrap(),
        CertificateConfig::pem(&cert_path, fixture._dir.path().join("key.pem")),
        fixture.signer.keys(),
        "One".into(),
        None,
        1,
    )
    .unwrap();
    fixture.config = ConnectConfig::new(fixture.lobby.local_addr().to_string());
    fixture.config.cert_hash = Some(pem_cert_hash(&cert_path).unwrap());
    let _first = fixture.join(1, false);
    #[allow(clippy::disallowed_methods)]
    // wall-clock: epoch shared with the running ticket verifier
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let player = Player {
        account: 2,
        username: "User2".into(),
        guest: false,
    };
    let ticket = fixture.signer.sign(player, "One", now).unwrap();
    let mut late = Join::new(connect(&fixture.config), PROTOCOL).with_ticket(ticket);
    for _ in 0..2000 {
        fixture.lobby.poll();
        match late.poll() {
            Ok(JoinState::Closed(close)) | Err(JoinError::Closed(close)) => {
                assert!(close.is_full(), "{close:?}");
                assert_eq!(close.reason, CloseReason::Refused);
                let words = amper_net::flow::Failure::Closed(close).to_string();
                assert_eq!(words, amper_net::flow::SERVER_FULL);
                return;
            }
            Err(other) => panic!("{other:?}"),
            Ok(_) => {}
        }
        // wall-clock: poll backoff for loopback I/O
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the second player was never answered");
}
