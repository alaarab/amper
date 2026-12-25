use amper_core::{Hasher64, Predicted, Rules, Seat, Tick, Vec2, wire::WireCx};
use amper_derive::{Delta, Wire};
use amper_net::{
    client::interpolation::{Bounds, Motion},
    event_ring::{EventWire, Timed},
    frame::{Cue, Entity},
    header::Protocol,
    replicate::{
        InputAcks, PredictReplication, Recipient, Replicate, ReplicatedEvent, SequencedInput,
        SessionConfig, Source, View,
    },
    slots::{NetId, QPos},
};

pub const SEATS: usize = 4;
pub const BOTS: usize = SEATS - 1;
pub const SCALE: f32 = 256.0;
pub const ABILITY: u8 = 1;
pub const DODGE: u8 = 2;
const LIMIT: i16 = 6 * SCALE as i16;
const WALK: i16 = 15;
const DASH_TICKS: u8 = 7;

#[derive(Clone, Copy, Default, Delta)]
pub struct Held {
    pub move_x: i8,
    pub move_z: i8,
    pub aim_x: i16,
    pub aim_z: i16,
}

#[derive(Clone, Copy, Default)]
pub struct Command {
    pub held: Held,
    pub press: u8,
}

#[derive(Clone, Copy, Default, Delta, Wire)]
pub struct Checkpoint {
    #[delta(var(4, 8, 12), abs = 16)]
    pub x: i16,
    #[delta(var(4, 8, 12), abs = 16)]
    pub z: i16,
    pub aim_x: i16,
    pub aim_z: i16,
    pub dash: u8,
    pub dash_x: i8,
    pub dash_z: i8,
}

impl Checkpoint {
    pub fn position(self) -> Vec2 {
        Vec2::new(f32::from(self.x), f32::from(self.z)) / SCALE
    }
}

#[derive(Clone, Copy, Wire)]
pub struct Beat {
    #[wire(bits = 2)]
    pub seat: Seat,
    #[wire(bits = 2)]
    pub press: u8,
    pub tick: Tick,
}

impl EventWire for Beat {}

#[derive(Clone, Default, Delta)]
pub struct Bot {
    #[delta(spawn)]
    #[delta(net_id)]
    id: NetId,
    #[delta(var(4, 8, 12), abs = 16)]
    x: i16,
    #[delta(var(4, 8, 12), abs = 16)]
    z: i16,
}

impl Entity for Bot {
    fn net_id(&self) -> NetId {
        self.id
    }

    fn priority(&self, _: QPos) -> f32 {
        1.0
    }

    fn motion(&self, _: Tick) -> Option<Motion> {
        Some(Motion {
            position: Vec2::new(f32::from(self.x), f32::from(self.z)) / SCALE,
            ..Motion::default()
        })
    }
}

#[derive(Clone, Delta)]
pub struct Fixed {
    local: Option<Checkpoint>,
    press_ack: u16,
}

impl Default for Fixed {
    fn default() -> Self {
        Self {
            local: None,
            press_ack: u16::MAX,
        }
    }
}

/// How an actor moves in one tick. Another program can run this game with its own.
#[derive(Clone, Copy)]
pub struct Moves {
    pub step: fn(Checkpoint, Command) -> Checkpoint,
    /// Takes in what changed in the source since, without a restart.
    #[cfg(all(feature = "agent", debug_assertions))]
    pub reload: fn() -> Result<String, String>,
}

pub const BUILT_IN: Moves = Moves {
    step: walk,
    #[cfg(all(feature = "agent", debug_assertions))]
    reload: || Err("these rules are part of the program".into()),
};

fn walk(mut actor: Checkpoint, input: Command) -> Checkpoint {
    let held = input.held;
    if input.press & DODGE != 0 && actor.dash == 0 {
        actor.dash = DASH_TICKS;
        actor.dash_x = held.move_x;
        actor.dash_z = if held.move_x == 0 && held.move_z == 0 {
            -127
        } else {
            held.move_z
        };
    }
    let (x, z, speed) = if actor.dash == 0 {
        (held.move_x, held.move_z, WALK)
    } else {
        actor.dash -= 1;
        (actor.dash_x, actor.dash_z, WALK * 3)
    };
    actor.x = (actor.x + i16::from(x) * speed / 127).clamp(-LIMIT, LIMIT);
    actor.z = (actor.z + i16::from(z) * speed / 127).clamp(-LIMIT, LIMIT);
    actor.aim_x = held.aim_x;
    actor.aim_z = held.aim_z;
    actor
}

pub struct World {
    tick: Tick,
    actors: [Checkpoint; SEATS],
    moves: Moves,
}

impl Rules for World {
    type Config = Moves;
    type Input = Command;
    type Event = Beat;

    fn new(moves: &Moves, _: u64) -> Self {
        let mut actors = [Checkpoint::default(); SEATS];
        for (actor, (x, z)) in actors[1..].iter_mut().zip([(-4, -4), (4, -4), (1, 4)]) {
            actor.x = x * SCALE as i16;
            actor.z = z * SCALE as i16;
        }
        Self {
            tick: 0,
            actors,
            moves: *moves,
        }
    }

