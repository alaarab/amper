use super::*;

fn reply(friend: Option<i64>) -> Reply {
    Reply {
        session: "exchanged".into(),
        current_game: true,
        list: List {
            code: "#test".into(),
            error: None,
            contacts: friend
                .into_iter()
                .map(|account| Contact {
                    account,
                    name: format!("Player{account}"),
                    status: Status::Friends,
                    game: Some("One".into()),
                })
                .collect(),
        },
    }
}

type Peers = BTreeMap<u64, Peer>;

fn pair(a: u64) -> (Server, Peers) {
    let server = Server::default();
    let peers = [(a, "1"), (3 - a, "2")]
        .into_iter()
        .map(|(id, name)| {
            (
                id,
                Peer {
                    session: server.connect(name).unwrap(),
                    credential: "ticket".into(),
                    waiting: None,
                    held: None,
                    outage: false,
                    ready: true,
                    deferred: Default::default(),
                    queue: Default::default(),
                    pending: Default::default(),
                },
            )
        })
        .collect();
    (server, peers)
}

fn deliver(peers: &mut Peers, id: u64, result: Reply, local: Option<Action>) {
    let started = peers[&id].session.server.account_serial();
    deliver_at(peers, id, result, local, started);
}

fn deliver_at(peers: &mut Peers, id: u64, result: Reply, local: Option<Action>, started: u64) {
    begin(peers, id, local, started).send(Ok(result)).unwrap();
}

fn begin(
    peers: &mut Peers,
    id: u64,
    local: Option<Action>,
    started: u64,
) -> mpsc::Sender<Result<Reply, &'static str>> {
    let peer = peers.get_mut(&id).unwrap();
    assert!(peer.waiting.is_none() && peer.held.is_none());
    let (tx, rx) = mpsc::channel();
    peer.waiting = Some(Waiting {
        removal: None,
        started,
        rx,
        detailed: local.is_none(),
        local,
    });
    tx
}

fn invite(server: &Server, peers: &mut Peers, b: u64) -> (String, String) {
    let mut world = server.0.lock().unwrap();
    world.apply("2", Action::CreateParty).unwrap();
    world.apply("2", Action::Advertise(true)).unwrap();
    drop(world);
    deliver(peers, b, reply(Some(1)), Some(Action::Invite("1".into())));
    complete(peers, "One");
    peers.get_mut(&b).unwrap().take_held().unwrap();
    let world = server.0.lock().unwrap();
    (
        world.guests["2"].party.clone().unwrap(),
        world.snapshot("1").invites[0].1.clone(),
    )
}

fn outstanding(peer: &mut Peer) {
    peer.session.send(Action::Host(Listing {
        name: "x".repeat(MAX_CONTROL * 2),
        mode: String::new(),
        region: String::new(),
        protocol: 1,
        slots: 4,
        filled: 1,
    }));
    let first = peer.independent(Some(Action::Browse(1))).unwrap();
    assert!(first.starts_with(&MORE));
}

fn drain(peer: &mut Peer) -> Vec<u8> {
    assert!(peer.take_held().is_none());
    for _ in 0..3 {
        if !chunk(&mut peer.pending).starts_with(&MORE) {
            return peer.take_held().unwrap();
        }
    }
    panic!("stream did not finish")
}

