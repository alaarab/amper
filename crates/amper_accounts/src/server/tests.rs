use super::*;

const OLD: &str = "the original passphrase";
const NEW: &str = "the replacement passphrase";
const NOW: i64 = 1_000_000;

fn password(value: &str) -> Password {
    Password::new(value.into())
}

fn create(name: &str, value: &str) -> Request {
    Request::Create {
        username: name.into(),
        password: password(value),
    }
}

fn login(name: &str, value: &str) -> Request {
    Request::SignIn {
        username: name.into(),
        password: password(value),
    }
}

fn ip(n: u8) -> IpAddr {
    IpAddr::from([192, 0, 2, n])
}

fn signed(result: Result<Outcome, Error>) -> SignedIn {
    let Outcome::SignedIn(session) = result.unwrap() else {
        panic!("expected sign-in")
    };
    session
}

#[test]
fn claiming_guest_preserves_progress_and_the_hash_and_session_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("progress.db");
    let mut db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY AUTOINCREMENT, created TEXT NOT NULL, xp INTEGER NOT NULL DEFAULT 0);
         INSERT INTO accounts (id, created, xp) VALUES (23, '2026-10-01', 1234);",
    ).unwrap();
    initialize(&db).unwrap();
    let mut service = Accounts::new().unwrap();
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW, create("Fern", "short"), Some(23)),
        Err(Error::WeakPassword)
    ));
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW, create("A d m 1 n", OLD), Some(23)),
        Err(Error::Name(_))
    ));
    let created = signed(service.handle(
        &mut db,
        ip(1),
        NOW,
        create("  River  Stone ", OLD),
        Some(23),
    ));
    assert_eq!(created.account, 23);
    assert_eq!(created.username, "River Stone");
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW, create("Second Name", OLD), Some(23)),
        Err(Error::AlreadyClaimed)
    ));
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW, create("rIVER sTONE", OLD), None),
        Err(Error::NameTaken)
    ));
    let hash: String = db
        .query_row("SELECT password_hash FROM password_accounts", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!hash.contains(OLD));
    let token = created.token.unwrap();
    let stored: Vec<u8> = db
        .query_row("SELECT digest FROM password_sessions", [], |r| r.get(0))
        .unwrap();
    assert_ne!(stored, token.as_bytes());
    drop(db);

    let mut db = Connection::open(path).unwrap();
    initialize(&db).unwrap();
    let mut service = Accounts::new().unwrap();
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW + 1, login("River Stone", NEW), None),
        Err(Error::InvalidCredentials)
    ));
    assert_eq!(
        signed(service.handle(&mut db, ip(1), NOW + 1, login("river stone", OLD), None)).account,
        23
    );
    let xp: i64 = db
        .query_row("SELECT xp FROM accounts WHERE id=23", [], |r| r.get(0))
        .unwrap();
    assert_eq!(xp, 1234);
    for second in NOW + 2..NOW + 4 {
        let resumed = signed(service.handle(
            &mut db,
            ip(1),
            second,
            Request::Resume {
                token: token.clone(),
            },
            None,
        ));
        assert_eq!(resumed.username, "River Stone");
        assert_eq!(resumed.token, None);
    }
    assert!(matches!(
        service.handle(
            &mut db,
            ip(1),
            NOW + SESSION_SECONDS,
            Request::Resume { token },
            None
        ),
        Err(Error::SessionExpired)
    ));
}

