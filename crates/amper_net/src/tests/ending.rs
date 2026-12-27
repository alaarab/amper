//! What a client still learns once its match has ended.

use super::*;

const END: Tick = 24;

fn finished(tick: Tick) -> SnapshotFlags {
    SnapshotFlags::new().with_finished(tick >= END)
}

#[test]
fn a_player_learns_that_the_match_finished_without_the_final_datagram() {
    // The last datagram is lost, or arrives after the keyframe with the same view.
    for last in [MemAction::Drop, MemAction::DeliverAfter(time(2))] {
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
            if packet.direction == Direction::ToClient
                && packet.channel.is_none()
                && packet.now == time(u64::from(END) - 1)
            {
                last
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut game = authority(2, false, false);
        game.replicator().end = Some(END);
        game.replicator().flags = finished;
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        for step in 0..u64::from(END) + 60 {
            pump(&mut game, &mut server, &mut link, &mut player, step);
        }
        assert_eq!(player.snapshots().newest().unwrap().tick, END);
        assert!(player.flags().finished, "{last:?}");
        // The prediction ran ahead of the server and is back at the end.
        assert_eq!(player.predictor().unwrap().world().tick(), END, "{last:?}");
        assert_eq!(player.counters().malformed, 0);

        // A player who comes back afterwards is told as well.
        let (again, mut link) = server.connect();
        game.attach(again, 0, CONFIG, time(u64::from(END) + 60))
            .unwrap();
        player.rejoin();
        for step in u64::from(END) + 60..u64::from(END) + 120 {
            pump(&mut game, &mut server, &mut link, &mut player, step);
        }
        assert!(player.flags().finished, "after a rejoin");
        assert_eq!(player.counters().malformed, 0);
    }
}

#[test]
fn a_spectator_receives_the_final_view_and_every_reliable_event_once() {
    // End before the first snapshot, on the snapshot tick and between two, and lose the datagram
    // of the first snapshot tick from the end on.
    for (end, explicit) in [(1, false), (40, false), (41, false), (40, true), (41, true)] {
        let last = time(u64::from(end).next_multiple_of(4) - 1);
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
            if packet.direction == Direction::ToClient
                && packet.channel.is_none()
                && packet.now == last
            {
                MemAction::Drop
            } else {
                MemAction::DeliverAfter(Duration::ZERO)
            }
        });
        let mut game = authority(1, false, false);
        game.replicator().end = (!explicit).then_some(end);
        game.reserve_spectators(1);
        let source = game.add_spectator_source(SpectatorFixture, SpectatorSource::Live);
        game.attach_spectator(conn, 0, spectator_config(source), Duration::ZERO)
            .unwrap();
        let mut spectator = spectator_session();
        let mut received = Vec::new();
        for step in 0..u64::from(end) + 120 {
            if explicit && step == u64::from(end) {
                game.finish();
            }
            pump(&mut game, &mut server, &mut link, &mut spectator, step);
            received.extend(
                spectator
                    .events()
                    .iter()
                    .map(|due| due.event)
                    .filter(|&event| event < 20_000),
            );
        }
        let mut expected: Vec<_> = (1..=end).collect();
        if end >= 18 {
            expected.splice(18..18, 1000..1000 + EVENT_CAPACITY as u32 + 3);
        }
        assert_eq!(received, expected, "end {end} {explicit}");
        assert_eq!(spectator.snapshots().newest().unwrap().tick, end);
        assert_eq!(spectator.counters().malformed, 0);
    }
}

#[test]
fn the_final_view_holds_a_unit_that_came_on_the_last_step_into_a_full_table() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    let mut game = authority(1, false, true);
    game.replicator().end = Some(END);
    game.replicator().relief = Some(END);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 60 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
    }
    let last = player.snapshots().newest().unwrap();
    let mut units: Vec<_> = last.view.units.entities.iter().flatten().copied().collect();
    units.sort_unstable();
    let expected: Vec<_> = (2..=33).map(|id| (id, END as i32)).collect();
    assert_eq!((last.tick, units), (END, expected));
    assert_eq!(player.counters().malformed, 0);
}

