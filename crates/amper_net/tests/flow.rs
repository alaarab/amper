use amper_net::{flow::*, status::Compatibility, transport::Close};

#[test]
fn every_code_has_specific_advice() {
    use Action::*;
    use amper_net::transport::close_code::*;
    let expected = [
        (NORMAL, Back),
        (REFUSED, Back),
        (PROTOCOL_ERROR, Retry),
        (SEND_QUEUE_OVERFLOW, Retry),
        (REPLACED, SignIn),
        (SHUTDOWN, Back),
        (IDLE, Retry),
        (RECEIVE_QUEUE_OVERFLOW, Retry),
        (INCOMPATIBLE, Update),
        (ROOM_FAILED, Back),
        (FULL, Retry),
    ];
    let mut sentences = std::collections::BTreeSet::new();
    for (code, action) in expected {
        let (sentence, actual) = Failure::Closed(Close::from_code(code)).advice();
        assert!(sentence.ends_with('.') && sentences.insert(sentence));
        assert_eq!(actual, action);
    }
    for code in 0..=u16::MAX {
        if !expected.iter().any(|&(n, _)| n == code) {
            assert_eq!(
                Failure::Closed(Close::from_code(code)).advice(),
                ("You lost the connection.", Retry)
            );
        }
    }
    for verdict in [
        Compatibility::Compatible,
        Compatibility::UpdateAvailable,
        Compatibility::Incompatible,
    ] {
        let (sentence, action) = Failure::Version(verdict).advice();
        assert!(sentence.ends_with('.'));
        assert_eq!(
            compatibility(verdict).is_none(),
            verdict == Compatibility::Compatible
        );
        assert_eq!(
            action,
            if verdict == Compatibility::Compatible {
                Continue
            } else {
                Update
            }
        );
    }
    assert!(Close::from_code(8).is_incompatible());
    assert_eq!(Close::from_code(8).reason, Close::from_code(1).reason);
}

#[test]
fn invites_and_recovery() {
    let c = Code::query("?lang=en&join=abc234").unwrap();
    assert_eq!(c.text(), "ABC234");
    for bad in ["O", "0", "1", "I", "L", "a2", "é"] {
        assert!(Code::parse(&format!("ABCDE{bad}")).is_none());
    }
    for id in 0..1000 {
        let code = Code::from_id(id).unwrap();
        assert_eq!(Code::parse(code.text()), Some(code));
    }
}

#[test]
fn startup_invite_survives_auth_once() {
    let code = Code::query("?join=K7M2Q9").unwrap();
    let mut flow = Flow::with_invite(Some(code));
    assert!(flow.send(Event::SignIn));
    assert!(flow.send(Event::Accepted(party())));
    assert_eq!(flow.state(), &State::Joining(code));
    let success = Failure::Version(Compatibility::Compatible);
    assert_eq!(success.advice().1, Action::Continue);
    assert!(!flow.send(Event::Fail(success)));
    for event in [Event::SignOut, Event::Guest, Event::Accepted(party())] {
        assert!(flow.send(event));
    }
    assert_eq!(flow.state(), &State::Hub);
}

#[test]
fn short_fallback_only() {
    for text in ["Q2AB", "PK872", "ZK78QA"] {
        assert_eq!(Code::parse(text).unwrap().text(), text);
        assert_eq!(Code::query(&format!("?join={text}")), Code::parse(text));
    }
    for text in ["ABC", "ABCDEFG", "O234", "L234", "I234", "1234", "0234"] {
        assert!(Code::parse(text).is_none());
    }
}

use std::time::Duration;
fn party() -> Party {
    Party {
        leader: 7,
        members: vec![
            Member {
                id: 7,
                name: "Luz".into(),
            },
            Member {
                id: 9,
                name: "Kai".into(),
            },
        ],
    }
}
fn hub() -> Flow {
    let mut f = Flow::default();
    assert!(f.send(Event::Guest));
    assert!(f.send(Event::Accepted(party())));
    f
}

#[test]
fn queue_timeout_decline_handoff_and_reconnect() {
    let mut f = hub();
    let second = Duration::from_secs(1);
    assert!(f.send(Event::Queue));
    assert!(f.send(Event::Elapsed(second)));
    assert_eq!(f.state(), &State::Queue { elapsed: second });
    assert!(f.send(Event::Check(second)));
    assert!(f.send(Event::Elapsed(second)));
    assert!(!f.send(Event::Accept));
    assert_eq!(f.state(), &State::Hub);
    assert!(f.take_notice().unwrap().contains("Time"));
    for e in [
        Event::Queue,
        Event::Check(second),
        Event::Decline,
        Event::Queue,
        Event::Back,
    ] {
        assert!(f.send(e));
    }
    let mut updated = party();
    updated.leader = 9;
    assert!(f.send(Event::PartyChanged(updated.clone())));
    assert_eq!(f.take_notice().as_deref(), Some("Kai is now party leader."));
    assert!(f.send(Event::MatchRunning));
    assert_eq!(f.state(), &State::Reconnect);
    assert!(f.send(Event::Resume));
    assert_eq!(f.state(), &State::InMatch);
    assert!(f.send(Event::MatchEnded));
    assert_eq!(f.party(), Some(&updated));
    assert_eq!(f.state(), &State::Hub);
}

