#[path = "rules.rs"]
pub(super) mod rules;

use amper_assets::{AssetEvent, Assets, FileState};
use amper_client::{DataRoot, Error, net::Sample};
use amper_core::Rules;
use amper_net::{
    client::{Join, JoinState, JoinTiming},
    flow::{Event, Flow, Lobby, Member, Party, Progress, Slot, State},
    server::{SeatHost, ServerMatch},
    status::Compat,
    transport::{
        self, CertificateConfig, Channel, ConnectConfig, ControlPolicy, JoinProtocol, QuicServer,
        ServerConfig, ServerEvent, ServerTransport,
    },
};
use rules::{OTHERS, Replicator, SEATS, World};
use std::time::{Duration, Instant};

const JOIN: JoinProtocol = JoinProtocol::new(1, 1, 2, 3);
#[allow(clippy::disallowed_methods, reason = "wall clock for the join timeout")]
fn wait_for<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    for _ in 0..30000 {
        if let Some(v) = poll() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "loopback timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("loopback timed out")
}

#[derive(Default)]
struct Player {
    flow: Flow,
}
impl Player {
    fn send(&mut self, event: Event) {
        assert!(self.flow.send(event));
    }
}

fn party() -> Party {
    let mut guests = super::live::Guests::new();
    guests.invite();
    guests.respond(true);
    let roster = super::live::social(&mut guests.rin).party.unwrap();
    let members: Vec<_> = roster
        .members
        .into_iter()
        .enumerate()
        .map(|(i, (name, _))| Member {
            id: (i + 1) as _,
            name,
        })
        .collect();
    Party {
        leader: members.iter().find(|m| m.name == roster.leader).unwrap().id,
        members,
    }
}

fn lobby(party: &Party) -> Lobby {
    Lobby {
        host: 1,
        countdown: None,
        slots: party
            .members
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, m)| Slot {
                team: ["A", "B"][i].into(),
                faction: ["Dawn", "Tide"][i].into(),
                player: Some(m),
                ai: false,
                ready: true,
            })
            .collect(),
    }
}

