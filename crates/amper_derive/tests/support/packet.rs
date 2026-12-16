use amper_core::{Tick, Vec2};
use amper_derive::{Delta, Wire};
use arrayvec::{ArrayString, ArrayVec};

#[derive(Clone, Default, Delta, Wire)]
pub struct Packet {
    #[delta(pos)]
    pub position: [u16; 2],
    pub direction: Vec2,
    pub target: Option<Vec2>,
    #[delta(bits = 10)]
    pub facing: u16,
    pub move_x: i8,
    pub move_y: i8,
    pub moving: bool,
    pub alive: bool,
    #[delta(var(4, 8, 12), abs = 16)]
    pub charge: u16,
    #[delta(var(4, 8, 12), abs = 16)]
    pub shield: u16,
    pub energy: u8,
    pub stamina: u8,
    #[delta(bits = 5)]
    pub level: u8,
    #[delta(bits = 4)]
    pub slot: u8,
    pub start: Tick,
    pub end: Tick,
    pub sequence: u16,
    pub states: u16,
    pub flags: u16,
    pub press_ack: u16,
    pub request_ack: u16,
    pub ranks: [u8; 5],
    pub ready: [Tick; 5],
    pub effects: ArrayVec<u32, 8>,
    pub skidding: bool,
    pub dodging: bool,
    pub gold: u16,
    pub xp: u32,
    pub hits: u64,
    #[wire(str(16))]
    pub name: ArrayString<16>,
}

pub fn samples() -> (Packet, Packet) {
    let base = Packet {
        position: [12584, 8752],
        direction: Vec2::new(1.0, 0.0),
        target: Some(Vec2::new(50.0, 20.0)),
        facing: 222,
        charge: 1490,
        energy: 125,
        stamina: 245,
        moving: true,
        alive: true,
        level: 5,
        slot: 3,
        start: 74126,
        end: 74131,
        sequence: 13,
        states: 2,
        flags: 17,
        press_ack: 3264,
        request_ack: 4,
        ranks: [2, 2, 0, 1, 0],
        effects: [591, 603].into_iter().collect(),
        gold: 124,
        xp: 758,
        name: ArrayString::try_from("test row").unwrap(),
        ..Packet::default()
    };
    let current = Packet {
        position: [12816, 8752],
        direction: Vec2::new(0.99, -0.01),
        charge: 1458,
        energy: 129,
        press_ack: 3265,
        ready: [74252, 0, 0, 0, 0],
        effects: [591, 644, 650].into_iter().collect(),
        ..base.clone()
    };
    (base, current)
}