#[test]
fn joins_apply_before_next_or_lose_to_a_ready_removal() {
    for a in [1, 2] {
        let b = 3 - a;
        for respond in [true, false] {
            for order in ["join first", "together", "remove first"] {
                let (server, mut peers) = pair(a);
                let (party, token) = invite(&server, &mut peers, b);
                let action = if respond {
                    Action::Respond {
                        token,
                        accept: true,
                    }
                } else {
                    Action::JoinFriend {
                        account: "2".into(),
                        party: party.clone(),
                    }
                };
                let started = server.account_serial();
                let old = reply(Some(2));
                outstanding(peers.get_mut(&a).unwrap());
                if order != "join first" {
                    deliver(&mut peers, b, reply(None), None);
                }
                if order == "remove first" {
                    complete(&mut peers, "One");
                    peers.get_mut(&b).unwrap().take_held().unwrap();
                    assert!(server.0.lock().unwrap().guests["1"].invites.is_empty());
                }
                deliver_at(&mut peers, a, old, Some(action), started);
                complete(&mut peers, "One");
                let joined = order == "join first";
                assert_eq!(
                    server.0.lock().unwrap().guests["1"].party.as_ref(),
                    joined.then_some(&party)
                );
                if joined {
                    deliver(&mut peers, b, reply(None), None);
                    complete(&mut peers, "One");
                }
                let world = server.0.lock().unwrap();
                assert!(world.guests["1"].invites.is_empty());
                assert_eq!(
                    world.parties[&party].members.len(),
                    if joined { 2 } else { 1 }
                );
                assert_eq!(world.parties[&party].leader, "2");
                drop(world);
                let bytes = drain(peers.get_mut(&a).unwrap());
                let updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(matches!(updates.first(), Some(Update::Error(_))), !joined);
            }
        }
    }
}

#[test]
fn refresh_freezes_presence_before_a_new_party_and_respects_removal() {
    for detailed in [false, true] {
        for removed_first in [false, true] {
            let (server, mut peers) = pair(1);
            let started = server.account_serial();
            let old = reply(Some(2));
            let advertise = || {
                let mut world = server.0.lock().unwrap();
                world.apply("2", Action::CreateParty).unwrap();
                world.apply("2", Action::Advertise(true)).unwrap();
            };
            outstanding(peers.get_mut(&1).unwrap());
            if removed_first {
                deliver(&mut peers, 2, reply(None), None);
                complete(&mut peers, "One");
                advertise();
            }
            deliver_at(
                &mut peers,
                1,
                old,
                (!detailed).then_some(Action::Refresh),
                started,
            );
            complete(&mut peers, "One");
            assert!(peers[&1].held.is_some());
            if !removed_first {
                deliver(&mut peers, 2, reply(None), None);
                complete(&mut peers, "One");
                advertise();
                let world = server.0.lock().unwrap();
                let friend = &world.snapshot("1").friends[0];
                assert!(!friend.online && friend.advertised_party.is_none());
            }
            let bytes = drain(peers.get_mut(&1).unwrap());
            let state = if detailed {
                let SocialReply::FriendsV1(list, state) = serde_json::from_slice(&bytes).unwrap()
                else {
                    panic!()
                };
                assert_eq!(list.contacts[0].game.is_none(), removed_first);
                state
            } else {
                let mut updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
                let Update::Social(state) = updates.pop().unwrap() else {
                    panic!()
                };
                state
            };
            assert!(state.friends[0].advertised_party.is_none());
            assert_eq!(state.friends[0].online, !removed_first);
        }
    }
}

#[test]
fn accept_installs_membership_but_cannot_restore_removed_presence() {
    let (server, mut peers) = pair(1);
    let (party, _) = invite(&server, &mut peers, 2);
    let started = server.account_serial();
    let accepted = reply(Some(2));
    deliver(&mut peers, 2, reply(None), None);
    complete(&mut peers, "One");
    outstanding(peers.get_mut(&1).unwrap());
    // Versioned mutations and refreshes both finish with no local action.
    deliver_at(&mut peers, 1, accepted, None, started);
    complete(&mut peers, "One");
    assert_eq!(peers[&1].credential, "exchanged");
    let world = server.0.lock().unwrap();
    assert!(
        world.guests["1"]
            .account_friends
            .as_ref()
            .unwrap()
            .names
            .contains("2")
    );
    assert_eq!(world.guests["2"].party.as_ref(), Some(&party));
    drop(world);
    let bytes = drain(peers.get_mut(&1).unwrap());
    let SocialReply::FriendsV1(list, state) = serde_json::from_slice(&bytes).unwrap() else {
        panic!()
    };
    assert!(list.contacts[0].game.is_none());
    assert!(!state.friends[0].online && state.friends[0].advertised_party.is_none());
}

