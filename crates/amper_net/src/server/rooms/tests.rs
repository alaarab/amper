use super::*;
use crate::{
    header::Protocol,
    replicate::{Recipient, Replicate, SequencedInput, SessionConfig, Source},
    server::{ServerLoop, ServerMatch},
    transport::{MemServer, Received, Transport},
};
use amper_core::{Rules, Tick, wire::WireCx};
use std::{sync::Arc, time::Duration};

/// A match that ends at tick 40, or panics on purpose at `faulty`.
#[derive(Default)]
struct Duel {
    tick: Tick,
    faulty: Option<Tick>,
}

const LAST: Tick = 40;

impl Rules for Duel {
    type Config = ();
    type Input = ();
    type Event = ();
    fn new(_: &(), _: u64) -> Self {
        Self::default()
    }
    fn step(&mut self, _: &[()], _: &mut Vec<()>) {
        self.tick += 1;
        assert!(self.faulty != Some(self.tick), "duel broke on purpose");
    }
    fn tick(&self) -> Tick {
        self.tick
    }
    fn hash(&self) -> u64 {
        self.tick.into()
    }
}

struct Network;

impl Replicate<Duel> for Network {
    type Fixed = u32;
    type Unit = ();
    type Effect = ();
    type Input = ();
    type Event = ();
    type Press = ();
    type Request = ();
    fn ended(&self, world: &Duel) -> bool {
        world.tick >= LAST
    }
    fn fill(&mut self, world: &Duel, _: Recipient, out: &mut Source<Duel, Self>) {
        out.fixed = world.tick;
    }
    fn neutral((): ()) {}
    fn input((): (), _: Option<SequencedInput<()>>, _: &[SequencedInput<()>]) {}
}

fn closed(client: &mut impl Transport) -> Option<crate::transport::Close> {
    let mut close = None;
    client.poll(&mut |event| {
        if let Received::Closed(why) = event {
            close = Some(why);
        }
    });
    close
}

#[test]
fn a_match_that_panics_closes_alone_and_its_neighbours_finish() {
    let mut net = MemServer::for_attached_sessions();
    let mut matches = ServerLoop::<Duel, Network, 0, 0>::with_capacity(3);
    matches.isolate();
    let mut clients = Vec::new();
    // The faulty match runs first, between and before others that must not notice.
    for (generation, faulty) in [(1, None), (2, Some(7)), (3, None)] {
        let (conn, client) = net.connect();
        let session = SessionConfig::new(Protocol::new(1, generation), WireCx::default());
        let world = Duel { tick: 0, faulty };
        let mut duel = ServerMatch::new(world, Network, generation, 1, Duration::ZERO);
        duel.attach(conn, 0, session, Duration::ZERO).unwrap();
        assert!(matches.insert(duel));
        clients.push((conn, client));
    }
    let mut failed = Vec::new();
    for step in 1..=60u32 {
        let now = Duration::from_secs(1) * step / 60;
        net.advance_to(now);
        matches.pump(&mut net, now, |_, _, _| {});
        for room in matches.take_failed() {
            room.close(&mut net);
            failed.push(room);
        }
    }
    let [failed] = &failed[..] else {
        panic!("one match fails, once")
    };
    assert_eq!(failed.room, 2);
    assert_eq!(failed.connections, [clients[1].0]);
    assert_eq!(failed.failure.message, "duel broke on purpose");
    assert!(failed.failure.place.as_ref().unwrap().contains("tests.rs"));
    assert!(failed.failure.backtrace.is_some());
    assert!(matches.get_mut(2).is_none());
    for generation in [1, 3] {
        let duel = matches.get_mut(generation).unwrap();
        assert_eq!(duel.ended_at(), Some(LAST));
    }
    let close = closed(&mut clients[1].1).expect("the players are told");
    assert!(close.is_room_failed());
    assert!(!closed(&mut clients[0].1).is_some_and(|c| c.is_room_failed()));
    assert!(!closed(&mut clients[2].1).is_some_and(|c| c.is_room_failed()));
}

/// A room of a game with its own host. It counts to `until`, or panics there.
struct Room {
    count: u32,
    faulty: bool,
    dropped: Option<Arc<Mutex<u32>>>,
}

