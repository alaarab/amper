//! Procedural lean, spring motion and aiming for animated skeletons.

use amper_client_core::Error;
use glam::{Quat, Vec3};
use serde::Deserialize;

use crate::{
    Pose, Skeleton,
    body::Evaluation,
    feet::{rotation, smooth},
    graph::joint,
};

#[derive(Default)]
pub(crate) struct Presets {
    pub feet: crate::feet::FootPlacement,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub(crate) struct Lean {
    bob: f32,
    sway: f32,
    chest: f32,
    stop_pitch: f32,
    stop_time: f32,
    stop_reach: f32,
    start_reach: f32,
}

impl Lean {
    /// Checks the preset's numbers. The caller names the preset.
    pub(crate) fn validate(self) -> Result<Self, Error> {
        let fields = [
            ("Bob", self.bob),
            ("Sway", self.sway),
            ("Chest", self.chest),
            ("StopPitch", self.stop_pitch),
            ("StopTime", self.stop_time),
            ("StopReach", self.stop_reach),
            ("StartReach", self.start_reach),
        ];
        if let Some((field, _)) = fields.iter().find(|(_, v)| !v.is_finite() || *v < 0.0) {
            return Err(format!("{field:?} must be a finite number, 0 or more").into());
        }
        if self.stop_time <= 0.071 {
            return Err("\"StopTime\" must be above 0.071 seconds".into());
        }
        Ok(self)
    }

    pub(crate) fn reach(self, age: f32, stop: bool) -> (f32, f32) {
        let end = if stop { self.stop_time } else { 0.28 };
        let peak = if stop { end / 3.0 } else { 0.071 };
        let weight = smooth(age / peak) * (1.0 - smooth((age - peak) / (end - peak)));
        if stop {
            (
                -self.stop_reach * weight,
                self.stop_pitch.to_radians() * weight,
            )
        } else {
            (self.start_reach * weight, 0.0)
        }
    }