fn load(players: &mut [Player], player: u64) -> Result<(), Error> {
    let installed = std::env::current_exe()?.with_file_name("assets");
    // Cargo supplies the project directory at launch during development.
    let root = DataRoot::new(if installed.is_dir() {
        installed
    } else {
        std::env::var_os("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_default()
            .join("assets")
    });
    let mut assets = Assets::new(root.clone());
    let mut step = |task: &str, done| {
        for client in players.iter_mut() {
            client.send(Event::Progress(
                player,
                Progress {
                    task: task.into(),
                    done,
                    total: Some(2),
                },
            ));
        }
    };
    step("Interface font", 0);
    let font = assets.request_file(root.path("Inter-Regular.ttf"));
    wait_for(|| {
        assets.poll(|_| {});
        match assets.file(font) {
            FileState::Loading => None,
            FileState::Ready(bytes) if !bytes.is_empty() => Some(Ok(())),
            other => Some(Err(format!("font unavailable: {other:?}"))),
        }
    })?;
    step("Arena model", 1);
    let id = assets.request("bobbin.glb")?;
    wait_for(|| {
        let mut finished = None;
        assets.poll(|event| match event {
            AssetEvent::Ready { id: asset, .. } if asset == id => finished = Some(Ok(())),
            AssetEvent::Failed { error, .. } => finished = Some(Err(error.to_string())),
            _ => {}
        });
        finished
    })?;
    step("Arena model", 2);
    for client in players {
        client.send(Event::Loaded(player));
    }
    Ok(())
}

#[allow(clippy::disallowed_methods, reason = "wall clock for the network pump")]
pub fn play(headless: bool, link: &super::Link, finish: [f32; 2]) -> Result<(), Error> {
    let party = party();
    let compat = Compat {
        protocol: 1,
        fingerprint: [3; 32],
    };
    let mut server = QuicServer::bind(ServerConfig::new(
        "127.0.0.1:0".parse()?,
        CertificateConfig::dev(),
        ControlPolicy::without_chat(JOIN.join).with_compat(compat),
    ))?;
    let mut dial = ConnectConfig::new(server.local_addr().to_string());
    dial.cert_hash = server.cert_hash();
    let mut players = [Player::default(), Player::default()];
    for (index, p) in players.iter_mut().enumerate() {
        p.send(Event::Guest);
        p.send(Event::Accepted(party.clone()));
        p.send(Event::Lobby(lobby(&party)));
        assert_eq!(p.flow.party().unwrap().members[index].id, index as u64 + 1);
        p.send(Event::Check(Duration::from_secs(15)));
        p.send(Event::Accept);
    }
    let config = rules::session_config();
    let mut world = ServerMatch::<World, Replicator, OTHERS, 0>::new(
        World::new(&(), 1),
        Replicator,
        config.protocol.generation,
        SEATS,
        Duration::ZERO,
    );

    world.world_mut().finish = Some(finish);
    world.set_first_step_keyframe(true);
    let mut timers = Vec::new();
    let mut seats = SeatHost::new(JOIN, SEATS);
    let mut sessions = Vec::new();
    let mut joined = Vec::new();
    let start = Instant::now();
    for p in &mut players {
        p.send(Event::Connect(Progress {
            task: "Reserving seats".into(),
            done: 0,
            total: Some(2),
        }));
        let timer = JoinTiming::start();
        let mut join = Join::new(transport::connect(&dial), JOIN)
            .with_compat(compat)
            .with_timing(timer.clone());
        let seat = wait_for(|| {
            server.poll(&mut |conn, event| {
                if let ServerEvent::Frame(Channel::Control, frame) = event {
                    assert!(seats.is_join(frame));
                    seats.join(&world, conn).unwrap();
                }
            });
            assert!(seats.flush(&mut server).is_empty());
            match join.poll().unwrap() {
                JoinState::Seat(s) => Some(s),
                JoinState::Closed(close) => panic!("{close:?}"),
                _ => None,
            }
        });
        assert_eq!(world.world().position(seat), rules::spawn(seat));
        p.send(Event::Connect(Progress {
            task: "Entering arena".into(),
            done: 1,
            total: Some(2),
        }));
        joined.push(seat);
        let mut session = rules::session(seat);
        session.track_join(timer.clone());
        timers.push(timer);
        sessions.push((session, join));
    }
    let mut active = Vec::new();
    for (session, join) in sessions {
        active.push((session, join.ready()?));
    }
    let mut pump = |moves: [[i8; 2]; 2]| {
        let now = start.elapsed();
        world.poll(&mut server, now, |authority, conn, event| {
            if let ServerEvent::Frame(Channel::Control, frame) = event
                && seats.is_ready(frame)
            {
                let seat = seats.ready(conn).unwrap();
                authority.attach(conn, seat, config, now).unwrap();
            }
        });
        world.advance(&mut server, now);
        let mut live = true;
        for ((session, link), input) in active.iter_mut().zip(moves) {
            session.frame(
                link.as_mut(),
                now,
                |_| Sample {
                    held: rules::Held {
                        x: input[0],
                        z: input[1],
                    },
                    press: None,
                    request: None,
                },
                |_| {},
            );
            live &= session
                .remote()
                .units
                .iter()
                .flatten()
                .any(|u| u.motion.is_some())
                && session
                    .predictor()
                    .is_some_and(|p| p.authoritative_tick().is_some());
        }
        if !live {
            return None;
        }
        let session = &active[0].0;
        let local = session.predictor()?.current().position();
        let remote = session
            .remote()
            .units
            .iter()
            .flatten()
            .find_map(|u| u.motion)?
            .position;
        let winner = outcome(world.world(), &joined);
        Some(([local, remote], winner, world.world().tick()))
    };
    let (mut positions, mut winner, mut tick) = wait_for(|| pump([[0; 2]; 2]));
    for timer in &timers {
        timer.match_started();
    }
    for p in &mut players {
        p.send(Event::BeginLoad(party.members.clone()));
    }
    for (member, timer) in party.members.clone().into_iter().zip(&timers) {
        load(&mut players, member.id)?;
        timer.assets_loaded();
    }

    let deadline = start.elapsed() + Duration::from_secs(90);
    for frame in 0..6000 {
        let moves = {
            let race = link.lock().unwrap();
            if race.quit {
                return Ok(());
            }
            race.moves
        };
        if let Some(next) = pump(moves) {
            (positions, winner, tick) = next;
        }
        link.lock().unwrap().players = Some(positions.map(|p| [p.x, p.y]));
        if frame == 0 {
            for (timer, player) in timers.iter().zip(&players) {
                assert_eq!(player.flow.state(), &State::InMatch);
                timer.frame_drawn();
                assert!(timer.report().first_frame.is_some());
            }
            if headless {
                println!("First frame {positions:?}");
                break;
            }
        }
        if let Some(winner) = winner {
            link.lock().unwrap().end = Some(match winner {
                Some(seat) => format!("{} wins! Enter to replay", party.members[seat].name),
                None => "Draw! Enter to replay".into(),
            });
            break;
        }
        if tick >= RACE_TICKS {
            break;
        }
        if start.elapsed() >= deadline {
            return Err("Race stopped receiving simulation ticks".into());
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    if winner.is_none() {
        link.lock().unwrap().end = Some("Time up! Enter to replay".into());
    }
    for p in &mut players {
        p.send(Event::MatchEnded);
        assert_eq!(p.flow.party(), Some(&party));
    }
    Ok(())
}

const RACE_TICKS: u32 = 3600;

fn outcome(world: &World, joined: &[amper_core::Seat]) -> Option<Option<usize>> {
    let arrival =
        |i: usize| world.arrivals[usize::from(joined[i])].filter(|&tick| tick <= RACE_TICKS);
    match (arrival(0), arrival(1)) {
        (None, None) => None,
        (Some(a), Some(b)) if a == b => Some(None),
        (Some(a), Some(b)) if b < a => Some(Some(1)),
        (Some(_), _) => Some(Some(0)),
        (None, Some(_)) => Some(Some(1)),
    }
}

#[test]
fn catch_up_preserves_first_arrival() {
    use amper_net::{
        client::input::InputPacket,
        header::{Ack, InputHeader},
        transport::{MAX_DATAGRAM, MemServer},
    };

    let config = rules::session_config();
    for (delay, expected) in [(0, Some(0)), (1, None), (2, Some(1))] {
        let mut world = World::new(&(), 1);
        world.finish = Some([0., 0.]);
        // Walk to just outside the centre cell. Rin enters at -0.5 on
        // tick 48 plus her delay. Kai must pass +0.5, so enters on 49.
        let moves = [rules::Held { x: 127, z: 0 }, rules::Held { x: -127, z: 0 }];
        for tick in 1..=47 {
            let mut inputs = moves;
            if tick <= delay {
                inputs[0] = rules::Held::default();
            }
            world.step(&inputs, &mut Vec::new());
        }
        let mut server = MemServer::for_attached_sessions();
        let mut authority = ServerMatch::<World, Replicator, OTHERS, 0>::new(
            world,
            Replicator,
            config.protocol.generation,
            SEATS,
            Duration::ZERO,
        );
        let mut clients = Vec::new();
        for (seat, held) in moves.into_iter().enumerate() {
            let (conn, client) = server.connect_attached();
            clients.push(client);
            authority
                .attach(conn, seat as u8, config, Duration::ZERO)
                .unwrap();
            let packet = InputPacket::<_, (), ()> {
                header: InputHeader {
                    seq: 1,
                    ack: Ack { seq: 0, bits: 0 },
                    tick: 49,
                    count: 3,
                    stamp: None,
                    sampled: true,
                },
                held: [held; 3].into_iter().collect(),
                presses: Default::default(),
                requests: Default::default(),
            };
            let mut bytes = [0; MAX_DATAGRAM];
            let len = packet
                .write(&mut bytes, config.protocol, &config.wire)
                .unwrap();
            assert!(authority.receive(Duration::ZERO, conn, &ServerEvent::Datagram(&bytes[..len])));
        }
        assert_eq!(authority.advance(&mut server, Duration::from_millis(34)), 3);
        assert_eq!(outcome(authority.world(), &[0, 1]), Some(expected));
        assert_eq!(
            outcome(authority.world(), &[1, 0]),
            Some(expected.map(|i| 1 - i))
        );
    }
}

#[test]
fn catch_up_ignores_arrivals_after_the_deadline() {
    let mut world = World::new(&(), 1);
    world.arrivals[0] = Some(RACE_TICKS + 1);
    assert_eq!(outcome(&world, &[0, 1]), None);
    world.arrivals[1] = Some(RACE_TICKS);
    assert_eq!(outcome(&world, &[0, 1]), Some(Some(1)));
}

#[test]
fn match_publishes_a_win_at_the_first_spawn() {
    let link = super::Link::default();
    let spawn = rules::spawn(0);
    play(false, &link, [spawn.x, spawn.y]).unwrap();
    assert_eq!(
        link.lock().unwrap().end.as_deref(),
        Some("Rin wins! Enter to replay")
    );
}
