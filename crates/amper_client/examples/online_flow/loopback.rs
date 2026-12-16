#[path = "gallery.rs"]
mod gallery;
#[path = "../net_game/rules.rs"]
mod rules;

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
pub fn run() -> Result<(), Error> {
    let players = play(Route::Lobby)?;
    if let Some(dir) = std::env::args_os().nth(1) {
        return gallery::capture(std::path::Path::new(&dir), &players[0].history);
    }
    Ok(())
}

fn until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(v) = poll() {
            return v;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "loopback timed out"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[derive(Default)]
struct Player {
    flow: Flow,
    history: Vec<State>,
}
impl Player {
    fn send(&mut self, event: Event) {
        assert!(self.flow.send(event));
        self.history.push(self.flow.state().clone());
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

fn lobby() -> Lobby {
    Lobby {
        host: 1,
        countdown: None,
        slots: party()
            .members
            .into_iter()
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
    let mut assets = Assets::new(DataRoot::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/art/bobbin/export"
    )));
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
    let font = assets.request_file(amper_client::DataPath::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/assets/Inter-Regular.ttf"
    )));
    until(|| {
        assets.poll(|_| {});
        match assets.file(font) {
            FileState::Loading => None,
            FileState::Ready(bytes) if !bytes.is_empty() => Some(()),
            other => panic!("font unavailable: {other:?}"),
        }
    });
    step("Arena model", 1);
    let id = assets.request("bobbin.glb")?;
    until(|| {
        let mut finished = None;
        assets.poll(|event| match event {
            AssetEvent::Ready { id: asset, .. } if asset == id => finished = Some(()),
            AssetEvent::Failed { error, .. } => panic!("{error}"),
            _ => {}
        });
        finished
    });
    step("Arena model", 2);
    for client in players {
        client.send(Event::Loaded(player));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Route {
    Lobby,
    #[cfg(test)]
    Queue,
    #[cfg(test)]
    Fallback(amper_net::flow::Code),
}

fn play(route: Route) -> Result<[Player; 2], Error> {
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
        p.history.push(p.flow.state().clone());
        p.send(Event::Guest);
        p.send(Event::Accepted(party()));
        match route {
            Route::Lobby => p.send(Event::Lobby(lobby())),
            #[cfg(test)]
            Route::Queue => p.send(Event::Queue),
            #[cfg(test)]
            Route::Fallback(code) => {
                if index == 1 {
                    p.send(Event::Join(code));
                }
                p.send(Event::Lobby(lobby()));
            }
        }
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

    world.set_first_step_keyframe(true);
    let mut timers = Vec::new();
    let mut seats = SeatHost::new(JOIN, SEATS);
    let mut sessions = Vec::new();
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
        let seat = until(|| {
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
        let mut session = rules::session(seat);
        session.track_join(timer.clone());
        timers.push(timer);
        sessions.push((session, join));
    }
    let mut active = Vec::new();
    for (session, join) in sessions {
        active.push((session, join.ready()?));
    }
    until(|| {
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
        for (session, link) in &mut active {
            session.frame(
                link.as_mut(),
                now,
                |_| Sample {
                    held: rules::Held::default(),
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
        live.then_some(())
    });
    for timer in &timers {
        timer.match_started();
    }
    for p in &mut players {
        p.send(Event::BeginLoad(party().members));
    }
    for (member, timer) in party().members.into_iter().zip(&timers) {
        load(&mut players, member.id)?;
        timer.assets_loaded();
    }
    for (i, p) in players.iter_mut().enumerate() {
        assert_eq!(p.flow.state(), &State::InMatch);
        // Draw both replicated positions into a small offscreen arena.
        let session = &active[i].0;
        let local = session.predictor().unwrap().current().position();
        let remote = session
            .remote()
            .units
            .iter()
            .flatten()
            .find_map(|u| u.motion)
            .unwrap()
            .position;
        let mut arena = [['.'; 41]; 21];
        for (pos, glyph) in [(local, '@'), (remote, '+')] {
            arena[(10. + pos.y) as usize][(20. + pos.x) as usize] = glyph;
        }
        for glyph in ['@', '+'] {
            assert!(arena.iter().flatten().any(|c| *c == glyph));
        }
        timers[i].frame_drawn();
        let report = timers[i].report();
        assert_eq!(report.compatible, report.room_joined);
        assert!(report.handshake_sent.unwrap() <= report.compatible.unwrap());
        assert!(report.ready_sent.unwrap() <= report.first_snapshot.unwrap());
        assert!(report.assets_loaded.unwrap() <= report.first_frame.unwrap());
        println!("Client {} {report:?}", i + 1);
        for row in arena {
            println!("{}", row.iter().collect::<String>());
        }
        p.send(Event::MatchEnded);
        assert_eq!(p.flow.party(), Some(&party()));
        let mut phases = Vec::new();
        for state in &p.history {
            let phase = match state {
                State::SignedOut => "signed out",
                State::Guest => "guest",
                State::Hub => "hub",
                State::Joining(_) => "join with code",
                State::Queue { .. } => "queue",
                State::Lobby(l) if l.host == 1 && l.slots.len() == SEATS => "lobby",
                State::ReadyCheck {
                    accepted: false, ..
                } => "ready check",
                State::ReadyCheck { accepted: true, .. } => "accepted",
                State::Connecting(_) => "connect",
                State::Loading(rows) if rows.len() == SEATS => "load",
                State::InMatch => "match",
                _ => panic!("unexpected {state:?}"),
            };
            if phases.last() != Some(&phase) {
                phases.push(phase);
            }
        }
        let mut expected = vec!["signed out", "guest", "hub"];
        match route {
            Route::Lobby => expected.push("lobby"),
            #[cfg(test)]
            Route::Queue => expected.push("queue"),
            #[cfg(test)]
            Route::Fallback(_) => {
                if i == 1 {
                    expected.push("join with code");
                }
                expected.push("lobby");
            }
        }
        expected.extend(["ready check", "accepted", "connect", "load", "match", "hub"]);
        assert_eq!(phases, expected);
        println!("Player {}  {}", i + 1, phases.join(" → "));
    }
    Ok(players)
}

#[test]
fn both_players_enter_the_match() {
    play(Route::Lobby).unwrap();
}

#[test]
fn queued_party_returns_together() {
    play(Route::Queue).unwrap();
}

#[test]
fn a_short_code_is_an_optional_route_into_the_lobby() {
    let code = amper_net::flow::Code::parse("K7M2").unwrap();
    play(Route::Fallback(code)).unwrap();
}