#[test]
fn disconnect_discards_accepted_deferred_frames() {
    let (server, mut peers) = pair(1);
    let (party, _) = invite(&server, &mut peers, 2);
    let _third = server.connect("3").unwrap();
    let mut world = server.0.lock().unwrap();
    world.join("1", party.clone()).unwrap();
    world.join("3", party.clone()).unwrap();
    drop(world);
    let peer = peers.get_mut(&2).unwrap();
    outstanding(peer);
    for action in [Action::Browse(1), Action::Transfer("3".into())] {
        assert!(peer.defer(&serde_json::to_vec(&action).unwrap()));
    }
    assert_eq!(peer.deferred.len(), 2);
    drop(peers.remove(&2));
    // On disconnect leadership passes to the first remaining member.
    // Running the queued Transfer would leave guest 3 in charge.
    let state = server.0.lock().unwrap().snapshot("1");
    let remaining = state.party.unwrap();
    assert_eq!(remaining.id, party);
    assert_eq!(remaining.leader, "1");
}

#[test]
fn local_friends_can_invite_accept_and_join_without_account_lists() {
    let server = Server::default();
    let mut a = server.connect("1").unwrap();
    let mut b = server.connect("2").unwrap();
    a.send(Action::Request("2".into()));
    b.send(Action::Accept("1".into()));
    b.send(Action::CreateParty);
    b.send(Action::Advertise(true));
    b.send(Action::Invite("1".into()));
    let world = server.0.lock().unwrap();
    assert!(world.guests.values().all(|g| g.account_friends.is_none()));
    let state = world.snapshot("1");
    drop(world);
    assert!(state.friends[0].online);
    let party = state.friends[0].advertised_party.clone().unwrap();
    a.send(Action::Respond {
        token: state.invites[0].1.clone(),
        accept: true,
    });
    assert!(matches!(a.poll().last(),Some(Update::Social(s)) if s.party.is_some()));
    a.send(Action::Leave);
    a.send(Action::JoinFriend {
        account: "2".into(),
        party,
    });
    assert!(matches!(a.poll().last(),Some(Update::Social(s)) if s.party.is_some()));
}

#[test]
fn first_list_pending_allows_invites_and_joins_but_empty_list_denies_them() {
    for (denied, join) in [(false, false), (false, true), (true, false), (true, true)] {
        let (server, mut peers) = pair(1);
        let started = server.account_serial();
        if denied {
            deliver(&mut peers, 2, reply(None), None);
            complete(&mut peers, "One");
        }
        let mut world = server.0.lock().unwrap();
        if !join {
            world.apply("1", Action::CreateParty).unwrap();
        }
        world.apply("2", Action::CreateParty).unwrap();
        world.apply("2", Action::Advertise(true)).unwrap();
        let party = world.guests["2"].party.clone().unwrap();
        drop(world);
        let action = if join {
            Action::JoinFriend {
                account: "2".into(),
                party,
            }
        } else {
            Action::Invite("2".into())
        };
        deliver_at(&mut peers, 1, reply(Some(2)), Some(action), started);
        complete(&mut peers, "One");
        let world = server.0.lock().unwrap();
        if join {
            assert_eq!(world.guests["1"].party.is_none(), denied);
        } else {
            assert_eq!(world.guests["2"].invites.is_empty(), denied);
        }
    }
}