    pub(crate) fn motion(self, phase: f32, speed: f32, acceleration: f32) -> (Vec3, f32) {
        let gain = (speed / 4.3).clamp(0.0, 1.0);
        let cycle = phase * std::f32::consts::TAU;
        let offset = Vec3::new(
            cycle.sin() * self.sway,
            (1.0 - (2.0 * cycle).cos()) * self.bob,
            0.0,
        ) * (0.1 * gain);
        let pitch = self.chest.to_radians() * (acceleration / 20.0).clamp(-1.0, 1.0);
        (offset, pitch)
    }
}

/// Joint chains and spring settings to bind to a skeleton.
#[derive(Deserialize)]
pub struct SpringPreset {
    chains: Vec<SpringChain>,
}

#[derive(Deserialize)]
struct SpringChain {
    joints: Vec<String>,
    stiffness: f32,
    damping: f32,
    #[serde(default)]
    gravity: Vec3,
    #[serde(default)]
    drag: f32,
    bend: f32,
}

/// Angular displacement and velocity for one bone in a bound spring chain.
pub struct Spring {
    bone: usize,
    stiffness: f32,
    damping: f32,
    gravity: Vec3,
    drag: f32,
    bend: f32,
    angle: Vec3,
    velocity: Vec3,
}

impl SpringPreset {
    /// Binds every chain to the skeleton. The caller names the preset.
    pub fn bind(&self, skeleton: &Skeleton) -> Result<Vec<Spring>, Error> {
        let mut springs = Vec::new();
        for (index, chain) in self.chains.iter().enumerate() {
            let fail = |rule: String| -> Error { format!("chains[{index}]: {rule}").into() };
            if !chain.gravity.is_finite() {
                return Err(fail("\"gravity\" must be three finite numbers".into()));
            }
            let fields = [
                ("stiffness", chain.stiffness),
                ("damping", chain.damping),
                ("drag", chain.drag),
                ("bend", chain.bend),
            ];
            if let Some((field, _)) = fields.iter().find(|(_, v)| !v.is_finite() || *v < 0.0) {
                return Err(fail(format!(
                    "{field:?} must be a finite number, 0 or more"
                )));
            }
            let mut parent = None;
            for (at, name) in chain.joints.iter().enumerate() {
                let bone = joint(skeleton, name).map_err(|error| fail(error.to_string()))?;
                if parent.is_some() && skeleton.parents[bone] != parent {
                    return Err(fail(format!(
                        "joint {name:?} is not a child of {:?}, the joint before it",
                        chain.joints[at - 1]
                    )));
                }
                parent = Some(bone);
                springs.push(Spring {
                    bone,
                    stiffness: chain.stiffness,
                    damping: chain.damping,
                    gravity: chain.gravity,
                    drag: chain.drag,
                    bend: chain.bend.to_radians(),
                    angle: Vec3::ZERO,
                    velocity: Vec3::ZERO,
                });
            }
        }
        Ok(springs)
    }
}

impl Spring {
    /// Advances the spring by `dt` seconds using acceleration in metres per second squared and
    /// rotates its bone. Negative time steps and nonfinite inputs are ignored.
    ///
    /// # Panics
    /// Panics if the bound bone is missing from the pose’s rotations on a valid step.
    pub fn apply(&mut self, pose: &mut Pose, acceleration: Vec3, dt: f32) {
        if dt.is_finite() && dt >= 0. && acceleration.is_finite() {
            self.apply_weighted(pose, acceleration, dt, 1.);
        }
    }
    /// [`apply`](Self::apply) for a pose under evaluation.
    pub(crate) fn drive(&mut self, body: &mut Evaluation<'_>, acceleration: Vec3, dt: f32) {
        if dt.is_finite() && dt >= 0. && acceleration.is_finite() {
            let turned = self.turned(body.pose().rotations[self.bone], acceleration, dt, 1.);
            body.set_rotation(self.bone, turned);
        }
    }
    pub(crate) fn apply_weighted(
        &mut self,
        pose: &mut Pose,
        acceleration: Vec3,
        dt: f32,
        weight: f32,
    ) {
        pose.rotations[self.bone] =
            self.turned(pose.rotations[self.bone], acceleration, dt, weight);
    }
    /// Advances the spring and returns `rotation` bent by it.
    fn turned(&mut self, rotation: Quat, acceleration: Vec3, dt: f32, weight: f32) -> Quat {
        let force = Vec3::Y.cross(self.gravity - acceleration * self.drag);
        // Substeps keep the implicit spring stable through a render stall.
        let steps = (dt * 120.0).ceil().clamp(1.0, 32.0) as u32;
        let dt = dt / steps as f32;
        for _ in 0..steps {
            let velocity = (self.velocity + (force - self.stiffness * self.angle) * dt)
                / (1.0 + dt * (self.damping + dt * self.stiffness));
            let next = self.angle + velocity * dt;
            self.angle = next.clamp_length_max(self.bend);
            self.velocity = if next == self.angle {
                velocity
            } else {
                Vec3::ZERO
            };
        }
        (rotation * Quat::from_scaled_axis(self.angle * weight)).normalize()
    }
}

/// The axis of a world-space `turn` for each bone of a look chain. All are taken from the pose as
/// it stands before the look and the springs, so read them before either writes.
pub(crate) fn aim_axes(
    body: &mut Evaluation<'_>,
    chain: &[(usize, f32)],
    turn: Vec3,
    axes: &mut Vec<Vec3>,
) {
    axes.clear();
    axes.extend(
        chain
            .iter()
            .map(|&(bone, _)| rotation(body.parent(bone)).conjugate() * turn),
    );
}

pub(crate) fn aim(body: &mut Evaluation<'_>, chain: &[(usize, f32)], axes: &[Vec3]) {
    for (&(bone, share), &axis) in chain.iter().zip(axes) {
        let turned = Quat::from_scaled_axis(axis * share) * body.pose().rotations[bone];
        body.set_rotation(bone, turned.normalize());
    }
}
