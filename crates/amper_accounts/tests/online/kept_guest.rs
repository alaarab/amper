//! A guest's session is the only way back to its progress, so nothing may replace it by accident.
use super::*;
use amper_accounts::{
    Password,
    client::{AccountService, Error as ClientError},
    screens::Action,
};
use std::sync::atomic::{AtomicBool, Ordering};

struct Online {
    origin: String,
    pem: Vec<u8>,
    dir: tempfile::TempDir,
    offline: Arc<AtomicBool>,
}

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
        let app =
            router(db, signer, keys, LobbyKeys::new())
                .unwrap()
                .layer(axum::middleware::from_fn(
                    move |request: axum::extract::Request, next: axum::middleware::Next| {
                        let offline = gate.load(Ordering::Relaxed);
                        async move {
                            if offline {
                                StatusCode::BAD_GATEWAY.into_response()
                            } else {
                                next.run(request).await
                            }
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
        }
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