#[test]
fn reconnect_preserves_removal_or_game_switch_against_inflight_reads() {
    for inactive in [true, false] {
        for action in [
            None,
            Some(Action::Refresh),
            Some(Action::Invite("2".into())),
        ] {
            let (server, mut peers) = pair(1);
            let started = server.account_serial();
            let mut refresh = reply(inactive.then_some(1));
            refresh.current_game = !inactive;
            deliver(&mut peers, 2, refresh, None);
            complete(&mut peers, "One");
            let mut b = peers.remove(&2).unwrap();
            b.take_held().unwrap();
            drop(b.session);
            b.session = server.connect("2").unwrap();
            b.session.send(Action::CreateParty);
            b.session.send(Action::Advertise(true));
            peers.insert(2, b);
            peers.get_mut(&1).unwrap().session.send(Action::CreateParty);
            deliver_at(&mut peers, 1, reply(Some(2)), action, started);
            complete(&mut peers, "One");
            let bytes = peers.get_mut(&1).unwrap().take_held().unwrap();
            let state =
                if let Ok(SocialReply::FriendsV1(list, state)) = serde_json::from_slice(&bytes) {
                    assert!(list.contacts[0].game.is_none());
                    state
                } else {
                    let mut updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
                    let Update::Social(state) = updates.pop().unwrap() else {
                        panic!()
                    };
                    state
                };
            assert!(!state.friends[0].online && state.friends[0].advertised_party.is_none());
            assert!(server.0.lock().unwrap().guests["2"].invites.is_empty());
        }
    }
}

#[test]
fn retained_list_expires_and_stalled_read_cannot_use_missing_list() {
    let (server, mut peers) = pair(1);
    let started = server.account_serial();
    deliver(&mut peers, 2, reply(None), None);
    complete(&mut peers, "One");
    drop(peers.remove(&2));
    let at = server.0.lock().unwrap().retained["2"].0;
    server.expire_lists(at + TIMEOUT);
    assert_eq!(server.0.lock().unwrap().retained.len(), 1);
    server.expire_lists(at + RETENTION);
    assert!(server.0.lock().unwrap().retained.is_empty());
    let _b = server.connect("2").unwrap();
    deliver_at(&mut peers, 1, reply(Some(2)), None, started);
    complete(&mut peers, "One");
    assert!(
        !server
            .0
            .lock()
            .unwrap()
            .permits("2", "1", crate::Access::SameGame)
    );
}

#[test]
fn accept_after_sent_list_needs_no_sender_refresh() {
    for a in [1, 2] {
        let b = 3 - a;
        let (server, mut peers) = pair(a);
        let mut sent = reply(Some(2));
        sent.list.contacts[0].status = Status::Sent;
        deliver(&mut peers, a, sent, None);
        complete(&mut peers, "One");
        peers.get_mut(&a).unwrap().take_held().unwrap();
        let _refresh = begin(&mut peers, a, None, server.account_serial());
        let mut w = server.0.lock().unwrap();
        w.apply("1", Action::CreateParty).unwrap();
        w.apply("1", Action::Advertise(true)).unwrap();
        let party = w.guests["1"].party.clone().unwrap();
        drop(w);
        deliver(&mut peers, b, reply(Some(1)), None);
        complete(&mut peers, "One");
        let bytes = peers.get_mut(&b).unwrap().take_held().unwrap();
        let SocialReply::FriendsV1(list, state) = serde_json::from_slice(&bytes).unwrap() else {
            panic!()
        };
        assert_eq!(list.contacts[0].game.as_deref(), Some("One"));
        assert!(state.friends[0].online);
        assert_eq!(state.friends[0].advertised_party.as_ref(), Some(&party));
        peers.get_mut(&b).unwrap().session.send(Action::CreateParty);
        deliver(
            &mut peers,
            b,
            reply(Some(1)),
            Some(Action::Invite("1".into())),
        );
        complete(&mut peers, "One");
        assert_eq!(server.0.lock().unwrap().guests["1"].invites.len(), 1);
        let peer = peers.get_mut(&b).unwrap();
        peer.take_held().unwrap();
        peer.session.send(Action::Leave);
        deliver(
            &mut peers,
            b,
            reply(Some(1)),
            Some(Action::JoinFriend {
                account: "1".into(),
                party: party.clone(),
            }),
        );
        complete(&mut peers, "One");
        assert_eq!(
            server.0.lock().unwrap().guests["2"].party.as_ref(),
            Some(&party)
        );
    }
}