#[test]
fn loading_tracks_match_players_independently_of_party() {
    let mut f = hub();
    let l = Lobby {
        host: 7,
        countdown: None,
        slots: vec![Slot {
            team: "North".into(),
            faction: "Sun".into(),
            player: Some(party().members[0].clone()),
            ai: false,
            ready: true,
        }],
    };
    assert!(l.can_start(7));
    assert!(!l.can_start(9));
    assert!(f.send(Event::Lobby(l)));
    assert!(f.send(Event::Check(Duration::from_secs(10))));
    assert!(!f.send(Event::BeginLoad(party().members)));
    assert!(f.send(Event::Accept));
    let mut players = party().members;
    players.push(Member {
        id: 10,
        name: "Sol".into(),
    });
    assert!(f.send(Event::BeginLoad(players)));
    assert!(f.send(Event::Progress(
        10,
        Progress {
            task: "Map".into(),
            done: 4,
            total: Some(5)
        }
    )));
    assert!(!f.send(Event::Loaded(11)));
    assert!(f.send(Event::Loaded(7)));
    assert!(f.send(Event::Loaded(9)));
    let before = f.state().clone();
    assert!(matches!(&before,State::Loading(v) if v[2].progress.as_ref().unwrap().done==4));
    assert!(f.send(Event::Fail(Failure::Assets)));
    assert!(f.send(Event::Retry));
    assert_eq!(f.state(), &before);
    assert!(f.send(Event::Loaded(10)));
    assert_eq!(f.state(), &State::InMatch);
    assert!(f.send(Event::MatchEnded));
    assert_eq!(f.state(), &State::Hub);
    assert_eq!(f.party(), Some(&party()));
}

#[test]
fn invite_values_are_single_exact_ascii_codes() {
    for query in [
        "??join=ABC234",
        "join=ABC234&join=XYZ987",
        "join=&join=ABC234",
        "join=ABC234%00",
        "join=ABC234#fragment",
        "join=ABC234 ",
        "join= ABC234",
        "join=ABC234\n",
        "join=ABC234<script>",
        "join=ＡBC234",
        "join=ABC23&join=4",
    ] {
        assert_eq!(Code::query(query), None, "{query:?}");
    }
    assert_eq!(Code::parse(" abc234\n"), Code::query("?join=ABC234"));
}

#[test]
fn join_observations_drive_the_same_state_and_recovery() {
    use amper_net::client::{JoinProgress as J, JoinTask as T};
    let mut flow = Flow::default();
    for event in [
        Event::Guest,
        Event::Accepted(party()),
        Event::Queue,
        Event::Check(Duration::from_secs(10)),
        Event::Accept,
    ] {
        assert!(flow.send(event));
    }
    assert!(flow.observe(7, J::Connecting(T::Welcome)));
    assert!(!flow.observe(7, J::Seat(0)));
    assert!(matches!(flow.state(), State::Connecting(_)));
    assert!(flow.send(Event::BeginLoad(party().members)));
    assert!(flow.observe(
        7,
        J::Loading {
            task: T::FirstSnapshot,
            done: 0,
            total: None
        }
    ));
    assert!(matches!(flow.state(), State::Loading(_)));
    assert!(flow.observe(7, J::InMatch));
    assert!(matches!(flow.state(), State::Loading(_)));
    assert!(flow.observe(9, J::InMatch));
    assert_eq!(flow.state(), &State::InMatch);
    let failure = Failure::Closed(Close::from_code(8));
    assert!(flow.observe(7, J::Error(failure)));
    assert_eq!(flow.state(), &State::Error(failure));
    assert_eq!(failure.advice().1, Action::Update);
}

#[cfg(all(feature = "room-clipboard", not(target_arch = "wasm32")))]
#[test]
#[ignore = "uses the system clipboard"]
fn desktop_clipboard_round_trip() {
    let mut clipboard = RoomClipboard::open().unwrap();
    let code = Code::parse("k7m2q9").unwrap();
    clipboard.copy(code).unwrap();
    assert_eq!(clipboard.paste().unwrap(), Some(code));
}

#[test]
fn signing_in_again_cannot_restore_the_previous_party() {
    let mut f = hub();
    assert!(f.send(Event::Fail(Failure::Account)));
    assert!(f.send(Event::SignIn));
    assert!(f.party().is_none());
    assert!(!f.send(Event::PartyChanged(party())));
    assert!(f.send(Event::Back));
    assert_eq!(f.state(), &State::SignedOut);
}

#[test]
fn running_notification_cannot_skip_loading() {
    let mut f = hub();
    assert!(f.send(Event::Queue));
    assert!(f.send(Event::Check(Duration::from_secs(3))));
    assert!(f.send(Event::Accept));
    let mut updated = party();
    updated.leader = 9;
    assert!(f.send(Event::PartyChanged(updated.clone())));
    assert!(!f.send(Event::Accept));
    assert!(f.send(Event::BeginLoad(party().members)));
    assert!(f.send(Event::Loaded(7)));
    assert!(!f.send(Event::MatchRunning));
    assert!(!f.send(Event::Resume));
    assert!(f.send(Event::MatchEnded));
    assert!(!f.send(Event::Loaded(9)));
    assert_eq!(f.state(), &State::Hub);
    assert_eq!(f.party(), Some(&updated));
}

#[test]
fn retry_restores_queue_time_after_repeated_failures_but_sign_out_discards_it() {
    let mut flow = hub();
    let elapsed = Duration::from_secs(17);
    assert!(flow.send(Event::Queue));
    assert!(flow.send(Event::Elapsed(elapsed)));
    for _ in 0..2 {
        assert!(flow.send(Event::Fail(Failure::Assets)));
    }
    assert!(flow.send(Event::Retry));
    assert_eq!(flow.state(), &State::Queue { elapsed });

    assert!(flow.send(Event::Fail(Failure::Account)));
    assert!(!flow.send(Event::Retry));
    assert_eq!(flow.state(), &State::Error(Failure::Account));
    assert!(flow.send(Event::SignOut));
    assert!(!flow.send(Event::Retry));
    assert_eq!(flow.state(), &State::SignedOut);
    assert!(flow.party().is_none());
}
