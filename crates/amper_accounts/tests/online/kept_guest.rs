//! A guest's session is the only way back to its progress, so nothing may replace it by accident.
use super::*;
use amper_accounts::{
    Password, Remembered, Token,
    client::{AccountService, Error as ClientError},
    remembered,
    screens::Action,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::oneshot;

struct Online {
    origin: String,
    pem: Vec<u8>,
    dir: tempfile::TempDir,
    offline: Arc<AtomicBool>,
    held: Held,
}

/// The next answer on a path: tells when the service has it ready, then waits to be let go.
type Held = Arc<Mutex<Option<(&'static str, oneshot::Sender<()>, oneshot::Receiver<()>)>>>;

impl Online {
    async fn start() -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let pem = cert.cert.pem().into_bytes();
        let key = cert.signing_key.serialize_pem().into_bytes();
        let tls = axum_server::tls_rustls::RustlsConfig::from_pem(pem.clone(), key)
            .await
            .unwrap();
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("https://{}", listener.local_addr().unwrap());
        let db = Connection::open_in_memory().unwrap();
        server::initialize(&db).unwrap();
        let signer = Signer::new("first".into(), &[3; 32]).unwrap();
        let keys = signer.keys();
        let offline = Arc::new(AtomicBool::new(false));
        let gate = offline.clone();
        let held = Held::default();
        let hold = held.clone();
        let app =
            router(db, signer, keys, LobbyKeys::new())
                .unwrap()
                .layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let offline = gate.load(Ordering::Relaxed);
                        let path = request.uri().path().to_owned();
                        let hold = hold.lock().unwrap().take_if(|hold| hold.0 == path);
                        async move {
                            if offline {
                                return StatusCode::BAD_GATEWAY.into_response();
                            }
                            let answer = next.run(request).await;
                            if let Some((_, ready, go)) = hold {
                                ready.send(()).unwrap();
                                go.await.unwrap();
                            }
                            answer
                        }
                    },
                ));
        tokio::spawn(async move {
            axum_server::from_tcp_rustls(listener, tls)
                .unwrap()
                .serve(app.into_make_service_with_connect_info::<SocketAddr>())
                .await
                .unwrap()
        });
        Self {
            origin,
            pem,
            dir: tempfile::tempdir().unwrap(),
            offline,
            held,
        }
    }

    /// Holds back the next answer on `path`.
    fn hold(&self, path: &'static str) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (ready, is_ready) = oneshot::channel();
        let (go, wait) = oneshot::channel();
        *self.held.lock().unwrap() = Some((path, ready, wait));
        (is_ready, go)
    }

    /// The session files and what is in them.
    fn files(&self) -> Vec<(std::path::PathBuf, Vec<u8>)> {
        let entries = std::fs::read_dir(self.dir.path()).unwrap();
        let mut files: Vec<_> = entries
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_none_or(|kind| kind != "lock"))
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect();
        files.sort();
        files
    }

    /// A copy of the game started now.
    fn client(&self) -> AccountService {
        AccountService::pinned(&self.origin, self.dir.path().into(), &self.pem).unwrap()
    }

    /// A copy started while the service cannot be reached, which then comes back.
    async fn client_after_an_outage(&self) -> AccountService {
        let mut client = self.client();
        self.offline.store(true, Ordering::Relaxed);
        assert!(matches!(
            Action::Resume.run(&mut client).await,
            Err(ClientError::Transport)
        ));
        self.offline.store(false, Ordering::Relaxed);
        client
    }
}

fn password() -> Password {
    Password::new("one long password".into())
}

#[tokio::test]
async fn a_guest_whose_resume_failed_plays_on_as_the_same_guest() {
    let online = Online::start().await;
    let guest = online.client().guest().await.unwrap();
    let mut client = online.client_after_an_outage().await;
    assert_eq!(
        Action::Guest.run(&mut client).await.unwrap(),
        Some(guest.clone())
    );
    assert_eq!(online.client().resume().await.unwrap(), guest);
}