#[test]
fn a_finish_while_the_first_keyframe_is_under_way_is_announced() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, |packet| {
        // The acknowledgement comes after the finish.
        MemAction::DeliverAfter(if packet.direction == Direction::ToServer {
            time(5)
        } else {
            Duration::ZERO
        })
    });
    let mut game = authority(1, false, false);
    game.replicator().flags = |_| SnapshotFlags::new().with_finished(true);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..120 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
        // Right after the step that sent the first keyframe.
        if step == 0 {
            game.finish();
        }
    }
    assert_eq!(player.counters().keyframes, 1);
    assert!(player.flags().finished);
}

#[test]
fn an_explicit_finish_completes_the_view_sent_just_before_it() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let sent = std::sync::Arc::new(AtomicU32::new(0));
    let count = sent.clone();
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
        if packet.channel == Some(Channel::Keyframe) && packet.now >= time(u64::from(END)) {
            count.fetch_add(1, Ordering::Relaxed);
        }
        MemAction::DeliverAfter(Duration::ZERO)
    });
    let mut game = authority(1, false, true);
    game.replicator().relief = Some(END);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 60 {
        if step == u64::from(END) {
            game.finish();
        }
        pump(&mut game, &mut server, &mut link, &mut player, step);
    }
    let last = player.snapshots().newest().unwrap();
    let ids = last.view.units.entities.iter().flatten().map(|unit| unit.0);
    assert_eq!(last.tick, END);
    assert!(
        ids.clone().any(|id| id == 33),
        "{:?}",
        ids.collect::<Vec<_>>()
    );
    // An acknowledgement cannot say which of the two views it is for.
    assert_eq!(sent.load(Ordering::Relaxed), 4);
    assert_eq!(player.counters().malformed, 0);
}

#[test]
fn a_late_datagram_does_not_undo_the_finish() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, |packet| {
        let last = packet.direction == Direction::ToClient
            && packet.channel.is_none()
            && packet.now == time(u64::from(END) - 1);
        MemAction::DeliverAfter(if last { time(120) } else { Duration::ZERO })
    });
    let mut game = authority(1, false, false);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 240 {
        if step == u64::from(END) {
            game.finish();
            game.replicator().flags = |_| SnapshotFlags::new().with_finished(true);
        }
        pump(&mut game, &mut server, &mut link, &mut player, step);
        if step > u64::from(END) + 60 {
            assert!(player.flags().finished, "step {step}");
        }
    }
    assert_eq!(player.predictor().unwrap().world().tick(), END);
}

#[test]
fn a_newer_snapshot_does_not_undo_the_finish() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    let mut game = authority(1, false, false);
    game.replicator().flags = |tick| SnapshotFlags::new().with_finished(tick == END);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 60 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
        let newest = player.snapshots().newest().map_or(0, |view| view.tick);
        assert_eq!(player.flags().finished, newest >= END, "{newest}");
    }
    assert!(player.snapshots().newest().unwrap().tick > END);
}

#[test]
fn a_finish_brings_the_flags_of_the_final_view() {
    // A bot plays the seat up to the last step, and the datagram of that step is lost.
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect_with(MAX_DATAGRAM, |packet| {
        if packet.direction == Direction::ToClient
            && packet.channel.is_none()
            && packet.now == time(u64::from(END) - 1)
        {
            MemAction::Drop
        } else {
            MemAction::DeliverAfter(Duration::ZERO)
        }
    });
    let mut game = authority(1, false, false);
    game.replicator().end = Some(END);
    game.replicator().flags = |tick| finished(tick).with_bot(tick < END);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 60 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
    }
    assert_eq!(player.flags(), finished(END));
    assert_eq!(player.predictor().unwrap().world().tick(), END);
}

