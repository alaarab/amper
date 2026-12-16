use super::*;
use crate::{friends::*, ticket::Verifier};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};

/// Account service storage boundary. Verify the caller before touching relationships.
pub trait FriendStore {
    /// Apply one authenticated change and return a consistent snapshot.
    fn friends(&mut self, verifier: &Verifier, query: Query, now: i64) -> Result<Reply, Error>;
}

/// Bind the social use of a newly signed play ticket to its login.
/// Deleting the login revokes both unclaimed tickets and active social sessions.
pub fn grant(
    db: &Connection,
    login: &Token,
    ticket: &str,
    game: &str,
    now: i64,
) -> Result<(), Error> {
    let tx = db.unchecked_transaction()?;
    tx.execute("DELETE FROM friend_sessions WHERE expires<=?", [now])?;
    tx.execute(
        "INSERT INTO friend_sessions(digest,account,game,expires,login)
         SELECT ?1,account,?2,min(expires,?3),digest FROM password_sessions WHERE digest=?4",
        params![
            &Sha256::digest(ticket)[..],
            game,
            now.saturating_add(300),
            digest(login)
        ],
    )?;
    tx.execute(
        "DELETE FROM friend_sessions WHERE rowid IN
         (SELECT rowid FROM friend_sessions WHERE login=? AND active=0 ORDER BY rowid DESC LIMIT -1 OFFSET 32)",
        [digest(login)]
    )?;
    tx.commit()?;
    Ok(())
}