#[test]
fn inactive_first_list_and_later_removal_prune_inbox() {
    for keep in [true, false] {
        let (server, mut peers) = pair(1);
        invite(&server, &mut peers, 2);
        for (friend, expected) in [
            (keep.then_some(2), usize::from(keep)),
            (None, 0),
            (Some(2), 0),
        ] {
            let mut result = reply(friend);
            result.current_game = false;
            deliver(&mut peers, 1, result, None);
            complete(&mut peers, "One");
            peers.get_mut(&1).unwrap().take_held().unwrap();
            let count = server.0.lock().unwrap().guests["1"].invites.len();
            assert_eq!(count, expected);
        }
        assert!(server.0.lock().unwrap().guests["1"].invites.is_empty());
    }
}

#[test]
fn final_next_and_new_input_start_the_queued_action_first() {
    let (_server, mut peers) = pair(1);
    let relay = Relay::new("One".into(), "https://127.0.0.1:1", "x".repeat(64), None).unwrap();
    deliver(&mut peers, 1, reply(Some(2)), None);
    let peer = peers.get_mut(&1).unwrap();
    assert!(peer.dispatch(&relay, br#""Refresh""#).is_none());
    for _ in 0..7 {
        assert!(peer.dispatch(&relay, br#"{"Remove":"2"}"#).is_none());
    }
    assert_eq!(peer.queue.len(), 8);
    outstanding(peer);
    complete(&mut peers, "One");
    let peer = peers.get_mut(&1).unwrap();
    drain(peer);
    assert!(peer.dispatch(&relay, br#"{"Invite":"2"}"#).is_none());
    assert!(matches!(
        peer.waiting.as_ref().unwrap().local,
        Some(Action::Refresh)
    ));
    peer.start_next(&relay);
    assert_eq!(peer.queue.len(), 8);
    assert!(matches!(
        peer.queue.front().unwrap().change,
        Change::Remove(2)
    ));
    assert!(matches!(
        peer.queue.back().unwrap().local,
        Some(Action::Invite(_))
    ));
}

#[test]
fn same_poll_removal_hides_presence_and_refuses_invite_in_either_order() {
    for a in [1, 2] {
        for action in [None, Some(Action::Invite("2".into()))] {
            let (server, mut peers) = pair(a);
            peers.get_mut(&a).unwrap().session.send(Action::CreateParty);
            deliver(&mut peers, a, reply(Some(2)), action);
            deliver(&mut peers, 3 - a, reply(None), None);
            complete(&mut peers, "One");
            let bytes = peers.get_mut(&a).unwrap().take_held().unwrap();
            if let Ok(SocialReply::FriendsV1(list, state)) = serde_json::from_slice(&bytes) {
                assert!(list.contacts[0].game.is_none());
                assert!(!state.friends[0].online);
            } else {
                let updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
                assert!(matches!(updates.first(), Some(Update::Error(_))));
            }
            assert!(server.0.lock().unwrap().guests["2"].invites.is_empty());
        }
    }
}

#[test]
fn reconnect_churn_cannot_grow_retention_past_capacity() {
    let server = Server::default();
    for id in 0..crate::MAX_RETAINED {
        let session = server.connect(&id.to_string()).unwrap();
        session.install_list(&reply(None), server.account_serial(), None);
    }
    // Make a middle key unambiguously oldest, independent of clock resolution.
    let installed = {
        let mut world = server.0.lock().unwrap();
        let oldest = world.retained.get_mut("42").unwrap();
        oldest.0 -= Duration::from_secs(1);
        oldest.1.installed
    };
    let extra = server.connect(&crate::MAX_RETAINED.to_string()).unwrap();
    extra.install_list(&reply(None), server.account_serial(), None);
    drop(extra);
    let world = server.0.lock().unwrap();
    assert_eq!(world.retained.len(), crate::MAX_RETAINED);
    assert!(!world.retained.contains_key("42"));
    assert_eq!(world.forgotten, installed);
    drop(world);
    for _ in 0..3 {
        let _session = server.connect(&crate::MAX_RETAINED.to_string()).unwrap();
        assert_eq!(
            server.0.lock().unwrap().retained.len(),
            crate::MAX_RETAINED - 1
        );
    }
}

fn take_social(peers: &mut Peers, id: u64) -> Snapshot {
    let bytes = peers.get_mut(&id).unwrap().take_held().unwrap();
    let SocialReply::FriendsV1(_, state) = serde_json::from_slice(&bytes).unwrap() else {
        panic!("expected friends reply")
    };
    state
}

#[test]
fn delayed_sent_or_offline_refresh_delivers_newer_redeemable_invitation() {
    for a in [1, 2] {
        let b = 3 - a;
        for (pending, together) in [(true, false), (false, false), (false, true)] {
            let (server, mut peers) = pair(a);
            let old = || {
                let mut read = reply(Some(2));
                read.list.contacts[0].game = None;
                if pending {
                    read.list.contacts[0].status = Status::Sent;
                }
                read
            };
            deliver(&mut peers, a, old(), None);
            complete(&mut peers, "One");
            take_social(&mut peers, a);
            let refresh = begin(&mut peers, a, None, server.account_serial());
            // Accept the request or register presence in this game.
            deliver(&mut peers, b, reply(Some(1)), None);
            complete(&mut peers, "One");
            take_social(&mut peers, b);
            peers.get_mut(&b).unwrap().session.send(Action::CreateParty);
            deliver(
                &mut peers,
                b,
                reply(Some(1)),
                Some(Action::Invite("1".into())),
            );
            if !together {
                complete(&mut peers, "One");
            }
            refresh.send(Ok(old())).unwrap();
            complete(&mut peers, "One");
            let mut state = take_social(&mut peers, a);
            if together && a < b {
                assert!(state.invites.is_empty());
                deliver(&mut peers, a, reply(Some(2)), None);
                complete(&mut peers, "One");
                state = take_social(&mut peers, a);
            }
            assert_eq!(state.invites.len(), 1);
            let (sender, token) = state.invites.into_iter().next().unwrap();
            assert_eq!(sender, "2");
            deliver(
                &mut peers,
                a,
                reply(Some(2)),
                Some(Action::Respond {
                    token,
                    accept: true,
                }),
            );
            complete(&mut peers, "One");
            let world = server.0.lock().unwrap();
            assert!(world.guests["2"].party.is_some());
            assert_eq!(world.guests["1"].party, world.guests["2"].party);
        }
    }
}

#[test]
fn confirmed_removal_or_block_overrides_newer_invite_but_failed_change_does_not() {
    let relay = Relay::new("One".into(), "https://127.0.0.1:1", "x".repeat(64), None).unwrap();
    for a in [1, 2] {
        let b = 3 - a;
        for change in [Change::Remove(2), Change::Block(2)] {
            for (success, together) in [(true, false), (true, true), (false, false)] {
                let (server, mut peers) = pair(a);
                server.0.lock().unwrap().account_serial = 3;
                let peer = peers.get_mut(&a).unwrap();
                relay.start(peer, change.clone(), None, true);
                // Control delivery while keeping the metadata set by the relay.
                let (removal, rx) = mpsc::channel();
                peer.waiting.as_mut().unwrap().rx = rx;
                peers.get_mut(&b).unwrap().session.send(Action::CreateParty);
                deliver(
                    &mut peers,
                    b,
                    reply(Some(1)),
                    Some(Action::Invite("1".into())),
                );
                if !together {
                    complete(&mut peers, "One");
                    let world = server.0.lock().unwrap();
                    assert_eq!(
                        world.guests["1"].invites.values().next().unwrap().started,
                        5
                    );
                }
                let mut result = reply(None);
                if !success {
                    result.list.error = Some("unavailable".into());
                }
                removal.send(Ok(result)).unwrap();
                complete(&mut peers, "One");
                assert_eq!(take_social(&mut peers, a).invites.is_empty(), success);
                assert_eq!(
                    server.0.lock().unwrap().guests["1"].invites.is_empty(),
                    success
                );
            }
        }
    }
}

#[test]
fn later_recipient_read_prunes_missing_membership_or_presence() {
    for a in [1, 2] {
        let b = 3 - a;
        for member in [true, false] {
            let (server, mut peers) = pair(a);
            invite(&server, &mut peers, b);
            let mut read = reply(member.then_some(2));
            if member {
                read.list.contacts[0].game = None;
            }
            deliver(&mut peers, a, read, None);
            complete(&mut peers, "One");
            assert!(take_social(&mut peers, a).invites.is_empty());
            assert!(server.0.lock().unwrap().guests["1"].invites.is_empty());
        }
    }
}

#[test]
fn same_poll_sent_list_refuses_invite_before_it_can_be_delivered() {
    for a in [1, 2] {
        let b = 3 - a;
        let (server, mut peers) = pair(a);
        let mut sent = reply(Some(2));
        sent.list.contacts[0].status = Status::Sent;
        sent.list.contacts[0].game = None;
        deliver(&mut peers, a, sent, None);
        peers.get_mut(&b).unwrap().session.send(Action::CreateParty);
        deliver(
            &mut peers,
            b,
            reply(Some(1)),
            Some(Action::Invite("1".into())),
        );
        complete(&mut peers, "One");
        assert!(take_social(&mut peers, a).invites.is_empty());
        let bytes = peers.get_mut(&b).unwrap().take_held().unwrap();
        let updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
        assert!(matches!(updates.first(), Some(Update::Error(_))));
        assert!(server.0.lock().unwrap().guests["1"].invites.is_empty());
    }
}

#[test]
fn aligned_refreshes_keep_the_other_game_until_friendship_ends() {
    for a in [1, 2] {
        let b = 3 - a;
        for together in [true, false] {
            let (server, mut peers) = pair(a);
            invite(&server, &mut peers, b);
            for friends in [true, true, true, false] {
                let pending = begin(&mut peers, a, None, server.account_serial());
                let mut other = reply(friends.then_some(1));
                other.current_game = false;
                deliver(&mut peers, b, other, None);
                if !together {
                    complete(&mut peers, "One");
                }
                let mut mine = reply(Some(2));
                mine.list.contacts[0].game = Some("Two".into());
                pending.send(Ok(mine)).unwrap();
                complete(&mut peers, "One");
                take_social(&mut peers, b);
                let bytes = peers.get_mut(&a).unwrap().take_held().unwrap();
                let SocialReply::FriendsV1(list, state) = serde_json::from_slice(&bytes).unwrap()
                else {
                    panic!("expected friends reply")
                };
                let contact = &list.contacts[0];
                assert_eq!(contact.game.as_deref(), friends.then_some("Two"));
                assert_eq!(contact.name, "Player2");
                assert_eq!(contact.status, Status::Friends);
                assert!(!state.friends[0].online);
                assert!(state.friends[0].advertised_party.is_none());
            }
        }
    }
}

#[test]
fn conflicting_contact_game_is_hidden_until_a_fresh_read() {
    for a in [1, 2] {
        let b = 3 - a;
        for together in [true, false] {
            for (reported, active) in [
                (Some("One"), false),
                (Some("Two"), true),
                (None, true),
                (None, false),
            ] {
                let (server, mut peers) = pair(a);
                let started = server.account_serial();
                let mut other = reply(Some(1));
                other.current_game = active;
                deliver(&mut peers, b, other, None);
                if !together {
                    complete(&mut peers, "One");
                }
                for fresh in [false, true] {
                    let mut mine = reply(Some(2));
                    mine.list.contacts[0].game = reported.map(String::from);
                    if fresh {
                        deliver(&mut peers, a, mine, None);
                    } else {
                        deliver_at(&mut peers, a, mine, None, started);
                    }
                    complete(&mut peers, "One");
                    let bytes = peers.get_mut(&a).unwrap().take_held().unwrap();
                    let SocialReply::FriendsV1(list, state) =
                        serde_json::from_slice(&bytes).unwrap()
                    else {
                        panic!()
                    };
                    let expected = if fresh { reported } else { None };
                    assert_eq!(list.contacts[0].game.as_deref(), expected);
                    assert_eq!(state.friends[0].online, expected == Some("One"));
                }
            }
        }
    }
}

#[test]
fn overlapping_refresh_requires_the_other_players_active_game_for_local_actions() {
    for a in [1, 2] {
        let b = 3 - a;
        for (active, together, newer) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (false, false, true),
        ] {
            for case in ["join", "accept", "invite", "legacy", "detailed"] {
                let (server, mut peers) = pair(a);
                let (party, token) = invite(&server, &mut peers, b);
                let action = match case {
                    "join" => Some(Action::JoinFriend {
                        account: "2".into(),
                        party: party.clone(),
                    }),
                    "accept" => Some(Action::Respond {
                        token,
                        accept: true,
                    }),
                    "invite" => {
                        peers.get_mut(&a).unwrap().session.send(Action::CreateParty);
                        Some(Action::Invite("2".into()))
                    }
                    "legacy" => Some(Action::Refresh),
                    _ => None,
                };
                let mut started = server.account_serial();
                let mut refresh = reply(Some(1));
                refresh.current_game = active;
                deliver(&mut peers, b, refresh, None);
                if !together {
                    complete(&mut peers, "One");
                }
                if newer {
                    started = server.account_serial();
                }
                deliver_at(&mut peers, a, reply(Some(2)), action, started);
                complete(&mut peers, "One");
                let allowed = active || newer;
                let bytes = peers.get_mut(&a).unwrap().take_held().unwrap();
                let state = if case == "detailed" {
                    let SocialReply::FriendsV1(list, state) =
                        serde_json::from_slice(&bytes).unwrap()
                    else {
                        panic!()
                    };
                    assert_eq!(list.contacts[0].game.as_deref(), allowed.then_some("One"));
                    state
                } else {
                    let mut updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
                    let Update::Social(state) = updates.pop().unwrap() else {
                        panic!()
                    };
                    assert_eq!(
                        matches!(updates.first(), Some(Update::Error(_))),
                        !allowed && case != "legacy"
                    );
                    state
                };
                assert_eq!(state.friends[0].online, allowed);
                assert_eq!(
                    state.friends[0].advertised_party.as_ref(),
                    allowed.then_some(&party)
                );
                if case == "invite" {
                    assert_eq!(
                        server.0.lock().unwrap().guests["2"].invites.len(),
                        usize::from(allowed)
                    );
                } else {
                    assert_eq!(
                        state.party.map(|p| p.id),
                        (allowed && matches!(case, "join" | "accept")).then_some(party)
                    );
                }
            }
        }
    }
}

#[test]
fn repeat_invite_and_join_follow_connection_order() {
    for a in [1, 2] {
        let b = 3 - a;
        for respond in [true, false] {
            let (server, mut peers) = pair(a);
            let (party, token) = invite(&server, &mut peers, b);
            let action = if respond {
                Action::Respond {
                    token: token.clone(),
                    accept: true,
                }
            } else {
                Action::JoinFriend {
                    account: "2".into(),
                    party: party.clone(),
                }
            };
            deliver(&mut peers, a, reply(Some(2)), Some(action));
            deliver(
                &mut peers,
                b,
                reply(Some(1)),
                Some(Action::Invite("1".into())),
            );
            complete(&mut peers, "One");
            let joined = !respond || a < b;
            let bytes = peers.get_mut(&a).unwrap().take_held().unwrap();
            let updates: Vec<Update> = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(matches!(updates.first(), Some(Update::Error(_))), !joined);
            let world = server.0.lock().unwrap();
            assert_eq!(world.guests["1"].party.as_ref(), joined.then_some(&party));
            // A successful JoinFriend after Invite clears even the new token.
            let inbox = &world.guests["1"].invites;
            assert!(!inbox.contains_key(&token));
            assert_eq!(inbox.len(), usize::from(respond || a < b));
        }
    }
}
