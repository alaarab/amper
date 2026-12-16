//! The game's deterministic rules: `SEATS` seats, one position per seat.
//!
//! The same file runs on the server and inside both clients. The server owns the match
//! and steps it at 60 Hz; each client runs the same [`Rules::step`] for its own seat, one
//! tick ahead of the server, to predict where its cube is before the answer arrives.
//! Nothing here knows about sockets, windows or the wall clock, so the same config, seed
//! and inputs always give the same bits everywhere.

use amper_core::{Hasher64, Predicted, Rules, Seat, Tick, Vec2, wire::WireCx};
use amper_derive::{Delta, Wire};
use amper_net::{
    client::{
        ClientSession,
        interpolation::{Bounds, Motion},
    },
    frame::Entity,
    header::Protocol,
    replicate::{
        InputAcks, PredictReplication, Recipient, Replicate, SequencedInput, SessionConfig, Source,
        View,
    },
    slots::{NetId, QPos},
};

/// Players in one match. The example runs a server and two clients.
pub const SEATS: usize = 2;
/// The other seats a client has to draw: its replicator never receives its own.
pub const OTHERS: usize = SEATS - 1;
/// Fixed-point units per metre. Positions are `i16`, so equal integers are equal metres.
pub const SCALE: f32 = 128.0;
/// How far a full-strength input moves a cube in one tick, in fixed-point units.
const SPEED: i16 = 4;
/// The arena is a square this many metres from its centre.
const LIMIT: i16 = 8 * SCALE as i16;
/// Metres between two spawn points, on the x axis.
const SPACING: i16 = 2;

/// What one seat holds for a tick: a direction per axis, -127 to 127.
///
/// The input is small on purpose. A direction is all the client has to send, and the
/// server can repeat or neutralise it for a tick without asking anything else.
#[derive(Clone, Copy, Default, PartialEq, Eq, Delta)]
pub struct Held {
    pub x: i8,
    pub z: i8,
}

/// One seat's exact state: what a client saves before predicting and restores to
/// reconcile. Fields are fixed point and derive `Wire`, so the server can send them
/// bit-exactly; the client's prediction never drifts because of a float round trip.
#[derive(Clone, Copy, Default, Delta, Wire)]
pub struct Checkpoint {
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
    #[delta(var(4, 8, 12), abs = 16)]
    z: i16,
}

impl Checkpoint {
    /// The position in metres, for the renderer and for remote interpolation.
    pub fn position(self) -> Vec2 {
        Vec2::new(f32::from(self.x), f32::from(self.z)) / SCALE
    }
}

/// Where a seat spawns. `SEATS` points are spread evenly along x, 2 m apart.
pub fn spawn(seat: Seat) -> Vec2 {
    Vec2::new(f32::from(spawn_x(seat)), 0.0) / SCALE
}

fn spawn_x(seat: Seat) -> i16 {
    (2 * seat as i16 - (SEATS as i16 - 1)) * SPACING * SCALE as i16
}

/// Another seat's cube as a client receives it: a replicated unit with a network id.
///
/// This is what the server sends for the seats a client does not own. `motion` is the
/// pose the client draws between the two snapshot ticks around its render tick.
#[derive(Clone, Default, Delta)]
pub struct Player {
    #[delta(spawn)]
    #[delta(net_id)]
    id: NetId,
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
    #[delta(var(4, 8, 12), abs = 16)]
    z: i16,
}

impl Entity for Player {
    fn net_id(&self) -> NetId {
        self.id
    }

    fn priority(&self, _: QPos) -> f32 {
        1.0
    }

    fn motion(&self, _: Tick) -> Option<Motion> {
        Some(Motion {
            position: Checkpoint {
                x: self.x,
                z: self.z,
            }
            .position(),
            ..Motion::default()
        })
    }
}

/// The part of a snapshot every client receives: its own seat's exact state.
#[derive(Clone, Default, Delta)]
pub struct Fixed {
    local: Option<Checkpoint>,
}

// Match Math.round in the browser, including negative ties.
pub fn cell(x: f32, z: f32) -> [f32; 2] {
    [x, z].map(|v| (f64::from(amper_core::det::clamp(v, -8., 8.)) + 0.5).floor() as f32)
}

/// The authoritative world. Only movement is predicted:
/// one seat's position depends on its own input and on nothing else in the match.
pub struct World {
    tick: Tick,
    players: [Checkpoint; SEATS],
    /// The lobby race sets a goal on the server. Prediction only needs movement.
    pub finish: Option<[f32; 2]>,
    pub arrivals: [Option<Tick>; SEATS],
}

impl World {
    /// A seat's position in metres, for the server's log and the self-test.
    pub fn position(&self, seat: Seat) -> Vec2 {
        self.players[usize::from(seat)].position()
    }
}

impl Rules for World {
    type Config = ();
    type Input = Held;
    /// The example has no presentation events; `()` fills the stream with nothing.
    type Event = ();

    fn new(_: &(), _seed: u64) -> Self {
        let mut players = [Checkpoint::default(); SEATS];
        for (seat, player) in players.iter_mut().enumerate() {
            player.x = spawn_x(seat as Seat);
        }
        Self {
            tick: 0,
            players,
            finish: None,
            arrivals: [None; SEATS],
        }
    }