impl FriendStore for Connection {
    fn friends(&mut self, verifier: &Verifier, query: Query, now: i64) -> Result<Reply, Error> {
        let Query {
            credential,
            game,
            change,
            ..
        } = query;
        let tx = self.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (id, session) = if credential.starts_with("apt1.") {
            let player = verifier
                .verify(&credential, &game, now)
                .map_err(|_| Error::InvalidCredentials)?;
            if player.guest
                || username(&tx, player.account)?.is_none()
                || game.chars().any(char::is_control)
            {
                return Err(Error::InvalidCredentials);
            }
            let mut bytes = [0; 32];
            getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
            let session = B64.encode(bytes);
            if tx.execute(
                "UPDATE friend_sessions SET digest=?1, active=1, expires=min(?2,
                    (SELECT expires FROM password_sessions WHERE digest=friend_sessions.login))
                 WHERE digest=?3 AND account=?4 AND game=?5 AND active=0 AND expires>?6",
                params![
                    &Sha256::digest(&session)[..],
                    now.saturating_add(86_400),
                    &Sha256::digest(&credential)[..],
                    player.account,
                    game,
                    now
                ],
            )? != 1
            {
                return Err(Error::SessionExpired);
            }
            tx.execute(
                "DELETE FROM friend_sessions WHERE rowid IN
                 (SELECT rowid FROM friend_sessions WHERE account=? AND active=1 ORDER BY rowid DESC LIMIT -1 OFFSET 16)",
                [player.account]
            )?;
            tx.execute(
                "INSERT INTO friend_profiles(account,code) VALUES(?, '#' || hex(randomblob(5)))
                 ON CONFLICT(account) DO NOTHING",
                [player.account],
            )?;
            (player.account, session)
        } else {
            let id = tx
                .query_row(
                    "SELECT account FROM friend_sessions WHERE digest=? AND game=? AND expires>? AND active=1",
                    params![&Sha256::digest(&credential)[..], game, now],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
                .ok_or(Error::SessionExpired)?;
            (id, credential)
        };
        tx.execute(
            "UPDATE friend_sessions SET seen=?1 WHERE digest=?2 AND (seen IS NULL OR seen<?1)",
            params![now, &Sha256::digest(&session)[..]],
        )?;
        let changed = apply(&tx, id, change, now)?;
        let code = tx.query_row(
            "SELECT code FROM friend_profiles WHERE account=?",
            [id],
            |r| r.get(0),
        )?;
        let current_game = tx
            .query_row(
                "SELECT game=?1 FROM friend_sessions WHERE account=?2 AND active=1
             AND seen>?3 AND expires>?4 ORDER BY rowid DESC LIMIT 1",
                params![game, id, now.saturating_sub(90), now],
                |r| r.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(false);
        let contacts = contacts(&tx, id, now)?;
        tx.commit()?;
        Ok(Reply {
            current_game,
            session,
            list: List {
                code,
                contacts,
                error: (!changed).then(|| "Friend action unavailable.".into()),
            },
        })
    }
}

fn contacts(db: &Connection, id: i64, now: i64) -> Result<Vec<Contact>, Error> {
    let mut statement = db.prepare_cached(
        "SELECT p.account, p.username, e.src, e.state,
                CASE WHEN e.state='accepted' THEN
                    (SELECT game FROM friend_sessions WHERE account=p.account AND active=1
                     AND seen>?2 AND expires>?3 ORDER BY rowid DESC LIMIT 1) END
         FROM friend_edges e
         JOIN password_accounts p ON p.account=CASE WHEN e.src=?1 THEN e.dst ELSE e.src END
         WHERE e.src=?1 OR (e.dst=?1 AND e.state!='blocked')
         ORDER BY (e.dst=?1 AND e.state='pending') DESC,e.state='blocked',p.username",
    )?;
    let rows = statement.query_map(params![id, now.saturating_sub(90), now], |r| {
        let status = match r.get::<_, String>(3)?.as_str() {
            "blocked" => Status::Blocked,
            "accepted" => Status::Friends,
            _ if r.get::<_, i64>(2)? == id => Status::Sent,
            _ => Status::Incoming,
        };
        Ok(Contact {
            account: r.get(0)?,
            name: r.get(1)?,
            status,
            game: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn request(db: &Connection, id: i64, name: &str, now: i64) -> Result<usize, Error> {
    // Charge misses too. Commit the budget even when the target is unavailable.
    let allowed = db.execute(
        "UPDATE friend_profiles SET
            attempts=CASE WHEN window<=?2 THEN 1 ELSE attempts+1 END,
            window=CASE WHEN window<=?2 THEN ?3 ELSE window END
         WHERE account=?1 AND (window<=?2 OR attempts<10)",
        params![id, now.saturating_sub(60), now],
    )?;
    if allowed == 0 {
        return Err(Error::RateLimited);
    }
    if name.len() > 64 {
        return Ok(0);
    }
    Ok(db.execute(
        "INSERT INTO friend_edges SELECT ?1,other,'pending' FROM
            (SELECT account AS other FROM password_accounts WHERE username=?2
             UNION SELECT account FROM friend_profiles WHERE code=?2)
         WHERE other<>?1
           AND (SELECT count(*) FROM friend_edges WHERE src=?1 OR (dst=?1 AND state!='blocked'))<500
           AND (SELECT count(*) FROM friend_edges WHERE src=other OR (dst=other AND state!='blocked'))<500
           AND (SELECT count(*) FROM friend_edges WHERE dst=other AND state='pending')<100
           AND NOT EXISTS (
             SELECT 1 FROM friend_edges WHERE (src=?1 AND dst=other) OR (dst=?1 AND src=other)
         )",
        params![id, name.trim()],
    )?)
}

fn apply(db: &Connection, id: i64, change: Change, now: i64) -> Result<bool, Error> {
    let count = match change {
        Change::Refresh => return Ok(true),
        Change::Request(name) => request(db, id, &name, now)?,
        Change::Accept(other) => db.execute(
            "UPDATE friend_edges SET state='accepted' WHERE src=? AND dst=? AND state='pending'",
            [other, id],
        )?,
        Change::Decline(other) => db.execute(
            "DELETE FROM friend_edges WHERE src=? AND dst=? AND state='pending'",
            [other, id],
        )?,
        Change::Cancel(other) => db.execute(
            "DELETE FROM friend_edges WHERE src=? AND dst=? AND state='pending'",
            [id, other],
        )?,
        Change::Remove(other) => db.execute(
            "DELETE FROM friend_edges WHERE state='accepted' AND
             ((src=?1 AND dst=?2) OR (src=?2 AND dst=?1))",
            [id, other],
        )?,
        Change::Block(other) => {
            let removed = db.execute(
                "DELETE FROM friend_edges WHERE ((src=?1 AND dst=?2) OR (src=?2 AND dst=?1))
                 AND state!='blocked'",
                [id, other],
            )?;
            if removed == 0 && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM friend_known WHERE viewer=?1 AND contact=?2)
                 AND (SELECT count(*) FROM friend_edges WHERE src=?1 OR (dst=?1 AND state!='blocked'))<500",
                [id,other],|r|r.get::<_,bool>(0)
            )? {return Ok(false)}
            db.execute(
                "INSERT OR IGNORE INTO friend_edges VALUES(?,?,'blocked')",
                [id, other],
            )?
        }
        Change::Unblock(other) => db.execute(
            "DELETE FROM friend_edges WHERE src=? AND dst=? AND state='blocked'",
            [id, other],
        )?,
    };
    Ok(count > 0)
}

#[test]
fn durable_graph() {
    use crate::ticket::{Player, Signer};
    use Change::*;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("accounts.db");
    let mut db = Connection::open(&path).unwrap();
    initialize(&db).unwrap();
    db.execute_batch("INSERT INTO accounts VALUES(1,''),(2,''),(3,''); INSERT INTO password_accounts VALUES(1,'River',''),(2,'Lake',''),(3,'Sea','');").unwrap();
    let signer = Signer::new("key".into(), &[7; 32]).unwrap();
    let v = Verifier::new(signer.keys());
    let logins = [
        issue(&db, 100, 1).unwrap(),
        issue(&db, 100, 2).unwrap(),
        issue(&db, 100, 3).unwrap(),
    ];
    let run = |db: &mut Connection, id, change, now| {
        let game = if id == 1 { "One" } else { "Two" };
        let credential = signer
            .sign(
                Player {
                    account: id,
                    username: String::new(),
                    guest: false,
                },
                game,
                now,
            )
            .unwrap();
        grant(db, &logins[(id - 1) as usize], &credential, game, now).unwrap();
        db.friends(
            &v,
            Query {
                relay_key: String::new(),
                game: game.into(),
                credential,
                change,
            },
            now,
        )
        .map(|r| r.list)
    };
    let go = |db: &mut Connection, id, change| run(db, id, change, 100).unwrap();
    let code = go(&mut db, 2, Refresh).code;
    assert!(go(&mut db, 1, Request("Lak".into())).error.is_some());
    assert_eq!(
        go(&mut db, 1, Request(code)).contacts[0].status,
        Status::Sent
    );
    for change in [Accept(1), Decline(1), Cancel(2)] {
        assert!(go(&mut db, 3, change).error.is_some());
    }
    // A deferred transaction could read and reject a nonexistent credential
    // here. BEGIN IMMEDIATE must contend before even that first read.
    let mut other = Connection::open(&path).unwrap();
    other.busy_timeout(std::time::Duration::ZERO).unwrap();
    let query = || Query {
        game: "Two".into(),
        relay_key: String::new(),
        credential: "missing".into(),
        change: Accept(1),
    };
    let locked = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(matches!(
        other.friends(&v, query(), 100),
        Err(Error::Unavailable)
    ));
    locked.rollback().unwrap();
    assert!(matches!(
        other.friends(&v, query(), 100),
        Err(Error::SessionExpired)
    ));
    assert_eq!(
        go(&mut other, 2, Refresh).contacts[0].status,
        Status::Incoming
    );
    drop(other);
    assert_eq!(go(&mut db, 2, Refresh).contacts[0].status, Status::Incoming);
    assert!(go(&mut db, 2, Decline(1)).contacts.is_empty());
    go(&mut db, 1, Request("lake".into()));
    assert_eq!(
        go(&mut db, 2, Accept(1)).contacts[0].game.as_deref(),
        Some("One")
    );
    drop(db);
    let mut db = Connection::open(&path).unwrap();
    initialize(&db).unwrap();
    assert_eq!(
        go(&mut db, 1, Refresh).contacts[0].game.as_deref(),
        Some("Two")
    );
    assert!(
        run(&mut db, 1, Refresh, 191).unwrap().contacts[0]
            .game
            .is_none()
    );
    assert!(go(&mut db, 1, Cancel(2)).error.is_some());
    assert!(go(&mut db, 1, Remove(2)).contacts.is_empty());
    assert_eq!(go(&mut db, 2, Block(1)).contacts[0].status, Status::Blocked);
    assert!(go(&mut db, 2, Unblock(1)).contacts.is_empty());
    go(&mut db, 1, Request("Lake".into()));
    go(&mut db, 2, Accept(1));
    db.execute_batch(
        "CREATE TRIGGER fail_block BEFORE INSERT ON friend_edges
        WHEN NEW.state='blocked' BEGIN SELECT RAISE(ABORT,'interrupted block'); END;",
    )
    .unwrap();
    assert!(run(&mut db, 2, Block(1), 100).is_err());
    drop(db);
    let mut db = Connection::open(&path).unwrap();
    initialize(&db).unwrap();
    assert_eq!(go(&mut db, 2, Refresh).contacts[0].status, Status::Friends);
    db.execute_batch("DROP TRIGGER fail_block").unwrap();
    assert!(go(&mut db, 2, Block(1)).contacts[0].game.is_none());
    assert!(go(&mut db, 1, Refresh).contacts.is_empty());
    for _ in 0..6 {
        assert!(go(&mut db, 1, Request("Lake".into())).error.is_some());
    }
    assert!(matches!(
        run(&mut db, 1, Request("Lake".into()), 100),
        Err(Error::RateLimited)
    ));
    assert_eq!(go(&mut db, 1, Block(2)).contacts[0].status, Status::Blocked);
    assert!(go(&mut db, 2, Unblock(1)).contacts.is_empty());
    assert_eq!(go(&mut db, 1, Refresh).contacts[0].status, Status::Blocked);
    assert!(go(&mut db, 1, Unblock(2)).contacts.is_empty());
    assert!(
        run(&mut db, 1, Request("Lake".into()), 200)
            .unwrap()
            .error
            .is_none()
    );
}

#[test]
fn upgrade_keeps_logins_and_rolls_back_failed_grants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../../tests/fixtures/accounts-0.3.1.sql"))
        .unwrap();
    db.execute_batch(
        "INSERT INTO accounts VALUES(1,'old'),(2,'old');
        INSERT INTO password_accounts VALUES(1,'Lake','old hash');",
    )
    .unwrap();
    let login = issue(&db, 100, 1).unwrap();
    let guest = Token::from_bytes([1; 32]);
    db.execute(
        "INSERT INTO guest_sessions VALUES(?,2,500)",
        [digest(&guest)],
    )
    .unwrap();
    drop(db);
    let db = Connection::open(path).unwrap();
    initialize(&db).unwrap();
    assert_eq!(session(&db, 101, &login).unwrap().username, "Lake");
    assert_eq!(session(&db, 101, &guest).unwrap().account, 2);
    grant(&db, &login, "first", "One", 100).unwrap();
    // A successful grant prunes the oldest unclaimed ticket.
    for n in 0..32 {
        grant(&db, &login, &format!("other{n}"), "One", 200).unwrap();
    }
    // A later insert failure must roll back cleanup of this expired grant.
    db.execute(
        "UPDATE friend_sessions SET expires=190 WHERE digest=?",
        [&Sha256::digest("other0")[..]],
    )
    .unwrap();
    let before = |db: &Connection| {
        db.query_row("SELECT count(*) FROM friend_sessions", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
    };
    assert_eq!(before(&db), 32);
    db.execute_batch(
        "CREATE TRIGGER fail_grant AFTER INSERT ON friend_sessions
                      BEGIN SELECT RAISE(ABORT,'interrupted grant'); END;",
    )
    .unwrap();
    assert!(grant(&db, &login, "new", "One", 201).is_err());
    assert_eq!(before(&db), 32);
}

#[test]
fn relationship_and_inbox_boundaries() {
    let db = Connection::open_in_memory().unwrap();
    initialize(&db).unwrap();
    db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<605)
        INSERT INTO accounts SELECT n,'' FROM ids;
        INSERT INTO password_accounts SELECT id,'Name'||id,'' FROM accounts;
        INSERT INTO friend_profiles(account,code) SELECT id,'#'||id FROM accounts;
        INSERT INTO friend_edges SELECT 1,id,'accepted' FROM accounts WHERE id BETWEEN 2 AND 500;
        INSERT INTO friend_edges SELECT id,502,'pending' FROM accounts WHERE id BETWEEN 503 AND 601;").unwrap();
    assert_eq!(
        request(&db, 1, &format!("Name501{}", " ".repeat(58)), 100).unwrap(),
        0
    );
    assert_eq!(
        request(&db, 1, &format!("Name501{}", " ".repeat(57)), 100).unwrap(),
        1
    );
    assert_eq!(contacts(&db, 1, 100).unwrap().len(), 500);
    assert_eq!(request(&db, 1, "Name602", 100).unwrap(), 0);
    assert_eq!(request(&db, 602, "Name1", 100).unwrap(), 0);
    assert_eq!(request(&db, 602, "Name502", 100).unwrap(), 1);
    assert_eq!(contacts(&db, 502, 100).unwrap().len(), 100);
    assert_eq!(request(&db, 603, "Name502", 100).unwrap(), 0);
}

#[test]
fn interrupted_writer_preserves_friendship() {
    const CHILD: &str = "AMPER_FRIEND_INTERRUPTION_TEST";
    if let Some(path) = std::env::var_os(CHILD) {
        use crate::ticket::{Player, Signer};
        let mut db = Connection::open(path).unwrap();
        initialize(&db).unwrap();
        let signer = Signer::new("key".into(), &[7; 32]).unwrap();
        let login = issue(&db, 100, 1).unwrap();
        let credential = signer
            .sign(
                Player {
                    account: 1,
                    username: "River".into(),
                    guest: false,
                },
                "One",
                100,
            )
            .unwrap();
        grant(&db, &login, &credential, "One", 100).unwrap();
        // Stop inside the production block, after the old edge is gone and
        // before the replacement is inserted. Skip all SQLite destructors.
        db.create_scalar_function(
            "interrupt_block",
            0,
            rusqlite::functions::FunctionFlags::SQLITE_UTF8,
            |_| -> rusqlite::Result<i64> { std::process::exit(73) },
        )
        .unwrap();
        db.execute_batch("CREATE TEMP TRIGGER stop_block BEFORE INSERT ON friend_edges
            WHEN NEW.state='blocked' AND NOT EXISTS(SELECT 1 FROM friend_edges WHERE src=1 AND dst=2)
            BEGIN SELECT interrupt_block(); END;").unwrap();
        db.friends(
            &Verifier::new(signer.keys()),
            Query {
                credential,
                game: "One".into(),
                relay_key: String::new(),
                change: Change::Block(2),
            },
            100,
        )
        .unwrap();
        panic!("production block missed the interruption trigger");
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("interrupt.db");
    let db = Connection::open(&path).unwrap();
    initialize(&db).unwrap();
    db.execute_batch("INSERT INTO accounts VALUES(1,''),(2,''); INSERT INTO password_accounts VALUES(1,'River',''),(2,'Lake',''); INSERT INTO friend_edges VALUES(1,2,'accepted');").unwrap();
    drop(db);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "server::friends::interrupted_writer_preserves_friendship",
        ])
        .env(CHILD, &path)
        .spawn()
        .unwrap();
    for _ in 0..500 {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(73));
            let db = Connection::open(path).unwrap();
            initialize(&db).unwrap();
            let state: String = db
                .query_row(
                    "SELECT state FROM friend_edges WHERE src=1 AND dst=2",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(state, "accepted");
            return;
        }
        // wall-clock: bounded subprocess deadline for SQLite crash recovery
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("SQLite interruption subprocess timed out");
}
