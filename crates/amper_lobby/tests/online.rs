use amper_lobby::{Server, Session};
use amper_net::lobby::{Action::*, *};

fn social(s: &mut dyn LobbyService) -> Snapshot {
    let mut updates = s.poll();
    assert_eq!(updates.len(), 1, "{updates:?}");
    let Update::Social(view) = updates.pop().unwrap() else {
        panic!()
    };
    view
}
fn friends(server: &Server) -> (Session, Session) {
    let mut a = server.connect("a").unwrap();
    let mut b = server.connect("b").unwrap();
    a.send(Request("b".into()));
    assert_eq!(social(&mut b).requests, ["a"]);
    b.send(Accept("a".into()));
    assert!(social(&mut a).friends[0].online);
    (a, b)
}
fn rejected(s: &mut Session, action: Action) {
    s.send(action);
    assert!(matches!(s.poll().first(), Some(Update::Error(_))));
}
#[test]
fn lost_poll_preserves_party_and_transfer_keeps_seat_order() {
    let (mut a, mut b) = friends(&Server::default());
    a.send(CreateParty);
    a.send(Invite("b".into()));
    drop(b.poll());
    let token = social(&mut b).invites[0].1.clone();
    let join = Respond {
        token,
        accept: true,
    };
    b.send(join.clone());
    assert_eq!(social(&mut b).party.unwrap().members.len(), 2);
    rejected(&mut b, join);
    rejected(&mut b, Transfer("b".into()));
    b.send(Ready(true));
    a.send(Transfer("b".into()));
    let party = social(&mut a).party.unwrap();
    assert_eq!(party.leader, "b");
    assert_eq!(party.members, [("a".into(), false), ("b".into(), true)]);
    drop(b);
    let view = social(&mut a);
    assert!(view.friends.is_empty());
    assert_eq!(view.party.unwrap().leader, "a");
}
#[test]
fn advertised_party_checks_identity_and_capacity() {
    let server = Server::default();
    let mut a = server.connect("a").unwrap();
    a.send(CreateParty);
    a.send(Advertise(true));
    let mut seats = vec![];
    for name in ["b", "c", "d", "e"] {
        let mut b = server.connect(name).unwrap();
        a.send(Request(name.into()));
        b.send(Accept("a".into()));
        let party = social(&mut b).friends[0].advertised_party.clone().unwrap();
        rejected(
            &mut b,
            JoinFriend {
                account: "a".into(),
                party: "stale".into(),
            },
        );
        let join = JoinFriend {
            account: "a".into(),
            party,
        };
        if name == "e" {
            rejected(&mut b, join)
        } else {
            b.send(join);
            assert!(social(&mut b).party.is_some());
        }
        seats.push(b);
    }
    assert_eq!(social(&mut a).party.unwrap().members.len(), 4);
}
fn ticket(s: &mut Session) -> String {
    s.send(Ticket);
    let Update::Ticket(token) = s.poll().remove(0) else {
        panic!()
    };
    token
}
#[test]
fn renewal_and_replay_cannot_steal_another_seat() {
    let server = Server::default();
    let (mut a, mut b) = friends(&server);
    let old = ticket(&mut a);
    let second = ticket(&mut b);
    let first = ticket(&mut a);
    assert_eq!(server.redeem(&old), None);
    assert_eq!(server.redeem(&first).as_deref(), Some("a"));
    assert_eq!(server.redeem(&first), None);
    assert_eq!(server.redeem(&second).as_deref(), Some("b"));
}
#[test]
fn listings_filter_protocol_and_close() {
    let (mut a, mut b) = friends(&Server::default());
    let l = Listing {
        name: "room".into(),
        mode: "duo".into(),
        region: "local".into(),
        protocol: 1,
        slots: 2,
        filled: 1,
    };
    a.send(Host(l.clone()));
    b.send(Browse(2));
    b.send(Browse(1));
    let result = b.poll();
    assert_eq!(result[0], Update::Listings(vec![]));
    assert_eq!(result[1], Update::Listings(vec![("a".into(), l)]));
    a.send(Close);
    b.send(Browse(1));
    assert_eq!(b.poll()[0], Update::Listings(vec![]));
}
#[test]
fn declined_invitation_and_removed_friend_lose_access() {
    let (mut a, mut b) = friends(&Server::default());
    a.send(CreateParty);
    a.send(Invite("b".into()));
    let token = social(&mut b).invites[0].1.clone();
    b.send(Respond {
        token: token.clone(),
        accept: false,
    });
    assert!(social(&mut b).invites.is_empty());
    rejected(
        &mut b,
        Respond {
            token,
            accept: true,
        },
    );
    a.send(Remove("b".into()));
    rejected(&mut a, Invite("b".into()));
}