impl Room {
    fn new(faulty: bool) -> Self {
        Self {
            count: 0,
            faulty,
            dropped: None,
        }
    }
    fn tick(&mut self) -> u32 {
        self.count += 1;
        assert!(!self.faulty || self.count < 5, "room broke on purpose");
        self.count
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        if let Some(dropped) = &self.dropped {
            *dropped.lock().unwrap() += 1;
            panic!("the drop breaks too");
        }
    }
}

fn two_rooms() -> Rooms<String, Room> {
    let mut rooms = Rooms::default();
    assert!(rooms.insert("bad".into(), Room::new(true)).is_ok());
    assert!(rooms.insert("good".into(), Room::new(false)).is_ok());
    for (conn, room) in [(1, "bad"), (2, "bad"), (3, "good")] {
        assert!(rooms.enter(ConnId(conn), &room.to_owned()));
    }
    rooms
}

#[test]
fn a_room_that_panics_frees_its_players_and_the_next_room_finishes() {
    let mut rooms = two_rooms();
    let mut finished = Vec::new();
    for _ in 0..20 {
        rooms.run_all(
            |_, room| room.tick(),
            |code, count| {
                if count == 20 {
                    finished.push(code.clone());
                }
            },
        );
    }
    assert_eq!(finished, ["good"]);
    let failed = rooms.take_failed();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].room, "bad");
    assert_eq!(failed[0].connections, [ConnId(1), ConnId(2)]);
    assert!(rooms.take_failed().is_empty());

    // The freed players can go straight into another room, and the code can be used again.
    assert_eq!(rooms.room_of(ConnId(1)), None);
    assert!(rooms.enter(ConnId(1), &"good".to_owned()));
    assert!(rooms.insert("bad".into(), Room::new(false)).is_ok());
    assert!(rooms.enter(ConnId(2), &"bad".to_owned()));
    assert_eq!(rooms.run(&"bad".to_owned(), Room::tick), Some(1));
    assert_eq!(rooms.room_of(ConnId(3)), Some(&"good".to_owned()));
}

#[test]
fn a_room_that_panics_again_as_it_is_dropped_is_still_contained() {
    let mut rooms = two_rooms();
    let dropped = Arc::new(Mutex::new(0));
    let bad = "bad".to_owned();
    let witness = dropped.clone();
    rooms.run(&bad, move |room| room.dropped = Some(witness));
    for _ in 0..5 {
        rooms.run(&bad, Room::tick);
    }
    assert_eq!(rooms.take_failed().len(), 1);
    assert_eq!(*lock(&dropped), 1);
    assert_eq!(rooms.run(&"good".to_owned(), Room::tick), Some(1));
}

#[test]
fn shared_state_keeps_no_half_change_and_no_poisoned_lock() {
    let lobby = Mutex::new((3, vec!["ann", "bo"]));
    let failure = edit(&lobby, |lobby| {
        lobby.0 = 2;
        lobby.1.clear();
        panic!("half way");
    })
    .map(|()| ())
    .unwrap_err();
    assert_eq!(failure.message, "half way");
    assert!(!lobby.is_poisoned());
    assert_eq!(*lobby.lock().unwrap(), (3, vec!["ann", "bo"]));

    assert!(read(&lobby, |lobby| lobby.1[9]).is_err());
    assert_eq!(edit(&lobby, |lobby| lobby.0 += 1).unwrap(), ());
    assert_eq!(read(&lobby, |lobby| lobby.0).unwrap(), 4);

    // A lock poisoned by code outside these helpers opens again too.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _held = lobby.lock().unwrap();
        panic!("elsewhere");
    }));
    assert!(lobby.is_poisoned());
    assert_eq!(read(&lobby, |lobby| lobby.0).unwrap(), 4);
    assert!(!lobby.is_poisoned());
}

#[test]
fn a_contained_call_in_a_destructor_keeps_the_first_error_whole() {
    struct Leaves;
    impl Drop for Leaves {
        fn drop(&mut self) {
            assert!(contain(|| panic!("second")).is_err());
        }
    }
    let failure = contain(|| {
        let _leaves = Leaves;
        panic!("first");
    })
    .map(|()| ())
    .unwrap_err();
    assert_eq!(failure.message, "first");
    assert!(failure.place.is_some() && failure.backtrace.is_some());
}
