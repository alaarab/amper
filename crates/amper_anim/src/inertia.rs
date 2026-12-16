//! Pose transitions that decay offsets from the outgoing animation.

use glam::{Quat, Vec3};

use crate::Pose;
use crate::pose::rotation_delta;

/// Minimum pose blend in seconds for ordinary transitions and idle poses.
pub const POSE_BLEND_FLOOR: f32 = 0.100;
/// Minimum blend in seconds for additive flinches outside idle.
pub const FLINCH_BLEND_FLOOR: f32 = 0.050;

pub(crate) fn blend_duration(requested: f32, flinch: bool, idle: bool) -> f32 {
    let requested = if requested.is_finite() {
        requested
    } else {
        0.0
    };
    requested.max(if flinch && !idle {
        FLINCH_BLEND_FLOOR
    } else {
        POSE_BLEND_FLOOR
    })
}

#[derive(Clone, Copy, Default)]
struct Offset {
    translation: Vec3,
    velocity: Vec3,
    rotation: Vec3,
    angular_velocity: Vec3,
    incoming_translation: Vec3,
    incoming_rotation: Quat,
}

pub(crate) struct Inertializer {
    offsets: Vec<Offset>,
    age: f32,
    duration: f32,
    match_velocity: bool,
}

impl Inertializer {
    pub(crate) fn heap_bytes(&self) -> usize {
        amper_client_core::vec_bytes(&self.offsets)
    }

    pub(crate) fn new(joints: usize) -> Self {
        Self {
            offsets: vec![Offset::default(); joints],
            age: 0.0,
            duration: 0.0,
            match_velocity: false,
        }
    }

    pub(crate) fn begin(
        &mut self,
        before: &Pose,
        outgoing: &Pose,
        incoming: &Pose,
        dt: f32,
        duration: f32,
    ) {
        let dt = dt.max(0.001);
        for (i, offset) in self.offsets.iter_mut().enumerate() {
            *offset = Offset {
                translation: outgoing.translations[i] - incoming.translations[i],
                velocity: ((outgoing.translations[i] - before.translations[i]) / dt)
                    .clamp_length_max(4.0),
                rotation: rotation_delta(incoming.rotations[i], outgoing.rotations[i]),
                angular_velocity: (rotation_delta(before.rotations[i], outgoing.rotations[i]) / dt)
                    .clamp_length_max(15.0),
                incoming_translation: incoming.translations[i],
                incoming_rotation: incoming.rotations[i],
            };
        }
        self.duration = duration;
        self.age = 0.0;
        self.match_velocity = true;
    }

    pub(crate) fn settling(&self) -> bool {
        self.age < self.duration
    }

    pub(crate) fn age(&self) -> f32 {
        self.age.min(self.duration)
    }

    pub(crate) fn clear(&mut self) {
        self.age = 0.0;
        self.duration = 0.0;
        self.match_velocity = false;
    }

    pub(crate) fn apply(&mut self, pose: &mut Pose, dt: f32) {
        if self.age >= self.duration {
            return;
        }
        if self.match_velocity && self.age > 0.0 {
            for (i, offset) in self.offsets.iter_mut().enumerate() {
                // The clip already contributes its own velocity. The decaying
                // offset supplies the difference from the outgoing velocity.
                let velocity = (pose.translations[i] - offset.incoming_translation) / self.age;
                let angular_velocity =
                    rotation_delta(offset.incoming_rotation, pose.rotations[i]) / self.age;
                offset.velocity = (offset.velocity - velocity).clamp_length_max(4.0);
                offset.angular_velocity =
                    (offset.angular_velocity - angular_velocity).clamp_length_max(15.0);
            }
            self.match_velocity = false;
        }
        let t = self.age / self.duration;
        let decay = 1.0 - t * t * t * (10.0 + t * (-15.0 + 6.0 * t));
        for (i, offset) in self.offsets.iter().enumerate() {
            pose.translations[i] += decay * (offset.translation + offset.velocity * self.age);
            pose.rotations[i] = (Quat::from_scaled_axis(
                decay * (offset.rotation + offset.angular_velocity * self.age),
            ) * pose.rotations[i])
                .normalize();
        }
        self.age += dt;
    }
}