#[test]
fn an_invitation_accepted_too_early_still_works_later() {
    let (mut a, mut b) = friends(&Server::default());
    a.send(CreateParty);
    a.send(Invite("b".into()));
    let token = social(&mut b).invites[0].1.clone();
    let join = Respond {
        token,
        accept: true,
    };
    b.send(CreateParty);
    rejected(&mut b, join.clone());
    b.send(Leave);
    b.send(join);
    assert_eq!(social(&mut b).party.unwrap().leader, "a");
}

struct Seat(bool);
impl amper_net::flow::SeatPolicy for Seat {
    fn can_resume(&self) -> bool {
        self.0
    }
}

#[test]
fn recovery_only_resumes_a_live_match_seat() {
    use amper_net::{
        flow::{self, Event, Failure, Recovery::*, RecoveryAction::*, State},
        status::Compatibility,
    };
    let (mut a, mut b) = friends(&Server::default());
    a.send(CreateParty);
    a.send(Invite("b".into()));
    let token = social(&mut b).invites[0].1.clone();
    b.send(Respond {
        token,
        accept: true,
    });
    let party = social(&mut b).party.unwrap();
    let members: Vec<_> = party
        .members
        .into_iter()
        .enumerate()
        .map(|(i, (name, _))| flow::Member { id: i as u64, name })
        .collect();
    let leader = members.iter().find(|m| m.name == party.leader).unwrap().id;
    let mut flow = flow::Flow::default();
    assert!(flow.send(Event::Guest));
    assert!(flow.send(Event::Accepted(flow::Party { leader, members })));
    assert!(flow.send(Event::Queue));
    assert!(flow.send(Event::Fail(Failure::Timeout)));
    assert_eq!(Failure::Timeout.recovery(), Some(Interrupted));
    use amper_net::transport::{
        Close,
        close_code::{INCOMPATIBLE, NORMAL, SHUTDOWN},
    };
    for (code, outcome) in [
        (NORMAL, HostLeft),
        (SHUTDOWN, HostLeft),
        (INCOMPATIBLE, VersionMismatch),
    ] {
        assert_eq!(
            Failure::Closed(Close::from_code(code)).recovery(),
            Some(outcome)
        );
    }
    for failure in [
        Failure::Account,
        Failure::InvalidCode,
        Failure::Version(Compatibility::Compatible),
    ] {
        assert_eq!(failure.recovery(), None);
    }
    assert_eq!(Disconnected.action(&amper_net::flow::NoReservation), Back);
    assert!(flow.send(Event::Retry));
    assert!(matches!(flow.state(), State::Queue { .. }));
    assert!(flow.send(Event::Back));
    assert_eq!(flow.state(), &State::Hub);
    assert_eq!(
        Failure::Version(Compatibility::Incompatible).recovery(),
        Some(VersionMismatch)
    );
    for (reason, action) in [
        (Interrupted, Retry),
        (VersionMismatch, Update),
        (Cancelled, Back),
        (SeatExpired, Back),
        (HostLeft, Back),
        (PartyFull, Back),
    ] {
        for seat in [true, false] {
            assert_eq!(reason.action(&Seat(seat)), action);
        }
    }
    assert_eq!(Disconnected.action(&Seat(true)), Rejoin);
    assert_eq!(Disconnected.action(&Seat(false)), Back);
}

#[test]
fn expected_rejection_is_visible_to_the_caller() {
    let mut a = Server::default().connect("a").unwrap();
    rejected(&mut a, Ready(true));
}

#[test]
fn a_full_lobby_says_so_and_takes_the_next_player_when_one_leaves() {
    let server = Server::default().with_player_limit(2);
    let a = server.connect("a").unwrap();
    let _b = server.connect("b").unwrap();
    let full = server.connect("c").err();
    assert_eq!(full, Some(amper_net::flow::SERVER_FULL));
    drop(a);
    assert!(server.connect("c").is_ok());
}
