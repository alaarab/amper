use amper_core::wire::{
    Bad, BitReader, BitWriter, Delta, Full, Wire, WireCx, check_golden, schema_fold,
};
use amper_core::{Rng, Tick, Vec2};
use amper_derive::{Delta, DeltaEnum, Wire};
use arrayvec::{ArrayString, ArrayVec};
use proptest::prelude::*;

const CX: WireCx = WireCx {
    id_bits: 12,
    pos_bits: [16, 14],
};
type NetId = u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Id(pub u16);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, DeltaEnum)]
enum Team {
    #[default]
    First,
    Second,
    Neutral,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Dash {
    #[delta(bits = 10)]
    dir: u16,
    #[delta(var(4, 8, 12), abs = 12)]
    speed: u16,
    #[delta(var(4, 8, 12), abs = 12)]
    remaining: u16,
    action_id: Option<Id>,
    reversed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Motion {
    #[delta(pos(x))]
    x: u16,
    #[delta(pos(y))]
    y: u16,
    #[delta(bits = 10)]
    facing: u16,
    moving: bool,
    dash: Option<Dash>,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Vitals {
    #[delta(var(4, 8, 12), abs = 16)]
    charge: u16,
    #[delta(var(4, 8, 12), abs = 16)]
    max_charge: u16,
    energy: u8,
    stamina: u8,
    alive: bool,
    #[delta(var(4, 8, 12), abs = 16)]
    shield: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Task {
    #[delta(bits = 4)]
    slot: Option<u8>,
    #[delta(tick)]
    start: Tick,
    end: Tick,
    #[delta(bits = 12)]
    ground: Option<[u16; 2]>,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct ModView {
    def: Option<Id>,
    expire: Tick,
    #[delta(var(2, 4, 8), abs = 8)]
    stacks: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Status {
    #[delta(list)]
    mods: ArrayVec<ModView, 8>,
    states: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Extra {
    focus: Option<NetId>,
    reset_at: Option<Tick>,
}

#[derive(Clone, Debug, PartialEq, Wire, Delta)]
struct UnitView {
    #[delta(spawn)]
    net_id: NetId,
    #[delta(spawn)]
    def: Id,
    #[delta(spawn)]
    team: Team,
    motion: Motion,
    vitals: Vitals,
    task: Task,
    status: Status,
    extra: Extra,
    #[delta(skip)]
    priority_cache: u32,
}

impl Default for UnitView {
    fn default() -> Self {
        Self {
            net_id: 0,
            def: Id(0),
            team: Team::default(),
            motion: Motion::default(),
            vitals: Vitals::default(),
            task: Task::default(),
            status: Status::default(),
            extra: Extra::default(),
            priority_cache: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct EffectView {
    #[delta(spawn)]
    owner: Option<NetId>,
    #[delta(pos)]
    anchor: [u16; 2],
    anchor_tick: Tick,
    #[delta(var(4, 8, 12), abs = 16)]
    velocity: [i16; 2],
    #[delta(pos)]
    origin: Option<[u16; 2]>,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct MatchState {
    coordinator: Option<NetId>,
    #[delta(bits = 4)]
    stages: [u8; 2],
    locked_until: [Tick; 2],
    points: Generic<u8, 4>,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct NetInput {
    movement: [i8; 2],
    #[delta(var(4, 8, 12), abs = 16)]
    aim: [i16; 2],
    #[delta(bits = 5)]
    buttons: u8,
    #[delta(bits = 5)]
    learn: u8,
    #[delta(bits = 6)]
    items: u8,
    #[delta(bits = 3)]
    flags: u8,
}

#[derive(Debug, PartialEq, Wire)]
#[wire(bits = 6)]
enum NetEvent {
    Quiet,
    Contact {
        #[wire(var(2, 4, 8), abs = 24)]
        age: u32,
        source: NetId,
        action_id: Option<Id>,
        #[wire(var(4, 8, 12), abs = 20)]
        amount: u32,
    },
    Ping(#[wire(bits = 3)] u8, [i16; 2]),
}

#[derive(Debug, PartialEq, Wire)]
struct Join {
    digest: [u8; 32],
    ticket: [u8; 16],
    team: i8,
    #[wire(id)]
    unit: Id,
    #[wire(str(16))]
    display: ArrayString<16>,
    #[wire(str(64))]
    build: String,
}

#[derive(Clone, Debug, Default, PartialEq, Wire, Delta)]
struct Generic<T, const N: usize>(#[delta(list)] ArrayVec<T, N>);

#[derive(Clone, Debug, Default, Wire, Delta)]
struct CheckpointFields {
    #[delta(xor)]
    velocity: Vec2,
    #[delta(xor)]
    charge: f32,
    #[delta(xor)]
    aim: Option<Vec2>,
    #[delta(xor)]
    absorb: Option<f32>,
    held: Option<bool>,
    ready: [Tick; 5],
    #[delta(list)]
    params: ArrayVec<(Id, f32), 4>,
    #[delta(list)]
    upgrades: ArrayVec<Id, 8>,
    hits: u64,
}

fn full<T: Wire>(value: &T) -> T {
    let mut bytes = [0xff; 512];
    let mut w = BitWriter::new(&mut bytes);
    value.write(&mut w, &CX).unwrap();
    let mut r = BitReader::new(w.finish());
    let decoded = T::read(&mut r, &CX).unwrap();
    r.finish().unwrap();
    decoded
}

fn delta<T: Delta>(base: &T, value: &T) -> T {
    let mut bytes = [0xff; 512];
    let mut w = BitWriter::new(&mut bytes);
    value.write_change(base, &mut w, &CX).unwrap();
    let mut r = BitReader::new(w.finish());
    let decoded = T::read_change(base, &mut r, &CX).unwrap();
    r.finish().unwrap();
    decoded
}

fn spawn<T: Delta>(value: &T) -> T {
    let mut bytes = [0xff; 512];
    let mut w = BitWriter::new(&mut bytes);
    value.write_spawn(&mut w, &CX).unwrap();
    let mut r = BitReader::new(w.finish());
    let decoded = T::read_spawn(&mut r, &CX).unwrap();
    r.finish().unwrap();
    decoded
}

fn rng_id(rng: &mut Rng) -> Id {
    Id(rng.below(1 << CX.id_bits) as u16)
}

fn rng_tick(rng: &mut Rng) -> Tick {
    rng.next_u32()
}

fn rng_vec(rng: &mut Rng) -> Vec2 {
    Vec2::new(
        f32::from_bits(rng.next_u32()),
        f32::from_bits(rng.next_u32()),
    )
}

fn rng_checkpoint(seed: u64) -> CheckpointFields {
    let mut rng = Rng::new(seed, 7);
    CheckpointFields {
        velocity: rng_vec(&mut rng),
        charge: f32::from_bits(rng.next_u32()),
        aim: (rng.below(2) == 0).then(|| rng_vec(&mut rng)),
        absorb: match rng.below(3) {
            0 => None,
            1 => Some(0.0),
            _ => Some(f32::from_bits(rng.next_u32())),
        },
        held: match rng.below(3) {
            0 => None,
            1 => Some(false),
            _ => Some(true),
        },
        ready: core::array::from_fn(|_| rng_tick(&mut rng)),
        params: (0..rng.below(5))
            .map(|_| (rng_id(&mut rng), f32::from_bits(rng.next_u32())))
            .collect(),
        upgrades: (0..rng.below(9)).map(|_| rng_id(&mut rng)).collect(),
        hits: (u64::from(rng.next_u32()) << 32) | u64::from(rng.next_u32()),
    }
}

fn exact_checkpoint(a: &CheckpointFields, b: &CheckpointFields) -> bool {
    let point = |p: Vec2| [p.x.to_bits(), p.y.to_bits()];
    let parameter = |entry: &(Id, f32)| (entry.0, entry.1.to_bits());
    point(a.velocity) == point(b.velocity)
        && a.charge.to_bits() == b.charge.to_bits()
        && a.aim.map(point) == b.aim.map(point)
        && a.absorb.map(f32::to_bits) == b.absorb.map(f32::to_bits)
        && a.held == b.held
        && a.ready == b.ready
        && a.params
            .iter()
            .map(parameter)
            .eq(b.params.iter().map(parameter))
        && a.upgrades == b.upgrades
        && a.hits == b.hits
}

fn rng_unit(seed: u64) -> UnitView {
    let mut rng = Rng::new(seed, 2);
    UnitView {
        net_id: rng.next_u32(),
        def: rng_id(&mut rng),
        team: [Team::First, Team::Second, Team::Neutral][rng.below(3) as usize],
        motion: Motion {
            x: rng.next_u32() as u16,
            y: rng.below(1 << 14) as u16,
            facing: rng.below(1024) as u16,
            moving: rng.below(2) == 1,
            dash: (rng.below(2) == 1).then(|| Dash {
                dir: rng.below(1024) as u16,
                speed: rng.below(4096) as u16,
                remaining: rng.below(4096) as u16,
                action_id: (rng.below(2) == 1).then(|| rng_id(&mut rng)),
                reversed: rng.below(2) == 1,
            }),
        },
        vitals: Vitals {
            charge: rng.next_u32() as u16,
            alive: rng.below(2) == 1,
            ..Vitals::default()
        },
        task: Task {
            slot: (rng.below(2) == 1).then(|| rng.below(16) as u8),
            start: rng_tick(&mut rng),
            end: rng_tick(&mut rng),
            ground: (rng.below(2) == 1).then(|| core::array::from_fn(|_| rng.below(4096) as u16)),
        },
        status: Status {
            mods: (0..rng.below(9))
                .map(|_| ModView {
                    def: (rng.below(2) == 1).then(|| rng_id(&mut rng)),
                    expire: rng_tick(&mut rng),
                    stacks: rng.next_u32() as u8,
                })
                .collect(),
            states: rng.next_u32() as u16,
        },
        extra: Extra {
            focus: (rng.below(2) == 1).then(|| rng.next_u32()),
            reset_at: (rng.below(2) == 1).then(|| rng_tick(&mut rng)),
        },
        priority_cache: rng.next_u32(),
    }
}

proptest! {
    #[test]
    fn entity_updates_spawns_and_full_views(base_seed in any::<u64>(), value_seed in any::<u64>()) {
        let base = rng_unit(base_seed);
        let mut value = rng_unit(value_seed);
        let mut expected = value.clone();
        expected.priority_cache = 0;
        prop_assert_eq!(full(&value), expected.clone());
        prop_assert_eq!(spawn(&value), expected);

        // Spawn-only identity and skipped local state are inherited on updates.
        value.net_id = base.net_id;
        value.def = base.def;
        value.team = base.team;
        value.priority_cache = base.priority_cache;
        prop_assert_eq!(delta(&base, &value), value);
    }

    #[test]
    fn checkpoint_fields_round_trip_bit_for_bit(base_seed in any::<u64>(), value_seed in any::<u64>()) {
        let base = rng_checkpoint(base_seed);
        let value = rng_checkpoint(value_seed);
        let out = delta(&base, &value);
        prop_assert!(exact_checkpoint(&value, &out));
        prop_assert!(exact_checkpoint(&value, &full(&value)));
        prop_assert!(exact_checkpoint(&value, &spawn(&value)));
        prop_assert!(value.same(&out));
        prop_assert_eq!(value.same(&base), exact_checkpoint(&value, &base));
    }

    #[test]
    fn input_effect_and_match_fields_round_trip(
        a in any::<[i16; 2]>(), b in any::<[i16; 2]>(),
        x in any::<u16>(), y in 0..(1u16 << 14), mask in any::<u8>(),
        owner in prop::option::of(any::<NetId>()),
    ) {
        let base = NetInput { aim: a, ..NetInput::default() };
        let value = NetInput {
            movement: [a[0] as i8, a[1] as i8], aim: b, buttons: mask & 31,
            learn: mask >> 3, items: mask & 63, flags: mask & 7,
        };
        prop_assert_eq!(delta(&base, &value), value.clone());
        prop_assert_eq!(full(&value), value);
        let effect = EffectView {
            owner, anchor: [x, y], anchor_tick: 0x00ff_ffff, velocity: b,
            origin: (mask & 1 != 0).then_some([x, y]),
        };
        prop_assert_eq!(spawn(&effect), effect.clone());
        prop_assert_eq!(full(&effect), effect);

        let match_state = MatchState {
            coordinator: owner,
            stages: [mask & 15, mask >> 4],
            locked_until: [u32::from(x), u32::from(y)],
            points: Generic([mask, mask & 31].into_iter().collect()),
        };
        let old = MatchState { points: Generic([mask, mask & 15, 4].into_iter().collect()), ..Default::default() };
        prop_assert_eq!(delta(&old, &match_state), match_state.clone());
        prop_assert_eq!(full(&match_state), match_state);
    }

    #[test]
    fn explicitly_bounded_control_and_event_fields(
        team in -1i8..=2, unit in 0u16..4096, age in any::<u8>(), source in any::<NetId>(),
        amount in 0u32..(1 << 20), name in "[a-zA-Z0-9 ]{0,16}", build in "[a-z0-9]{0,64}",
    ) {
        let join = Join {
            digest: [age; 32], ticket: [team as u8; 16], team, unit: Id(unit),
            display: ArrayString::try_from(name.as_str()).unwrap(), build,
        };
        prop_assert_eq!(full(&join), join);
        let event = NetEvent::Contact { age: u32::from(age), source, action_id: Some(Id(unit)), amount };
        prop_assert_eq!(full(&event), event);
        let ping = NetEvent::Ping(age & 7, [age as i16, unit as i16]);
        prop_assert_eq!(full(&ping), ping);
        prop_assert_eq!(full(&NetEvent::Quiet), NetEvent::Quiet);
    }

    #[test]
    fn arbitrary_packets_either_decode_or_return_an_error(data in prop::collection::vec(any::<u8>(), 0..150)) {
        let base = rng_unit(47);
        let mut r = BitReader::new(&data);
        if let Ok(value) = UnitView::read_change(&base, &mut r, &CX)
            && r.finish().is_ok()
        {
            // Some random bytes describe a valid value. Re-encoding must still round trip.
            prop_assert_eq!(delta(&base, &value), value);
        }
    }
}

#[test]
fn full_event_keeps_small_absolute_values_in_the_first_var_class() {
    let event = NetEvent::Contact {
        age: 3,
        source: 5,
        action_id: None,
        amount: 7,
    };
    let mut bytes = [0xff; 8];
    let mut w = BitWriter::new(&mut bytes);
    event.write(&mut w, &CX).unwrap();
    check_golden(&w, 31, &[0x01, 0x53, 0x00, 0x38]);
}

#[test]
fn invalid_counts_tags_text_and_truncations_fail() {
    let mut bytes = [0xff; 16];
    let mut w = BitWriter::new(&mut bytes);
    w.write_bits(7, 3).unwrap(); // Generic list capacity 4.
    assert_eq!(
        Generic::<u8, 4>::read(&mut BitReader::new(w.finish()), &CX),
        Err(Bad)
    );

    let mut r = BitReader::new(&[63]);
    assert_eq!(NetEvent::read(&mut r, &CX), Err(Bad));
    let mut r = BitReader::new(&[3]);
    assert_eq!(Team::read(&mut r, &CX), Err(Bad));

    #[derive(Debug, PartialEq, Wire)]
    struct Text(#[wire(str(3))] String);
    let mut r = BitReader::new(&[0b1111_1101, 0b0000_0011]); // length 1, byte ff.
    assert_eq!(Text::read(&mut r, &CX), Err(Bad));
    let mut r = BitReader::new(&[3]); // length 3, no payload.
    assert_eq!(Text::read(&mut r, &CX), Err(Bad));
    let mut w = BitWriter::new(&mut bytes);
    assert_eq!(Text("éé".into()).write(&mut w, &CX), Err(Full));

    let mut bytes = [0; 512];
    let mut w = BitWriter::new(&mut bytes);
    let base = rng_unit(21);
    let value = rng_unit(47);
    value.write_change(&base, &mut w, &CX).unwrap();
    let bytes = w.finish();
    for len in 0..bytes.len() {
        let mut r = BitReader::new(&bytes[..len]);
        assert!(matches!(
            UnitView::read_change(&base, &mut r, &CX).and_then(|_| r.finish()),
            Err(Bad)
        ));
    }
}

#[test]
fn spawn_and_skip_do_not_consume_update_mask_bits() {
    let base = UnitView::default();
    let value = UnitView {
        net_id: 5,
        def: Id(8),
        team: Team::Neutral,
        priority_cache: 77,
        ..base.clone()
    };
    assert!(value.same(&base));
    let mut bytes = [0xff; 8];
    let mut w = BitWriter::new(&mut bytes);
    value.write_change(&base, &mut w, &CX).unwrap();
    check_golden(&w, 5, &[0]);
    assert_eq!(delta(&base, &value), base);

    let mut w = BitWriter::new(&mut bytes);
    value.write_spawn(&mut w, &CX).unwrap();
    // Net ID 5 uses class zero, followed by def 8, team 2 and the five-bit update mask.
    check_golden(&w, 33, &[0x14, 0, 0x02, 0x08, 0]);
}

#[test]
fn remote_unit_golden_records() {
    let base = UnitView {
        motion: Motion {
            x: 10689,
            y: 4864,
            ..Motion::default()
        },
        vitals: Vitals {
            charge: 300,
            ..Vitals::default()
        },
        ..UnitView::default()
    };
    let mut value = base.clone();
    value.motion.x = 10921;
    for (charge, bits, golden) in [
        (300, 31, include_bytes!("golden/unit-motion.bin").as_slice()),
        (242, 47, include_bytes!("golden/unit-hit.bin").as_slice()),
    ] {
        value.vitals.charge = charge;
        let mut bytes = [0xff; 8];
        let mut w = BitWriter::new(&mut bytes);
        w.write_bits(17, 7).unwrap();
        w.write_bits(0, 2).unwrap();
        value.write_change(&base, &mut w, &CX).unwrap();
        check_golden(&w, bits, golden);
        let mut r = BitReader::new(golden);
        assert_eq!(r.read_bits(7), Ok(17));
        assert_eq!(r.read_bits(2), Ok(0));
        assert_eq!(UnitView::read_change(&base, &mut r, &CX), Ok(value.clone()));
        assert_eq!(r.finish(), Ok(()));
    }
}

#[derive(Clone, Default, Delta)]
struct UnitMotion {
    #[delta(xor)]
    pos: Vec2,
    velocity: Vec2,
    facing: f32,
    #[delta(xor)]
    aim_dir: Vec2,
    walk_dir: Vec2,
    walk_age: u8,
    radius: f32,
    facing_lock_until: Tick,
    facing_cast_tick: Tick,
    body_displacement: Vec2,
    body_priority_until: Tick,
    alive: bool,
    restore_tick: Tick,
    dash: Option<Dash>,
    skid: Option<Vec2>,
}

#[derive(Clone, Default, Delta)]
struct UnitVitals {
    charge: f32,
    #[delta(xor)]
    energy: f32,
    gold: f32,
    stamina: f32,
    stamina_max: f32,
    stamina_regen_tick: Tick,
    level: u8,
    credits: u8,
    upgrades: ArrayVec<Id, 8>,
}

#[derive(Clone, Default, Delta)]
struct UnitCheckpoint {
    motion: UnitMotion,
    vitals: UnitVitals,
    task: Task,
    action: u8,
    timers: [Tick; 5],
    items: [Option<Tick>; 6],
    modifiers: ArrayVec<ModView, 16>,
    own_effects: ArrayVec<EffectView, 8>,
}

#[derive(Clone, Default, Delta)]
struct Fixed {
    session: u8,
    unit: Option<UnitCheckpoint>,
    match_state: u8,
}

#[test]
fn local_unit_golden_record() {
    let point = |x, y| Vec2::new(f32::from_bits(x), f32::from_bits(y));
    let mut base = UnitCheckpoint::default();
    base.motion.pos = point(0x4227_036b, 0x4198_0000);
    base.motion.aim_dir = point(0x3f4f_01e8, 0x3f16_9ca0);
    base.vitals.energy = f32::from_bits(0x4275_0000);
    let mut current = base.clone();
    current.motion.pos.x = f32::from_bits(0x422a_a3db);
    current.motion.aim_dir = point(0x3f46_347f, 0x3f22_0555);
    current.vitals.energy = f32::from_bits(0x4276_5558);
    let base = Fixed {
        unit: Some(base),
        ..Fixed::default()
    };
    let current = Fixed {
        unit: Some(current),
        ..Fixed::default()
    };

    let mut bytes = [0xff; 24];
    let mut w = BitWriter::new(&mut bytes);
    current.write_change(&base, &mut w, &CX).unwrap();
    let golden = include_bytes!("golden/local-motion.bin");
    check_golden(&w, 136, golden);

    let mut r = BitReader::new(golden);
    let decoded = Fixed::read_change(&base, &mut r, &CX).unwrap();
    assert!(current.same(&decoded));
    assert_eq!(r.finish(), Ok(()));
}

#[test]
fn schemas_track_field_names_types_order_attributes_and_nested_changes() {
    mod one {
        use super::*;
        #[derive(Wire)]
        pub struct Child(#[wire(bits = 5)] pub u8);
        #[derive(Wire)]
        pub struct Parent {
            pub child: Child,
            pub value: u16,
        }
    }
    mod two {
        use super::*;
        #[derive(Wire)]
        pub struct Child(#[wire(bits = 6)] pub u8);
        #[derive(Wire)]
        pub struct Parent {
            pub child: Child,
            pub value: u16,
        }
    }
    #[derive(Wire)]
    struct Reordered {
        value: u16,
        child: one::Child,
    }
    #[derive(Wire)]
    struct Renamed {
        child: one::Child,
        renamed: u16,
    }
    #[derive(Wire)]
    struct Retyped {
        child: one::Child,
        value: i16,
    }
    #[derive(Wire)]
    struct Implicit(u8);
    #[derive(Wire)]
    struct Explicit(#[wire(bits = 8)] u8);
    assert_ne!(Implicit::SCHEMA, Explicit::SCHEMA);
    assert_ne!(one::Child::SCHEMA, two::Child::SCHEMA);
    assert_ne!(one::Parent::SCHEMA, two::Parent::SCHEMA);
    assert_ne!(one::Parent::SCHEMA, Reordered::SCHEMA);
    assert_ne!(one::Parent::SCHEMA, Renamed::SCHEMA);
    assert_ne!(one::Parent::SCHEMA, Retyped::SCHEMA);

    const PROTOCOL: u8 = 2;
    const SCHEMA: u64 = schema_fold(&[
        <UnitView as Delta>::SCHEMA,
        <EffectView as Delta>::SCHEMA,
        <Fixed as Delta>::SCHEMA,
        <MatchState as Delta>::SCHEMA,
        <NetInput as Delta>::SCHEMA,
        NetEvent::SCHEMA,
        Join::SCHEMA,
    ]);
    assert_eq!((PROTOCOL, SCHEMA), (2, 9_573_042_651_700_227_367));
}