    fn step(&mut self, inputs: &[Command], events: &mut Vec<Beat>) {
        self.tick += 1;
        for (seat, (actor, input)) in self.actors.iter_mut().zip(inputs).enumerate() {
            *actor = (self.moves.step)(*actor, *input);
            if input.press != 0 {
                events.push(Beat {
                    seat: seat as Seat,
                    press: input.press,
                    tick: self.tick,
                });
            }
        }
    }

    fn tick(&self) -> Tick {
        self.tick
    }

    fn hash(&self) -> u64 {
        let mut hash = Hasher64::new();
        hash.u32(self.tick);
        for actor in self.actors {
            hash.u32(actor.x as u32)
                .u32(actor.z as u32)
                .u32(actor.aim_x as u32)
                .u32(actor.aim_z as u32)
                .u32(actor.dash.into())
                .u32(actor.dash_x as u32)
                .u32(actor.dash_z as u32);
        }
        hash.finish()
    }
}

impl Predicted for World {
    type Checkpoint = Checkpoint;
    type Context = ();

    fn capture(&self, seat: Seat, out: &mut Checkpoint) {
        *out = self.actors[usize::from(seat)];
    }

    fn restore(&mut self, seat: Seat, tick: Tick, checkpoint: &Checkpoint, _: &()) {
        self.tick = tick;
        self.actors[usize::from(seat)] = *checkpoint;
    }

    fn position_error(a: &Checkpoint, b: &Checkpoint) -> f32 {
        (a.position() - b.position()).length()
    }

    fn discontinuity(_: &Checkpoint, _: &Checkpoint) -> bool {
        false
    }
}

pub struct Replicator;

impl Replicate<World> for Replicator {
    type Fixed = Fixed;
    type Unit = Bot;
    type Effect = Bot;
    type Event = Beat;
    type Input = Held;
    type Press = u8;
    type Request = bool;

    fn fill(&mut self, world: &World, recipient: Recipient, out: &mut Source<World, Self>) {
        out.fixed = Fixed {
            local: Some(world.actors[usize::from(recipient.seat)]),
            press_ack: recipient.input_acks.press,
        };
        for (index, actor) in world.actors.iter().enumerate() {
            if index != usize::from(recipient.seat) {
                out.units.push(Bot {
                    id: index as NetId + 1,
                    x: actor.x,
                    z: actor.z,
                });
            }
        }
    }

    fn events(
        &mut self,
        _: &World,
        seat: Seat,
        events: &[Beat],
        emit: &mut dyn FnMut(ReplicatedEvent<Beat>),
    ) {
        for &event in events {
            let item = Timed {
                tick: event.tick,
                event,
            };
            if event.seat == seat {
                emit(ReplicatedEvent::Reliable(item));
            } else {
                emit(ReplicatedEvent::Cue(Cue {
                    item,
                    priority: 1.0,
                }));
            }
        }
    }

    fn neutral(input: Held) -> Held {
        Held {
            aim_x: input.aim_x,
            aim_z: input.aim_z,
            ..Held::default()
        }
    }

    fn input(held: Held, press: Option<SequencedInput<u8>>, _: &[SequencedInput<bool>]) -> Command {
        Command {
            held,
            press: press.map_or(0, |press| press.value),
        }
    }

    fn fallback_input(&mut self, world: &World, seat: Seat, _: bool) -> Command {
        if seat == 0 {
            return Command::default();
        }
        let offset = Tick::from(seat) * 32;
        let (move_x, move_z) =
            [(127, 0), (0, 127), (-127, 0), (0, -127)][((world.tick + offset) / 96 % 4) as usize];
        Command {
            held: Held {
                move_x,
                move_z,
                ..Held::default()
            },
            press: if (world.tick + offset).is_multiple_of(117) {
                ABILITY
            } else {
                0
            },
        }
    }
}

impl PredictReplication<World, BOTS, 0> for Replicator {
    fn checkpoint(fixed: &Fixed) -> Option<&Checkpoint> {
        fixed.local.as_ref()
    }

    fn input_acks(fixed: &Fixed) -> InputAcks {
        InputAcks {
            press: fixed.press_ack,
            ..InputAcks::default()
        }
    }

    fn position(checkpoint: &Checkpoint) -> Vec2 {
        checkpoint.position()
    }

    fn context(_: &View<World, Self, BOTS, 0>) {}

    fn is_receipt(event: &Beat, seat: Seat) -> bool {
        event.seat == seat
    }
}

pub fn session_config() -> SessionConfig {
    SessionConfig::new(Protocol::new(1, 1), WireCx::default())
}

pub fn bounds() -> Bounds {
    let limit = Vec2::new(f32::from(LIMIT) / SCALE, f32::from(LIMIT) / SCALE);
    Bounds {
        min: -limit,
        max: limit,
    }
}