#[tokio::test]
async fn a_guest_whose_resume_failed_keeps_its_account_when_it_registers() {
    let online = Online::start().await;
    let guest = online.client().guest().await.unwrap();
    let mut client = online.client_after_an_outage().await;
    let player = Action::Create("River".into(), password())
        .run(&mut client)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((player.account, player.guest), (guest.account, false));
}

#[tokio::test]
async fn a_guest_waits_on_the_device_while_someone_else_is_signed_in() {
    let online = Online::start().await;
    let mut client = online.client();
    let river = client.create("River".into(), password()).await.unwrap();
    client.sign_out().await.unwrap();
    let guest = client.guest().await.unwrap();

    let mut client = online.client_after_an_outage().await;
    let signed_in = Action::Login("River".into(), password())
        .run(&mut client)
        .await
        .unwrap();
    assert_eq!(signed_in, Some(river.clone()));
    let mut client = online.client();
    assert_eq!(client.resume().await.unwrap(), river);
    client.sign_out().await.unwrap();
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn copies_of_a_game_share_one_guest() {
    let online = Online::start().await;
    let (mut one, mut two, mut late) = (online.client(), online.client(), online.client());
    let (first, second) = tokio::join!(one.guest(), two.guest());
    let first = first.unwrap();
    assert_eq!(second.unwrap(), first);
    assert_eq!(late.guest().await.unwrap(), first);
    assert_eq!(online.client().resume().await.unwrap(), first);
}

#[tokio::test]
async fn a_copy_with_an_old_session_does_not_forget_the_current_one() {
    let online = Online::start().await;
    let mut one = online.client();
    one.guest().await.unwrap();
    let mut two = online.client();
    let claimed = one.claim("River".into(), password()).await.unwrap();
    assert!(
        matches!(two.resume().await, Err(ClientError::Refused(e)) if e.code == "SessionExpired")
    );
    assert!(!two.remembered());
    assert_eq!(online.client().resume().await.unwrap(), claimed);
}

#[tokio::test]
async fn a_disk_that_takes_no_writes_does_not_stop_a_resume() {
    let online = Online::start().await;
    let mut client = online.client();
    let guest = client.guest().await.unwrap();
    std::fs::remove_dir_all(online.dir.path()).unwrap();
    std::fs::write(online.dir.path(), "not a directory").unwrap();
    assert_eq!(client.resume().await.unwrap(), guest);
    std::fs::remove_file(online.dir.path()).unwrap();
}

#[tokio::test]
async fn a_copy_finds_the_guest_another_copy_set_aside() {
    let online = Online::start().await;
    let (mut one, mut two) = (online.client(), online.client());
    let guest = one.guest().await.unwrap();
    one.create("River".into(), password()).await.unwrap();
    assert_eq!(two.guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_guest_made_while_another_copy_signs_in_is_kept() {
    let online = Online::start().await;
    let mut one = online.client();
    one.create("River".into(), password()).await.unwrap();
    one.sign_out().await.unwrap();
    let mut two = online.client();
    let (ready, go) = online.hold("/v1/sessions");
    let (signed_in, guest) = tokio::join!(one.sign_in("River".into(), password()), async {
        ready.await.unwrap();
        let guest = two.guest().await.unwrap();
        go.send(()).unwrap();
        guest
    });
    assert!(!signed_in.unwrap().guest);
    one.sign_out().await.unwrap();
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[test]
fn copies_that_start_at_the_same_moment_share_one_guest() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let online = runtime.block_on(Online::start());
    let start = std::sync::Barrier::new(4);
    let guests: Vec<_> = std::thread::scope(|scope| {
        let copies: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    let mut copy = online.client();
                    start.wait();
                    let own = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    own.block_on(copy.guest()).unwrap()
                })
            })
            .collect();
        copies
            .into_iter()
            .map(|copy| copy.join().unwrap())
            .collect()
    });
    assert!(guests.iter().all(|guest| *guest == guests[0]), "{guests:?}");
}