#[test]
fn password_change_rotates_tokens_and_sign_out_revokes_the_current_one() {
    let mut db = Connection::open_in_memory().unwrap();
    initialize(&db).unwrap();
    let mut service = Accounts::new().unwrap();
    let old = signed(service.handle(&mut db, ip(1), NOW, create("Thistle", OLD), None))
        .token
        .unwrap();
    let other = signed(service.handle(&mut db, ip(1), NOW, login("Thistle", OLD), None))
        .token
        .unwrap();
    let change = |current| Request::ChangePassword {
        token: old.clone(),
        current: password(current),
        replacement: password(NEW),
    };
    assert!(matches!(
        service.handle(&mut db, ip(1), NOW, change("bad password"), None),
        Err(Error::InvalidCredentials)
    ));
    let replacement = signed(service.handle(&mut db, ip(1), NOW, change(OLD), None))
        .token
        .unwrap();
    for token in [old, other] {
        assert!(matches!(
            service.handle(&mut db, ip(1), NOW, Request::Resume { token }, None),
            Err(Error::SessionExpired)
        ));
    }
    assert!(matches!(
        service.handle(&mut db, ip(2), NOW, login("Thistle", OLD), None),
        Err(Error::InvalidCredentials)
    ));
    signed(service.handle(&mut db, ip(2), NOW, login("Thistle", NEW), None));
    assert!(matches!(
        service.handle(
            &mut db,
            ip(2),
            NOW,
            Request::SignOut {
                token: replacement.clone()
            },
            None
        ),
        Ok(Outcome::SignedOut)
    ));
    assert!(matches!(
        service.handle(
            &mut db,
            ip(2),
            NOW,
            Request::Resume { token: replacement },
            None
        ),
        Err(Error::SessionExpired)
    ));
}

#[test]
fn failures_lock_the_canonical_username_and_source_independently() {
    let mut db = Connection::open_in_memory().unwrap();
    initialize(&db).unwrap();
    let mut service = Accounts::new().unwrap();
    signed(service.handle(&mut db, ip(1), NOW, create("Fern", OLD), None));
    for (i, name) in ["FERN", "Fern", "fern", "  fern"].into_iter().enumerate() {
        assert!(matches!(
            service.handle(&mut db, ip(1 + i as u8), NOW + 10, login(name, NEW), None),
            Err(Error::InvalidCredentials)
        ));
    }
    assert!(matches!(
        service.handle(&mut db, ip(9), NOW + 24, login("Fern", OLD), None),
        Err(Error::RateLimited)
    ));
    signed(service.handle(&mut db, ip(9), NOW + 25, login("Fern", OLD), None));
    for name in [
        "missing one",
        "missing two",
        "missing three",
        "missing four",
    ] {
        assert!(matches!(
            service.handle(&mut db, ip(10), NOW + 100, login(name, OLD), None),
            Err(Error::InvalidCredentials)
        ));
    }
    let mapped: IpAddr = "::ffff:192.0.2.10".parse().unwrap();
    assert!(matches!(
        service.handle(&mut db, mapped, NOW + 114, login("Fern", OLD), None),
        Err(Error::RateLimited)
    ));
    signed(service.handle(&mut db, mapped, NOW + 115, login("Fern", OLD), None));
}

#[test]
fn a_full_table_lets_newcomers_in_and_keeps_the_locked_out() {
    let mut gate = Gate::new(5, 3);
    for key in 0..3 {
        gate.take(key, NOW + key).unwrap();
    }
    for _ in 0..4 {
        gate.failed(&0, NOW + 3);
    }
    // 0 is oldest but locked out, so 1 makes room.
    gate.take(3, NOW + 4).unwrap();
    assert_eq!(gate.buckets.keys().copied().collect::<Vec<_>>(), [0, 2, 3]);
    assert!(matches!(gate.take(0, NOW + 5), Err(Error::RateLimited)));
    // With everyone locked out there is no room.
    for key in [2, 3] {
        for _ in 0..4 {
            gate.failed(&key, NOW + 5);
        }
    }
    assert!(matches!(gate.take(4, NOW + 6), Err(Error::RateLimited)));
}

#[test]
fn one_ipv6_network_counts_as_one_source() {
    let ip = |text: &str| network(text.parse().unwrap());
    assert_eq!(ip("2001:db8::1"), ip("2001:db8::ffff:2"));
    assert_ne!(ip("2001:db8::1"), ip("2001:db8:0:1::1"));
    assert_eq!(ip("::ffff:192.0.2.1"), ip("192.0.2.1"));
    assert_ne!(ip("192.0.2.1"), ip("192.0.2.2"));
}
