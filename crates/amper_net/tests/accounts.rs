#![cfg(not(target_arch = "wasm32"))]
use amper_accounts::{
    Password, Request,
    server::{Accounts, Outcome, initialize},
    ticket::{Player, Signer, Verifier},
};
use amper_net::{
    client::Join,
    transport::{
        Channel, ControlPolicy, Guests, JoinProtocol, MemServer, ServerEvent, ServerTransport,
        close_code,
    },
};
use std::time::{SystemTime, UNIX_EPOCH};

#[allow(clippy::disallowed_methods)]
fn now() -> i64 {
    // wall-clock: epoch shared with the admission verifier
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}
fn signer() -> Signer {
    Signer::new("current".into(), &[42; 32]).unwrap()
}
fn join(ticket: Option<String>, guests: Guests) -> Result<Option<Player>, u16> {
    let policy = ControlPolicy::without_chat(2)
        .with_accounts(Verifier::new(signer().keys()).for_game("arena"), guests);
    let mut server = MemServer::new(policy);
    let (id, transport) = server.connect();
    let mut client = Join::new(Box::new(transport), JoinProtocol::new(1, 2, 3, 4));
    if let Some(ticket) = ticket {
        client = client.with_ticket(ticket)
    }
    for _ in 0..4 {
        let _ = client.poll();
        let mut outcome = None;
        server.poll(&mut |_, event| match event {
            ServerEvent::Frame(Channel::Control, frame) => {
                assert_eq!(frame, [1, 2]);
                outcome = Some(Ok(()))
            }
            ServerEvent::Closed(c) => outcome = Some(Err(c.code)),
            _ => {}
        });
        if let Some(result) = outcome {
            return result.map(|()| server.player(id));
        }
    }
    panic!("join timed out")
}

#[test]
fn create_sign_in_ticket_and_join() {
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    initialize(&db).unwrap();
    let mut accounts = Accounts::new().unwrap();
    let mut login = |request| {
        let Outcome::SignedIn(s) = accounts
            .handle(&mut db, [127, 0, 0, 1].into(), now(), request, None)
            .unwrap()
        else {
            panic!()
        };
        s
    };
    let username = "River".to_owned();
    let password = Password::new("twelve letter phrase".into());
    let created = login(Request::Create {
        username: username.clone(),
        password: password.clone(),
    });
    let signed = login(Request::SignIn { username, password });
    let session = login(Request::Resume {
        token: signed.token.unwrap(),
    });
    assert_eq!(created.account, session.account);
    let player = Player {
        account: session.account,
        username: session.username,
        guest: false,
    };
    let ticket = signer().sign(player.clone(), "arena", now()).unwrap();
    assert_eq!(join(Some(ticket), Guests::Refuse), Ok(Some(player)));
}
#[test]
fn invalid_tickets_never_fall_back_to_anonymous() {
    let player = Player {
        account: 1,
        username: "River".into(),
        guest: false,
    };
    let forged = Signer::new("current".into(), &[7; 32]).unwrap();
    for ticket in [
        signer().sign(player.clone(), "arena", now() - 300).unwrap(),
        signer().sign(player.clone(), "other", now()).unwrap(),
        forged.sign(player, "arena", now()).unwrap(),
        String::new(),
    ] {
        assert_eq!(
            join(Some(ticket), Guests::Allow),
            Err(close_code::UNAUTHORIZED)
        );
    }
}
#[test]
fn guest_tickets_and_legacy_joins_follow_policy() {
    let guest = Player {
        account: 5,
        username: "Guest 5".into(),
        guest: true,
    };
    let ticket = signer().sign(guest.clone(), "arena", now()).unwrap();
    assert_eq!(join(Some(ticket.clone()), Guests::Allow), Ok(Some(guest)));
    assert_eq!(join(None, Guests::Allow), Ok(None));
    for t in [None, Some(ticket)] {
        assert_eq!(join(t, Guests::Refuse), Err(close_code::UNAUTHORIZED))
    }
}
#[test]
fn rotation_accepts_both_keys_until_retirement() {
    let old = Signer::new("old".into(), &[6; 32]).unwrap();
    let mut keys = old.keys();
    keys.extend(signer().keys());
    let verifier = Verifier::new(keys);
    let p = Player {
        account: 7,
        username: "River".into(),
        guest: false,
    };
    let ticket = old.sign(p.clone(), "arena", 10).unwrap();
    assert_eq!(verifier.verify(&ticket, "arena", 309), Ok(p.clone()));
    assert_eq!(
        verifier.verify(&signer().sign(p.clone(), "arena", 10).unwrap(), "arena", 10),
        Ok(p)
    );
    assert!(
        Verifier::new(signer().keys())
            .verify(&ticket, "arena", 11)
            .is_err()
    );
}
