//! Root displacement and yaw across clip loops and transitions.

use amper_assets::Track;
use glam::{Quat, Vec3};

use crate::{
    Pose,
    model::Take,
    pose::{sample_frames, shortest},
};

/// Defaults to zero translation and yaw. Rotate translation into world axes
/// before applying it. Extraction restores the rest translation and removes
/// the relative yaw from bone zero.
/// Change in the clip root, in authored model axes, for one update.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RootMotion {
    /// Displacement in metres.
    pub translation: Vec3,
    /// Turn around +Y in radians.
    pub yaw: f32,
}

fn heading(q: Quat) -> f32 {
    q.to_euler(glam::EulerRot::YXZ).0
}

impl RootMotion {
    /// Compose the local displacement before the turn. Apply once per layer update.
    pub fn apply(self, root: &mut glam::Affine3A) {
        *root *= glam::Affine3A::from_rotation_translation(
            Quat::from_rotation_y(self.yaw),
            self.translation,
        );
    }
    pub(crate) fn mix(self, other: Self, t: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            yaw: self.yaw + (other.yaw - self.yaw) * t,
        }
    }

    fn scaled(self, k: f32) -> Self {
        Self {
            translation: self.translation * k,
            yaw: self.yaw * k,
        }
    }

    pub(crate) fn strip(pose: &mut Pose, rest: &Pose) {
        pose.translations[0] = rest.translations[0];
        let yaw = heading(pose.rotations[0] * rest.rotations[0].conjugate());
        pose.rotations[0] = Quat::from_rotation_y(-yaw) * pose.rotations[0];
    }

    // Sum shortest heading changes across crossed keys, so a full turn isn't lost.
    fn segment(take: &Take, rest: Quat, start: f32, end: f32) -> Self {
        let (positions, rotations) = take.root_tracks();
        let (a, b, t) = sample_frames(&take.clip, start);
        let (c, d, u) = sample_frames(&take.clip, end);
        let translation = match positions {
            Some(Track::Samples(p)) => p[c].lerp(p[d], u) - p[a].lerp(p[b], t),
            _ => Vec3::ZERO,
        };
        let mut yaw = 0.;
        if let Some(Track::Samples(q)) = rotations {
            let relative = |rotation: Quat| heading(rotation * rest.conjugate());
            let mut prev = relative(shortest(q[a], q[b], t));
            let mut add = |next: f32| {
                let angle = next - prev;
                yaw += angle.sin().atan2(angle.cos());
                prev = next;
            };
            if a < c {
                for &key in &q[a + 1..=c] {
                    add(relative(key));
                }
            } else if c < a {
                for &key in q[c + 1..=a].iter().rev() {
                    add(relative(key));
                }
            }
            add(relative(shortest(q[c], q[d], u)));
        }
        Self { translation, yaw }
    }

    fn compose(self, next: Self) -> Self {
        Self {
            translation: self.translation + Quat::from_rotation_y(self.yaw) * next.translation,
            yaw: self.yaw + next.yaw,
        }
    }
    fn inverse(self) -> Self {
        Self {
            translation: Quat::from_rotation_y(-self.yaw) * -self.translation,
            yaw: -self.yaw,
        }
    }
    fn repeat(self, count: i64) -> Self {
        let mut result = Self::default();
        let mut base = if count < 0 { self.inverse() } else { self };
        let mut n = count.unsigned_abs();
        for _ in 0..64 {
            if n == 0 {
                break;
            }
            if n & 1 == 1 {
                result = result.compose(base)
            }
            n >>= 1;
            base = base.compose(base);
        }
        result
    }
}

#[derive(Default, Clone, Copy)]
pub(crate) struct Span {
    pub raw: RootMotion,
    pub local: RootMotion,
}

impl Span {
    /// Blends both motion deltas from `self` at `t = 0` to `other` at `t = 1` without clamping.
    pub fn mix(self, other: Self, t: f32) -> Self {
        Self {
            raw: self.raw.mix(other.raw, t),
            local: self.local.mix(other.local, t),
        }
    }
    pub(crate) fn extract(take: &Take, rest: Quat, from: f32, to: f32, looped: bool) -> Self {
        let duration = take.clip.duration;
        if duration <= 0. || from == to || !to.is_finite() {
            return Self::default();
        }
        let end = if looped {
            to.rem_euclid(duration)
        } else {
            to.clamp(0., duration)
        };
        let mut raw = RootMotion::segment(take, rest, from, end);
        let cycles = if looped {
            (f64::from(to) / f64::from(duration)).floor() as i64
        } else {
            0
        };
        // Relative motion starts in the previous sample's heading. Use the
        // sampled heading directly so ordinary updates only visit crossed keys.
        let heading_at = |time| {
            let (_, rotations) = take.root_tracks();
            if let Some(Track::Samples(q)) = rotations {
                let (a, b, t) = sample_frames(&take.clip, time);
                heading(shortest(q[a], q[b], t) * rest.conjugate())
            } else {
                0.
            }
        };
        let angle = heading_at(from) - heading_at(0.);
        let mut local = RootMotion {
            translation: Quat::from_rotation_y(-angle) * raw.translation,
            yaw: raw.yaw,
        };
        if cycles != 0 {
            let full = RootMotion::segment(take, rest, 0., duration);
            let start = RootMotion::segment(take, rest, 0., from);
            let finish = RootMotion {
                translation: start.translation + raw.translation,
                yaw: start.yaw + raw.yaw,
            };
            local = start.inverse().compose(full.repeat(cycles)).compose(finish);
            raw.translation += full.translation * cycles as f32;
            raw.yaw += full.yaw * cycles as f32;
        }
        Self { raw, local }
    }
}

#[derive(Default)]
pub(crate) struct MotionState {
    pub raw: TrackMotion,
    pub local: TrackMotion,
    pub applied: bool,
}

impl MotionState {
    /// Updates both tracks for `dt` seconds and allows the new motion to be applied once.
    /// `change` starts a blend in seconds and seeking resets both tracks.
    pub fn update(&mut self, incoming: Span, change: Option<f32>, dt: f32, seeking: bool) {
        self.applied = false;
        self.raw.update(incoming.raw, change, dt, seeking);
        self.local.update(incoming.local, change, dt, seeking);
    }
}

#[derive(Default)]
pub(crate) struct TrackMotion {
    pub delta: RootMotion,
    velocity: RootMotion,
    outgoing: RootMotion,
    age: f32,
    duration: f32,
}

impl TrackMotion {
    // As with pose inertia the outgoing clip stops sampling on entry. Carry
    // its velocity through the fade, including interruptions and changes of dt.
    /// Blends outgoing velocity into the incoming delta over `change` seconds. Seeking resets
    /// the track and a nonpositive `dt` in seconds yields zero displacement.
    pub fn update(&mut self, incoming: RootMotion, change: Option<f32>, dt: f32, seeking: bool) {
        if seeking {
            *self = Self::default();
            return;
        }
        if let Some(duration) = change {
            self.outgoing = self.velocity;
            self.age = 0.;
            self.duration = duration;
        }
        if dt <= 0. {
            self.delta = RootMotion::default();
            return;
        }
        self.delta = if self.age < self.duration {
            let t = self.age / self.duration;
            self.age += dt;
            self.outgoing.scaled(dt).mix(incoming, t)
        } else {
            incoming
        };
        self.velocity = self.delta.scaled(dt.recip());
    }
}