#[test]
fn an_older_acknowledgement_does_not_stop_the_completed_final_view() {
    // The final keyframe reuses the sequence of a snapshot whose acknowledgement is on its way.
    let mut server = RefusingFrames {
        inner: MemServer::for_attached_sessions(),
        refuse: false,
        refuse_keyframes: false,
        refuse_datagrams: false,
    };
    let (conn, mut link) = server.inner.connect();
    let mut game = authority(1, false, true);
    game.replicator().relief = Some(END);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 120 {
        if step == u64::from(END) {
            game.finish();
        }
        let now = time(step);
        server.refuse_keyframes = (u64::from(END)..u64::from(END) + 10).contains(&step);
        server.inner.advance_to(now);
        game.poll(&mut server, now, |_, _, _| {});
        game.advance(&mut server, now);
        player.frame(&mut link, now, neutral_sample, |_| {});
    }
    assert!(shows(&player, 33));
    // It went out a fixed number of times, not for ever.
    let sent = server.inner.stats(conn).bytes_sent;
    for step in u64::from(END) + 120..u64::from(END) + 240 {
        let now = time(step);
        server.inner.advance_to(now);
        game.poll(&mut server, now, |_, _, _| {});
        game.advance(&mut server, now);
        player.frame(&mut link, now, neutral_sample, |_| {});
    }
    assert_eq!(server.inner.stats(conn).bytes_sent, sent);
}

fn shows(player: &Session, id: u32) -> bool {
    let newest = player.snapshots().newest();
    newest.is_some_and(|last| {
        last.view
            .units
            .entities
            .iter()
            .flatten()
            .any(|unit| unit.0 == id)
    })
}

#[test]
fn a_late_keyframe_does_not_undo_the_final_view() {
    // The client's datagrams stop, so the server falls back to a keyframe. The first run finds its
    // tick. In the second one, that keyframe has no room for a new unit, comes late, and the match
    // finishes right after it.
    let mut fallback: Option<Tick> = None;
    for _ in 0..2 {
        let late = fallback.map(|tick| time(u64::from(tick) - 1));
        let mut server = MemServer::for_attached_sessions();
        let (conn, mut link) = server.connect_with(MAX_DATAGRAM, move |packet| {
            match (packet.direction, packet.channel) {
                (Direction::ToServer, None) if packet.now > time(20) => MemAction::Drop,
                (_, Some(Channel::Keyframe)) if Some(packet.now) == late => {
                    MemAction::DeliverAfter(time(8))
                }
                _ => MemAction::DeliverAfter(Duration::ZERO),
            }
        });
        let mut game = authority(1, false, true);
        game.replicator().relief = fallback;
        game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
        let mut player = session();
        let mut completed = 0;
        for step in 0..200 {
            if fallback.is_some_and(|tick| step == u64::from(tick)) {
                game.finish();
            }
            pump(&mut game, &mut server, &mut link, &mut player, step);
            if fallback.is_none() && player.counters().keyframes == 2 {
                break;
            }
            completed += u32::from(shows(&player, 33));
            assert_eq!(shows(&player, 33), completed > 0, "step {step}");
        }
        let newest = player.snapshots().newest().unwrap().tick;
        if let Some(tick) = fallback {
            assert_eq!((newest, completed > 0), (tick, true));
        }
        fallback = Some(newest);
    }
}

#[test]
fn a_final_view_too_large_to_send_is_not_announced() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    let mut game = ServerMatch::<World, Fixture, 4096, 4>::new(
        World::default(),
        Fixture {
            end: Some(END),
            interval: 1,
            disorder: false,
            crowd: false,
            unsupplied: (0, 0),
            flags: finished,
            relief: None,
            flood: Some(END),
        },
        CONFIG.protocol.generation,
        1,
        Duration::ZERO,
    );
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = ClientSession::<World, Fixture, 4096, 4>::new(
        CONFIG,
        Some((World::default(), 0, 1)),
        Bounds::default(),
    );
    for step in 0..u64::from(END) + 60 {
        let now = time(step);
        server.advance_to(now);
        game.poll(&mut server, now, |_, _, _| {});
        game.advance(&mut server, now);
        player.frame(&mut link, now, neutral_sample, |_| {});
    }
    assert_eq!(player.snapshots().newest().unwrap().tick, END - 1);
    assert!(!player.flags().finished);
}