#[tokio::test]
async fn an_ended_guest_does_not_replace_the_one_that_waits() {
    let online = Online::start().await;
    let mut one = online.client();
    one.guest().await.unwrap();
    let mut two = online.client();
    two.sign_out().await.unwrap();
    let guest = two.guest().await.unwrap();
    two.create("River".into(), password()).await.unwrap();
    one.sign_in("River".into(), password()).await.unwrap();
    one.sign_out().await.unwrap();
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_damaged_session_file_is_moved_and_an_unreadable_one_left_alone() {
    let online = Online::start().await;
    online.client().guest().await.unwrap();
    let (current, _) = online.files().remove(0);
    std::fs::write(&current, "damaged").unwrap();
    online.client().guest().await.unwrap();
    let files = online.files();
    assert_eq!(files.len(), 2);
    assert!(files.iter().any(|(_, bytes)| bytes == b"damaged"));

    // A folder in its place stands in for a file that cannot be read.
    std::fs::remove_file(&current).unwrap();
    std::fs::create_dir(&current).unwrap();
    let mut client = online.client();
    assert!(matches!(client.guest().await, Err(ClientError::Storage)));
    let river = client.create("River".into(), password()).await.unwrap();
    assert_eq!(client.player(), Some(&river));
    assert!(current.is_dir());
}

#[tokio::test]
async fn a_password_works_without_a_disk_and_the_guest_is_kept() {
    let online = Online::start().await;
    let mut client = online.client();
    let guest = client.guest().await.unwrap();
    let away = online.dir.path().with_extension("away");
    std::fs::rename(online.dir.path(), &away).unwrap();
    std::fs::write(online.dir.path(), "not a directory").unwrap();
    let river = client.create("River".into(), password()).await.unwrap();
    assert_eq!(client.player(), Some(&river));
    assert_eq!(client.resume().await.unwrap(), river);
    std::fs::remove_file(online.dir.path()).unwrap();
    std::fs::rename(&away, online.dir.path()).unwrap();
    assert_eq!(client.guest().await.unwrap(), guest);
}

#[tokio::test]
async fn an_ended_session_does_not_use_up_the_attempts_of_the_right_password() {
    let online = Online::start().await;
    let mut client = online.client();
    let river = client.create("River".into(), password()).await.unwrap();
    let ended = online.files();
    client.sign_out().await.unwrap();
    for (path, bytes) in ended {
        std::fs::write(path, bytes).unwrap();
    }
    let mut client = online.client();
    assert!(client.remembered());
    for _ in 0..3 {
        let wrong = Password::new("not the password".into());
        assert!(
            matches!(client.sign_in("River".into(), wrong).await, Err(ClientError::Refused(e)) if e.code == "InvalidCredentials")
        );
    }
    let signed_in = client.sign_in("River".into(), password()).await;
    assert_eq!(signed_in.unwrap(), river);
    client.ticket("arena").await.unwrap();
}

#[tokio::test]
async fn an_ended_session_goes_when_the_guest_is_looked_for() {
    let online = Online::start().await;
    let mut client = online.client();
    client.create("River".into(), password()).await.unwrap();
    let (current, ended) = online.files().remove(0);
    client.sign_out().await.unwrap();
    std::fs::write(&current, &ended).unwrap();
    let mut client = online.client();
    client.sign_in("River".into(), password()).await.unwrap();
    client.sign_out().await.unwrap();
    assert!(online.files().iter().any(|(_, bytes)| *bytes == ended));
    let guest = client.guest().await.unwrap();
    assert_eq!(online.files().len(), 1);
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_sign_in_is_stored_when_every_waiting_place_is_taken() {
    let online = Online::start().await;
    online
        .client()
        .create("River".into(), password())
        .await
        .unwrap();
    for n in 0..16 {
        let session = Remembered::Session(Token::from_bytes([n; 32]));
        let place = format!("{}/waiting/{n}", online.origin);
        remembered::save(online.dir.path(), &place, Some(&session)).unwrap();
    }
    let mut client = online.client();
    let lake = client.create("Lake".into(), password()).await.unwrap();
    assert_eq!(online.client().resume().await.unwrap(), lake);
}

#[tokio::test]
async fn a_guest_whose_file_is_damaged_or_gone_is_stored_again() {
    let online = Online::start().await;
    let mut client = online.client();
    let guest = client.guest().await.unwrap();
    let (current, _) = online.files().remove(0);
    std::fs::write(&current, "damaged").unwrap();
    assert_eq!(client.guest().await.unwrap(), guest);
    assert_eq!(online.client().guest().await.unwrap(), guest);
    std::fs::remove_file(&current).unwrap();
    assert_eq!(client.guest().await.unwrap(), guest);
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_guest_whose_file_is_damaged_while_the_service_answers_is_stored_again() {
    let online = Online::start().await;
    let mut client = online.client();
    let guest = client.guest().await.unwrap();
    let (current, _) = online.files().remove(0);
    let (ready, go) = online.hold("/v1/sessions/resume");
    let (again, ()) = tokio::join!(client.guest(), async {
        ready.await.unwrap();
        std::fs::write(&current, "damaged").unwrap();
        go.send(()).unwrap();
    });
    assert_eq!(again.unwrap(), guest);
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_new_guest_that_is_not_stored_is_not_played() {
    let online = Online::start().await;
    let mut client = online.client();
    let first = client.guest().await.unwrap();
    let lock = online.files().remove(0).0.with_extension("lock");
    client.sign_out().await.unwrap();
    // Without the lock nothing can be written.
    std::fs::remove_file(&lock).unwrap();
    std::fs::create_dir(&lock).unwrap();
    for _ in 0..2 {
        assert!(matches!(client.guest().await, Err(ClientError::Storage)));
        assert!(!client.remembered() && client.player().is_none());
        assert!(matches!(client.resume().await, Err(ClientError::NoSession)));
        assert!(matches!(
            client.ticket("arena").await,
            Err(ClientError::NoSession)
        ));
    }
    std::fs::remove_dir(&lock).unwrap();
    // The service has to know the guest still.
    online.offline.store(true, Ordering::Relaxed);
    assert!(matches!(client.guest().await, Err(ClientError::Transport)));
    online.offline.store(false, Ordering::Relaxed);
    let guest = client.guest().await.unwrap();
    // The service made one guest for all three calls.
    assert_eq!(guest.account, first.account + 1);
    assert_eq!(online.client().guest().await.unwrap(), guest);
}

#[tokio::test]
async fn a_guest_gives_up_while_other_copies_keep_storing_sessions() {
    let online = Online::start().await;
    // Sessions of an account and then of a guest, made on another device.
    let other = tempfile::tempdir().unwrap();
    let mut copy =
        AccountService::pinned(&online.origin, other.path().into(), &online.pem).unwrap();
    let mut sessions = Vec::new();
    for n in 0..4 {
        match n {
            0 => copy.create("River".into(), password()).await,
            3 => copy.guest().await,
            _ => copy.sign_in("River".into(), password()).await,
        }
        .unwrap();
        sessions.push(remembered::load(other.path(), &online.origin).unwrap());
    }
    let guest = copy.player().cloned().unwrap();

    let mut client = online.client();
    let (mut ready, mut go) = online.hold("/v1/guests");
    let (result, ()) = tokio::join!(client.guest(), async {
        for (n, session) in sessions.iter().enumerate() {
            ready.await.unwrap();
            remembered::save(online.dir.path(), &online.origin, Some(session)).unwrap();
            let next = if n + 1 < sessions.len() {
                online.hold("/v1/sessions/resume")
            } else {
                (oneshot::channel().1, oneshot::channel().0)
            };
            go.send(()).unwrap();
            (ready, go) = next;
        }
    });
    assert!(matches!(result, Err(ClientError::Storage)), "{result:?}");
    assert!(client.player().is_none());
    assert_eq!(client.guest().await.unwrap(), guest);
}