    fn step(&mut self, inputs: &[Held], _events: &mut Vec<()>) {
        self.tick += 1;
        for (player, input) in self.players.iter_mut().zip(inputs) {
            // Integer movement: the same bits on the server and on both clients. A full
            // strength diagonal moves a little faster than an axis, which is fine here.
            player.x = (player.x + i16::from(input.x) * SPEED / 127).clamp(-LIMIT, LIMIT);
            player.z = (player.z + i16::from(input.z) * SPEED / 127).clamp(-LIMIT, LIMIT);
        }
        // A server pump can step several times before the lobby reads the result.
        if let Some(finish) = self.finish {
            for (player, arrival) in self.players.iter().zip(&mut self.arrivals) {
                let p = player.position();
                if arrival.is_none() && cell(p.x, p.y) == finish {
                    *arrival = Some(self.tick);
                }
            }
        }
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        let mut hash = Hasher64::new();
        hash.u32(self.tick);
        for player in self.players {
            hash.u32(player.x as u32).u32(player.z as u32);
        }
        if let Some([x, z]) = self.finish {
            hash.u32(1).u32(x.to_bits()).u32(z.to_bits());
        } else {
            hash.u32(0);
        }
        for arrival in self.arrivals {
            hash.u32(u32::from(arrival.is_some()))
                .u32(arrival.unwrap_or_default());
        }
        hash.finish()
    }
}

impl Predicted for World {
    type Checkpoint = Checkpoint;
    /// No proxies, walls or other seats feed into a predicted step.
    type Context = ();

    fn capture(&self, seat: Seat, out: &mut Checkpoint) {
        *out = self.players[usize::from(seat)];
    }

    fn restore(&mut self, seat: Seat, tick: Tick, checkpoint: &Checkpoint, _: &()) {
        self.tick = tick;
        self.players[usize::from(seat)] = *checkpoint;
    }

    fn position_error(a: &Checkpoint, b: &Checkpoint) -> f32 {
        (a.position() - b.position()).length()
    }

    fn discontinuity(_: &Checkpoint, _: &Checkpoint) -> bool {
        false
    }
}

/// Turns the world into snapshots: one per client, for its seats only.
pub struct Replicator;

impl Replicate<World> for Replicator {
    type Fixed = Fixed;
    type Unit = Player;
    /// The example has no effects, events, presses or requests, so `()` fills each stream
    /// with nothing: no bits on the wire.
    type Effect = ();
    type Event = ();
    type Input = Held;
    type Press = ();
    type Request = ();

    fn fill(&mut self, world: &World, recipient: Recipient, out: &mut Source<World, Self>) {
        // The exact state of the recipient's own seat, for prediction and reconciliation.
        out.fixed = Fixed {
            local: Some(world.players[usize::from(recipient.seat)]),
        };
        // Every other seat as a unit the client draws. The network id is the seat plus
        // one: id 0 means "no entity" on the wire.
        for (seat, player) in world.players.iter().enumerate() {
            if seat != usize::from(recipient.seat) {
                out.units.push(Player {
                    id: seat as NetId + 1,
                    x: player.x,
                    z: player.z,
                });
            }
        }
    }

    /// A held input the server had to neutralise, after repeating it for a few missing ticks.
    fn neutral(_: Held) -> Held {
        Held::default()
    }

    fn input(
        held: Held,
        _press: Option<SequencedInput<()>>,
        _requests: &[SequencedInput<()>],
    ) -> Held {
        held
    }

    /// Stop counting a seat as active as soon as it lets go of the movement keys.
    fn is_neutral(held: Held) -> bool {
        held == Held::default()
    }
}

impl PredictReplication<World, OTHERS, 0> for Replicator {
    fn checkpoint(fixed: &Fixed) -> Option<&Checkpoint> {
        fixed.local.as_ref()
    }

    fn input_acks(_: &Fixed) -> InputAcks {
        InputAcks::default()
    }

    fn position(checkpoint: &Checkpoint) -> Vec2 {
        checkpoint.position()
    }

    fn context(_: &View<World, Self, OTHERS, 0>) {}
}

/// The protocol and wire dialect the server and every client agree on.
pub fn session_config() -> SessionConfig {
    SessionConfig::new(Protocol::new(1, 1), WireCx::default())
}

/// The client session for the seat the server assigns: the one thing a client needs the
/// `Welcome` for, since prediction is per seat.
pub fn session(seat: Seat) -> ClientSession<World, Replicator, OTHERS, 0> {
    ClientSession::new(
        session_config(),
        Some((World::new(&(), 1), seat, SEATS)),
        bounds(),
    )
}

/// The arena, so the client clamps extrapolated remote cubes to the ground the game has.
pub fn bounds() -> Bounds {
    let limit = f32::from(LIMIT) / SCALE;
    let limit = Vec2::new(limit, limit);
    Bounds {
        min: -limit,
        max: limit,
    }
}

#[test]
fn race_hash_distinguishes_goals_and_arrival_histories() {
    let mut world = World::new(&(), 1);
    let initial = world.hash();
    world.finish = Some([0., 0.]);
    assert_ne!(initial, world.hash());
    world.arrivals[0] = Some(1);
    let first = world.hash();
    world.arrivals[0] = Some(2);
    assert_ne!(first, world.hash());
}