#[test]
fn a_match_finished_before_its_first_step_says_so() {
    let mut server = MemServer::for_attached_sessions();
    let (conn, mut link) = server.connect();
    let mut game = authority(1, false, false);
    game.replicator().flags = |_| SnapshotFlags::new().with_finished(true);
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    game.finish();
    let mut player = session();
    for step in 0..60 {
        pump(&mut game, &mut server, &mut link, &mut player, step);
    }
    assert!(player.flags().finished);
    assert_eq!(player.counters().malformed, 0);
}

#[test]
fn a_finish_the_transport_refused_is_sent_later() {
    let mut server = RefusingFrames {
        inner: MemServer::for_attached_sessions(),
        refuse: false,
        refuse_keyframes: false,
        refuse_datagrams: false,
    };
    let (conn, mut link) = server.inner.connect();
    let mut game = authority(1, false, false);
    game.replicator().end = Some(END);
    game.replicator().flags = finished;
    game.attach(conn, 0, CONFIG, Duration::ZERO).unwrap();
    let mut player = session();
    for step in 0..u64::from(END) + 240 {
        let now = time(step);
        server.refuse_datagrams = (u64::from(END) - 1..u64::from(END) + 120).contains(&step);
        server.inner.advance_to(now);
        game.poll(&mut server, now, |_, _, _| {});
        game.advance(&mut server, now);
        player.frame(&mut link, now, neutral_sample, |_| {});
    }
    assert!(player.flags().finished);
}

#[test]
fn an_entity_deferred_for_the_whole_history_is_held_where_it_was() {
    let mut history = Baselines::default();
    let mut remote = Interpolated::default();
    let mut insert = |seq: usize, entity, stale| {
        let mut view = Frame::<u32, Actor, Actor, 32, 0>::default();
        view.units.entities[0] = entity;
        view.units.stale[0] = stale;
        assert!(history.insert(Baseline {
            seq: seq as u16,
            tick: seq as Tick,
            view,
            acknowledged: false,
            last_event: None
        }));
        let holds = remote.sample(&history, seq as f64, Bounds::default());
        let seen = remote.units[0]
            .as_ref()
            .map(|unit| (unit.entity, unit.held));
        let gone = remote.despawned.clone();
        (seen, gone, holds)
    };
    let actor = Some((1, 10));
    assert_eq!(insert(1, actor, false), (Some(((1, 10), false)), vec![], 0));
    for seq in 2..=2 * BASELINES {
        let (seen, gone, _) = insert(seq, actor, true);
        assert_eq!((seen.map(|(unit, _)| unit), gone), (actor, vec![]), "{seq}");
    }
    let next = 2 * BASELINES + 1;
    assert_eq!(
        insert(next, actor, true),
        (Some(((1, 10), true)), vec![], 1)
    );
    assert_eq!(insert(next + 1, None, false), (None, vec![1], 0));
    // Late copies of the old view do not bring it back, not even when nothing else is left.
    for seq in next + 2..next + 2 + 2 * BASELINES {
        assert_eq!(insert(seq, actor, true), (None, vec![], 0), "{seq}");
    }
}

#[test]
fn an_entity_deferred_since_before_its_spawn_was_acknowledged_stays() {
    let mut history = Baselines::default();
    let mut remote = Interpolated::default();
    let actor = Some((1, 10));
    for seq in 1..=2 * BASELINES {
        let mut view = Frame::<u32, Actor, Actor, 32, 0>::default();
        // The spawn arrives, and the later views build on one that did not have it.
        view.units.entities[0] = actor.filter(|_| seq == 1);
        view.units.stale[0] = seq != 1;
        assert!(history.insert(Baseline {
            seq: seq as u16,
            tick: seq as Tick,
            view,
            acknowledged: false,
            last_event: None
        }));
        remote.sample(&history, seq as f64, Bounds::default());
        let seen = remote.units[0].as_ref().map(|unit| unit.entity);
        assert_eq!((seen, remote.despawned.len()), (actor, 0), "{seq}");
    }
}
