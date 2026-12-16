#![allow(clippy::disallowed_methods)] // a client shell, not rules: float motion and the wall clock are fine here

//! A tiny networked game: one dedicated server, two windowed clients, one cube each.
//!
//! ```text
//! cargo run -p amper_client --features net-server --example net_game -- server [addr]
//! cargo run -p amper_client --features net-server --example net_game -- client [addr]
//! cargo run -p amper_client --features net-server --example net_game -- --selftest
//! ```
//!
//! ## What runs where
//!
//! The server is headless: it owns the [`World`] and steps it at 60 Hz, and it never draws
//! anything. Each client keeps its own copy of the same `World` and predicts only its own
//! seat: [`MatchLink`] samples the keys for the tick it is about to simulate, sends the
//! direction to the server and steps the local copy at once, so the cube moves on the frame
//! the key is pressed rather than a round trip later.
//!
//! The server is still the authority. A snapshot carries the exact state of the client's own
//! seat; the client compares it with what it predicted, and if they differ it restores the
//! server's state and replays the inputs it has not had answered yet. In this game a cube
//! depends on nothing but its own input, so that replay lands exactly where the server is.
//!
//! What a client receives is in [`rules::Replicator`]: the sender puts one [`rules::Player`] unit in
//! each snapshot for every seat *except* the recipient's, so each client draws its own seat
//! from prediction and the other seat from the network. The other cube is drawn a few ticks
//! behind the newest snapshot, interpolating between the two samples around the render tick
//! ([`rules::Player::motion`]), which is what makes it look smooth at 60 Hz.
//!
//! ## The join handshake
//!
//! `amper_net` carries the match, not the lobby. The server picks a seat and the client has
//! to learn it before it can predict, so the two ends exchange a few control frames over the
//! reliable control stream ([`JoinProtocol`]):
//!
//! 1. `Join` — sent as soon as the transport opens.
//! 2. `Welcome { seat }` — the server's answer. It holds the seat aside but does not attach
//!    it, so the match sends no keyframe until the client is polling it.
//! 3. `Ready` — sent once the client's [`ClientSession`](amper_net::client::ClientSession)
//!    exists. The server attaches the seat and the match takes over from there.
//!
//! [`Join`] runs the client half: it sends `Join`, waits for `Welcome`, and keeps every
//! message that arrived meanwhile with its arrival age, so the session it hands the
//! connection to sees the first keyframe. [`SeatHost`] runs the server half: it holds a seat
//! for each `Join`, queues the `Welcome`, and sends it once the transport poll has returned,
//! because [`ServerMatch::poll`] borrows the transport for its callbacks.
//!
//! [addr] defaults to `127.0.0.1:4433`. The server prints its address and the SHA-256 of its
//! dev certificate; `client` reads that same hash from the server's `/cert-hash` route with
//! [`ConnectConfig::with_dev_certificate`] and pins it, which is how a self-signed development
//! certificate is trusted without a CA.

