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
