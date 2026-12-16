//! Scripted locomotion segments used to compare animation playback across movement types.

use std::f32::consts::PI;

use amper_client_core::glam::Vec3;
use serde::Serialize;

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub(super) const LOOP_SECONDS: f64 = 20.0;
const PIVOT_SECONDS: f32 = 1.0 / 6.0;
const START_SECONDS: f32 = 0.15;

/// Movement category used to group samples from the motion course.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Move {
    /// Hold position between movement segments.
    Idle,
    /// Accelerate from rest toward the run velocity.
    Start,
    /// Maintain forward running speed.
    Run,
    /// Set velocity to zero immediately after travel.
    Stop,
    /// Rotate in place through a half turn.
    Pivot,
    /// Change facing while continuing to travel.
    Turn,
    /// Move sideways across the facing direction.
    Strafe,
    /// Travel opposite the facing direction.
    Backpedal,
    /// Measure the high-speed burst separately from ordinary running.
    Dash,
    /// Resume ordinary forward motion after the burst.
    DashExit,
}

impl Move {
    /// Movement categories in the same order as the measurement buckets.
    pub const ALL: [Self; 10] = [
        Self::Idle,
        Self::Start,
        Self::Run,
        Self::Stop,
        Self::Pivot,
        Self::Turn,
        Self::Strafe,
        Self::Backpedal,
        Self::Dash,
        Self::DashExit,
    ];

    /// Stable lowercase report key, using `dash_exit` for the recovery segment.
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Start => "start",
            Self::Run => "run",
            Self::Stop => "stop",
            Self::Pivot => "pivot",
            Self::Turn => "turn",
            Self::Strafe => "strafe",
            Self::Backpedal => "backpedal",
            Self::Dash => "dash",
            Self::DashExit => "dash_exit",
        }
    }
}

struct Segment {
    kind: Move,
    end: f32,
    velocity: Vec3,
    aim: f32,
}

const fn segment(kind: Move, end: f32, x: f32, z: f32, aim: f32) -> Segment {
    Segment {
        kind,
        end,
        velocity: Vec3::new(x, 0.0, z),
        aim,
    }
}

const COURSE: [Segment; 18] = [
    segment(Move::Idle, 1.0, 0.0, 0.0, 0.0),
    segment(Move::Start, 1.35, 0.0, 1.0, 0.0),
    segment(Move::Run, 4.0, 0.0, 1.0, 0.0),
    segment(Move::Stop, 4.5, 0.0, 0.0, 0.0),
    segment(Move::Idle, 5.5, 0.0, 0.0, 0.0),
    segment(Move::Pivot, 5.5 + PIVOT_SECONDS, 0.0, 0.0, PI),
    segment(Move::Idle, 5.95, 0.0, 0.0, PI),
    segment(Move::Start, 6.30, 0.0, -1.0, PI),
    segment(Move::Run, 7.95, 0.0, -1.0, PI),
    segment(Move::Turn, 8.75, 0.0, -1.0, PI - 0.50),
    segment(Move::Strafe, 9.75, 0.8, 0.0, PI),
    segment(Move::Strafe, 10.75, -0.8, 0.0, PI),
    segment(Move::Backpedal, 11.55, 0.0, 1.0, PI),
    segment(Move::Dash, 11.80, 0.0, -2.0, PI),
    segment(Move::DashExit, 12.30, 0.0, -1.0, PI),
    segment(Move::Stop, 12.80, 0.0, 0.0, PI),
    segment(Move::Pivot, 12.80 + PIVOT_SECONDS, 0.0, 0.0, 0.0),
    segment(Move::Idle, LOOP_SECONDS as f32, 0.0, 0.0, 0.0),
];

pub(super) struct Script {
    pub kind: Move,
    pub position: Vec3,
    pub velocity: Vec3,
    pub acceleration: f32,
    pub aim: f32,
    pub turn: f32,
}

pub(super) fn script(time: f64, run_speed: f32) -> Script {
    let time = time.clamp(0.0, LOOP_SECONDS) as f32;
    let mut position = Vec3::new(0.0, 0.0, -6.45);
    let mut start = 0.0;
    let mut last_aim = 0.0;
    for (index, shot) in COURSE.iter().enumerate() {
        let elapsed = (time - start).clamp(0.0, shot.end - start);
        let target = shot.velocity * run_speed;
        let (velocity, travel, acceleration) = if shot.kind == Move::Start {
            let t = (elapsed / START_SECONDS).min(1.0);
            let integral = t * t * t * (1.0 - 0.5 * t);
            (
                target * smooth(t),
                target * (START_SECONDS * integral + (elapsed - START_SECONDS).max(0.0)),
                run_speed * (6.0 * t * (1.0 - t) / START_SECONDS),
            )
        } else {
            (target, target * elapsed, 0.0)
        };
        position += travel;
        if time < shot.end || index == COURSE.len() - 1 {
            let t = if shot.kind == Move::Pivot {
                elapsed / (shot.end - start)
            } else {
                smooth(elapsed / 0.25)
            };
            let aim = last_aim + (shot.aim - last_aim) * t;
            let turn = if shot.kind == Move::Pivot {
                shot.aim - aim
            } else {
                0.0
            };
            return Script {
                kind: shot.kind,
                position,
                velocity,
                acceleration,
                aim,
                turn,
            };
        }
        start = shot.end;
        last_aim = shot.aim;
    }
    unreachable!()
}