mod rules;

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    input::ActionId,
    net::{LinkState, MatchLink, MatchView, RemoteTransport, Sample, transport},
    render::{Lighting, Look, ModelId, primitives},
};
use amper_core::{Rules, Seat, Vec2};
use amper_net::{
    client::Join,
    frame::Entity,
    replicate::SessionConfig,
    server::{SeatHost, ServerMatch},
    transport::{
        CertificateConfig, Channel, ConnectConfig, ControlPolicy, JoinProtocol, QuicServer,
        ServerConfig, ServerEvent,
    },
};
use rules::{Held, OTHERS, Replicator, SEATS, World};
use std::{
    f32::consts::FRAC_PI_4,
    net::{Ipv4Addr, SocketAddr},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Where the server listens, and where the clients look, when no address is given.
const DEFAULT_ADDR: &str = "127.0.0.1:4433";

/// The control frames of a join, as `[version, kind]` in front of every frame: `Join`,
/// `Welcome { seat }` and `Ready`. The transport's `ControlPolicy` admits a connection on its
/// first frame when the kind is `Join`.
const JOIN: JoinProtocol = JoinProtocol::new(1, 1, 2, 3);

/// How long a client waits for the transport to open and the seat to arrive.
const JOIN_TIMEOUT: Duration = Duration::from_secs(5);
/// The sleep between polls while the handshake is in flight: short enough to feel instant,
/// long enough not to spin a core.
const HANDSHAKE_POLL: Duration = Duration::from_millis(2);
/// How long the `/cert-hash` request may take.
const CERT_HASH_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the self-test lets the whole match run before it gives up.
const SELFTEST_TIMEOUT: Duration = Duration::from_secs(20);
/// How long each self-test client holds its direction before it lets go.
const SELFTEST_HOLD: Duration = Duration::from_millis(1500);
/// How long the self-test waits after letting go, so the server and the interpolation settle.
const SELFTEST_SETTLE: Duration = Duration::from_millis(400);
/// How far a self-test client's own cube may differ from the server's, in metres.
const SELFTEST_LOCAL_ERROR: f32 = 0.5;
/// How far an interpolated remote cube may lag the server's position, in metres.
const SELFTEST_REMOTE_ERROR: f32 = 1.0;
/// How far a cube must have moved for the self-test to call it moving.
const SELFTEST_MOVED: f32 = 0.3;

// Models are named by ids the game picks; these two are the shapes this example submits.
const GROUND: ModelId = ModelId(1);
const CUBE: ModelId = ModelId(2);
const ARENA: f32 = 24.0;
const GROUND_COLOUR: [f32; 3] = [0.24, 0.27, 0.30];
/// One colour per seat, so the two cubes are easy to tell apart.
const COLOURS: [[f32; 3]; SEATS] = [[0.20, 0.85, 0.60], [0.95, 0.55, 0.20]];

/// The one match the server steps, with room for every other seat's unit per snapshot.
type Authority = ServerMatch<World, Replicator, OTHERS, 0>;
/// The same match seen from one client.
type Link = MatchLink<World, Replicator, OTHERS, 0>;

fn main() {
    if let Err(error) = run() {
        eprintln!("net_game: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr = args.get(1).map_or(DEFAULT_ADDR, String::as_str);
    match args.first().map(String::as_str) {
        Some("server") => server(addr.parse()?),
        Some("client") => client(addr.to_owned()),
        Some("--selftest") => selftest(),
        _ => {
            eprintln!(
                "usage: net_game server [addr]\n       net_game client [addr]\n       \
                 net_game --selftest"
            );
            Ok(())
        }
    }
}

// ---------------------------------------------------------------- server mode

/// `server`: a headless dedicated server. It prints its address, then every join and leave.
fn server(bind: SocketAddr) -> Result<(), Error> {
    let mut server = Server::bind(bind)?;
    println!(
        "net_game: dedicated server listening on {}",
        server.address()
    );
    if let Some(hash) = server.cert_hash() {
        println!(
            "net_game: dev certificate SHA-256 {}",
            hash.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
    }
    println!("net_game: run this twice for two players:");
    println!(
        "  cargo run -p amper_client --features net-server --example net_game -- client {}",
        server.address()
    );
    if server.address().ip().is_unspecified() {
        println!(
            "net_game: bound to every interface; a client on another machine dials this host's \
             address and port {}",
            server.address().port()
        );
    }
    loop {
        server.pump();
        server.wait();
    }
}

/// One match on a real transport, with the join handshake in front of it.
struct Server {
    transport: QuicServer,
    config: SessionConfig,
    world: Authority,
    /// Seats promised to connections between `Join` and `Ready`, and their queued answers.
    seats: SeatHost,
    start: Instant,
}

impl Server {
    fn bind(bind: SocketAddr) -> Result<Self, Error> {
        let policy = ControlPolicy::without_chat(JOIN.join);
        let transport =
            QuicServer::bind(ServerConfig::new(bind, CertificateConfig::dev(), policy))?;
        let config = rules::session_config();
        // The match runs from the server's first tick, so a client that joins late starts
        // from a keyframe at whatever tick the match has reached.
        let world = Authority::new(
            World::new(&(), 1),
            Replicator,
            config.protocol.generation,
            SEATS,
            Duration::ZERO,
        );
        Ok(Self {
            transport,
            config,
            world,
            seats: SeatHost::new(JOIN, SEATS),
            start: Instant::now(),
        })
    }

    fn address(&self) -> SocketAddr {
        self.transport.local_addr()
    }

    fn cert_hash(&self) -> Option<[u8; 32]> {
        self.transport.cert_hash()
    }

    fn world(&self) -> &World {
        self.world.world()
    }

    /// Poll the transport, answer the handshake and step the match at 60 Hz.
    fn pump(&mut self) {
        let now = self.start.elapsed();
        let config = self.config;
        let Self {
            transport,
            world,
            seats,
            ..
        } = self;
        world.poll(transport, now, |authority, conn, event| match event {
            ServerEvent::Opened { peer } => println!("net_game: {peer} connected"),
            ServerEvent::Frame(Channel::Control, frame) if seats.is_join(frame) => {
                if let Some(seat) = seats.join(authority, conn) {
                    println!("net_game: {conn:?} offered seat {seat}");
                }
            }
            ServerEvent::Frame(Channel::Control, frame) if seats.is_ready(frame) => {
                let Some(seat) = seats.ready(conn) else {
                    return;
                };
                // The client's session is polling now: the match owns the seat from this
                // tick, and the keyframe it sends first is kept by the client's handover.
                match authority.attach(conn, seat, config, now) {
                    Ok(previous) => {
                        seats.replaced(previous);
                        println!("net_game: seat {seat} joined ({conn:?})");
                    }
                    Err(error) => {
                        println!("net_game: {conn:?} could not take seat {seat}: {error:?}");
                    }
                }
            }
            ServerEvent::Closed(_) => match seats.forget(conn) {
                Some(seat) => println!("net_game: seat {seat} left ({conn:?})"),
                None => println!("net_game: {conn:?} closed before joining"),
            },
            _ => {}
        });
        // Replies go out after the poll: `world.poll` borrows the transport for its callbacks.
        for (conn, error) in seats.flush(transport) {
            println!("net_game: could not answer {conn:?}: {error}");
        }
        world.advance(transport, now);
    }

    /// Sleep until the match's next tick is due, or a few milliseconds for transport IO.
    fn wait(&self) {
        let wait = self
            .world
            .next_deadline()
            .saturating_sub(self.start.elapsed());
        std::thread::sleep(wait.clamp(Duration::from_millis(1), Duration::from_millis(8)));
    }
}

// ---------------------------------------------------------------- client mode

/// `client`: open a window and join the match.
fn client(authority: String) -> Result<(), Error> {
    app::run(
        AppConfig {
            title: "Amper Net Game",
            settings_key: "amper-net-game",
            ..AppConfig::default()
        },
        move |cx| NetGame::new(cx, &authority),
    );
    Ok(())
}

struct NetGame {
    link: Link,
    movement: ActionId,
    state: LinkState,
}

impl NetGame {
    fn new(cx: &mut InitCx<'_>, authority: &str) -> Result<Self, Error> {
        let config = ConnectConfig::new(authority).with_dev_certificate(CERT_HASH_TIMEOUT)?;
        // The server names the seat in `Welcome`, so the session is built from it there.
        let link = Link::join(
            &config,
            RemoteTransport::Auto,
            JOIN,
            &[],
            JOIN_TIMEOUT,
            rules::session,
        )?;
        let seat = link
            .session()
            .predictor()
            .expect("a joined link predicts its seat")
            .seat();
        println!("net_game: {authority} admitted this client as seat {seat}");

        // A cube and a ground plane, the same shapes `lit_scene` draws.
        cx.render.register_model(GROUND, primitives::plane());
        cx.render.register_model(CUBE, primitives::cuboid());
        for model in [GROUND, CUBE] {
            cx.render
                .set_material_module(model, primitives::lit_material([1.0, 1.0, 1.0]));
        }
        cx.render.set_clear_color([0.03, 0.05, 0.08, 1.0]);
        cx.render.set_lighting(&Lighting {
            sun_direction: Vec3::new(0.45, -1.0, -0.35).normalize(),
            sun_color: [1.0, 0.95, 0.88],
            sun_intensity: 0.9,
            ambient: [0.18, 0.20, 0.25],
        });

        // WASD and the arrow keys are two bindings of one movement axis. A game would ship
        // the same file as data; the example embeds it so it runs from anywhere.
        cx.input.load_actions(&DataPath::from_bytes(
            "net_game/actions.json",
            include_bytes!("actions.json").as_slice(),
            0,
        ))?;
        println!("net_game: WASD or the arrow keys move your cube");

        let state = link.state();
        Ok(Self {
            link,
            movement: cx.input.action("move"),
            state,
        })
    }
}

impl Game for NetGame {
    fn simulate(&mut self, cx: &mut SimCx<'_>) {
        // `simulate` is the only place the frame loop meets the network: it samples the
        // keys, predicts the local seat, sends input and reconciles with new snapshots.
        let axis = cx.input.state().axis(self.movement);
        self.link.simulate(cx, &mut |_| Sample {
            held: Held {
                x: (axis.x * 127.0).round() as i8,
                z: (axis.y * 127.0).round() as i8,
            },
            // This game has no presses or requests, so those streams stay empty.
            press: None,
            request: None,
        });
        let state = self.link.state();
        if state != self.state {
            self.state = state;
            match state {
                LinkState::Live => println!("net_game: live"),
                LinkState::Ended(result) => println!("net_game: match ended: {result:?}"),
                other => println!("net_game: {other:?}"),
            }
        }
    }

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let ground = Affine3A::from_scale_rotation_translation(
            Vec3::new(ARENA, 1.0, ARENA),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        cx.scene.mesh(GROUND, ground, &look(GROUND_COLOUR));

        // A fixed oblique view of the whole arena: this example is about the network, not
        // about the camera.
        let [width, height] = cx.size.map(|value| value.max(1));
        let aspect = width as f32 / height as f32;
        cx.camera.set_matrices(
            rh::view::look_at_mat4(Vec3::new(0.0, 15.0, 13.0), Vec3::ZERO, Vec3::Y),
            rh::proj::directx::perspective(FRAC_PI_4, aspect, 0.1, 100.0),
        );
        draw(&self.link.view(), cx);
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

/// Draw the predicted local seat and the replicated other seat.
fn draw(view: &MatchView<'_, World, Replicator, OTHERS, 0>, cx: &mut PresentCx<'_>) {
    if let Some(local) = &view.local {
        // The local cube comes from the predictor, blended between the last two ticks so it
        // moves smoothly even on a frame that stepped no tick.
        let position =
            local.prev.position() * (1.0 - local.frac) + local.curr.position() * local.frac;
        cube(cx, position, COLOURS[usize::from(local.seat)]);
    }
    for unit in view.remote.units.iter().flatten() {
        let Some(motion) = unit.motion else { continue };
        // `fill` numbers a seat's unit with the seat plus one, so id - 1 is the seat.
        let seat = unit.entity.net_id() as usize - 1;
        cube(cx, motion.position, COLOURS[seat]);
    }
}

fn cube(cx: &mut PresentCx<'_>, position: Vec2, colour: [f32; 3]) {
    let transform = Affine3A::from_scale_rotation_translation(
        Vec3::splat(0.8),
        Quat::IDENTITY,
        Vec3::new(position.x, 0.4, position.y),
    );
    cx.scene.mesh(CUBE, transform, &look(colour));
}

/// The instance colour a shape is drawn with.
fn look(color: [f32; 3]) -> Look {
    Look {
        color,
        ..Look::default()
    }
}

// ---------------------------------------------------------------- the headless self-test

/// `--selftest`: a real server and two real clients on loopback, then the checks.
///
/// The clients own no window and no frame loop, so they drive [`ClientSession`] directly.
/// That is the same call [`MatchLink::simulate`] makes for a window, minus the shell.
fn selftest() -> Result<(), Error> {
    // Port 0: the operating system picks a free one, so the test never collides with a
    // server someone started by hand.
    let mut server = Server::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    let authority = server.address().to_string();
    println!("selftest: server on {authority}");

    let (sender, receiver) = mpsc::channel();
    // One thread per client. Each holds a different direction so the two cubes tell the
    // two seats apart.
    for direction in [(127, 0), (0, 127)] {
        let authority = authority.clone();
        let sender = sender.clone();
        std::thread::spawn(move || {
            let report = selftest_client(&authority, direction);
            let _ = sender.send(report);
        });
    }
    drop(sender);

    // Keep the server stepping until both clients have finished, or the test times out.
    let mut reports: Vec<ClientReport> = Vec::with_capacity(SEATS);
    let deadline = Instant::now() + SELFTEST_TIMEOUT;
    while reports.len() < SEATS && Instant::now() < deadline {
        server.pump();
        while let Ok(report) = receiver.try_recv() {
            reports.push(report?);
        }
        server.wait();
    }
    if reports.len() < SEATS {
        return Err(format!(
            "selftest: only {} of {SEATS} clients finished",
            reports.len()
        )
        .into());
    }

    // With both clients at rest, the server's positions are the answer to check against.
    let mut failed = false;
    for report in &reports {
        let other = (0..SEATS as Seat)
            .find(|seat| *seat != report.seat)
            .expect("a two-seat match has another seat");
        let server_local = server.world().position(report.seat);
        let server_remote = server.world().position(other);
        let local_error = (report.local - server_local).length();
        println!(
            "selftest: seat {} predicted ({:.2}, {:.2}), server ({:.2}, {:.2}): {:.3} m apart",
            report.seat,
            report.local.x,
            report.local.y,
            server_local.x,
            server_local.y,
            local_error
        );
        if local_error > SELFTEST_LOCAL_ERROR {
            println!(
                "selftest: FAIL seat {} predicted too far from the server",
                report.seat
            );
            failed = true;
        }
        if (report.local - rules::spawn(report.seat)).length() < SELFTEST_MOVED {
            println!("selftest: FAIL seat {}'s own cube never moved", report.seat);
            failed = true;
        }
        match report.remote {
            Some((seat, position)) if seat == other => {
                let error = (position - server_remote).length();
                println!(
                    "selftest: seat {} sees seat {seat} at ({:.2}, {:.2}), server ({:.2}, {:.2}): \
                     {error:.3} m apart",
                    report.seat, position.x, position.y, server_remote.x, server_remote.y
                );
                if error > SELFTEST_REMOTE_ERROR {
                    println!(
                        "selftest: FAIL seat {}'s remote cube lags the server too far",
                        report.seat
                    );
                    failed = true;
                }
                if (position - rules::spawn(other)).length() < SELFTEST_MOVED {
                    println!(
                        "selftest: FAIL seat {} never saw seat {other} move",
                        report.seat
                    );
                    failed = true;
                }
            }
            Some((seat, _)) => {
                println!(
                    "selftest: FAIL seat {} received seat {seat}, expected {other}",
                    report.seat
                );
                failed = true;
            }
            None => {
                println!(
                    "selftest: FAIL seat {} never received the other seat",
                    report.seat
                );
                failed = true;
            }
        }
    }
    if failed {
        return Err("selftest: the clients disagree with the server".into());
    }
    println!("selftest: ok: both clients saw both seats move and agreed with the server");
    Ok(())
}

/// What one headless client observed when it stopped holding its direction.
struct ClientReport {
    seat: Seat,
    /// Where the client's own seat was, from its predictor.
    local: Vec2,
    /// The other seat and where interpolation put it.
    remote: Option<(Seat, Vec2)>,
}

/// Join, hold `direction` for a while, let go, then report what the client sees.
fn selftest_client(authority: &str, direction: (i8, i8)) -> Result<ClientReport, Error> {
    // The same join a windowed client runs, driven by hand instead of by a frame loop.
    let config = ConnectConfig::new(authority).with_dev_certificate(CERT_HASH_TIMEOUT)?;
    let mut join = Join::new(transport::connect(&config), JOIN);
    let seat = join.wait(JOIN_TIMEOUT)?;
    let mut session = rules::session(seat);
    // `ready` answers the seat and hands over everything that arrived before the session
    // existed; the first keyframe is waiting in there.
    let mut transport = join.ready()?;
    let start = Instant::now();
    let mut live_at: Option<Duration> = None;
    loop {
        let now = start.elapsed();
        if now > SELFTEST_TIMEOUT / 2 {
            return Err(format!("selftest: seat {seat} never settled").into());
        }
        // The session is live once the keyframe has arrived and the predictor knows which
        // tick the server is on. Before that there is nothing to predict from.
        let live = session
            .predictor()
            .is_some_and(|predictor| predictor.authoritative_tick().is_some());
        if live {
            live_at.get_or_insert(now);
        }
        let held = if live_at.is_some_and(|at| now < at + SELFTEST_HOLD) {
            Held {
                x: direction.0,
                z: direction.1,
            }
        } else {
            // Let go: the server stops the cube where it is, and the interpolation has time
            // to catch up before the report is read.
            Held::default()
        };
        session.frame(
            transport.as_mut(),
            now,
            |_| Sample {
                held,
                press: None,
                request: None,
            },
            |_| {},
        );
        if live_at.is_some_and(|at| now >= at + SELFTEST_HOLD + SELFTEST_SETTLE) {
            break;
        }
        std::thread::sleep(HANDSHAKE_POLL);
    }

    let local = session
        .predictor()
        .expect("an admitted client predicts its seat")
        .current()
        .position();
    let mut remote = None;
    for unit in session.remote().units.iter().flatten() {
        if let Some(motion) = unit.motion {
            remote = Some((unit.entity.net_id() as Seat - 1, motion.position));
        }
    }
    println!(
        "selftest: seat {seat} finished, local ({:.2}, {:.2})",
        local.x, local.y
    );
    Ok(ClientReport {
        seat,
        local,
        remote,
    })
}
