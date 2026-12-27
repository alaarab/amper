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
