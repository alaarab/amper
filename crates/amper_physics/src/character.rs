//! Sweep one position-controlled body before advancing the world.
use crate::{
    World,
    rapier::{
        control::{CharacterLength::Absolute, KinematicCharacterController},
        prelude::*,
    },
};
use serde::{Deserialize, Serialize};

pub use crate::dim2::PlatformOnLeave;

pub struct Character {
    /// Radians from vertical.
    pub max_angle: f32,
    pub step_height: f32,
    pub min_tread: f32,
    pub snap: f32,
    pub push_mass: f32,
}
impl Default for Character {
    fn default() -> Self {
        Self {
            max_angle: std::f32::consts::FRAC_PI_4,
            step_height: 0.3,
            min_tread: 0.15,
            snap: 0.15,
            push_mass: 70.,
        }
    }
}
/// What a character keeps between ticks to leave moving platforms with their speed. Save it
/// with the world for rollback.
#[derive(Clone, Copy, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ride {
    /// What the character takes along when it jumps or walks off, with positive Y up.
    pub on_leave: PlatformOnLeave,
    /// Whether the last move ended on a floor.
    pub floor: bool,
}
#[derive(Default, Debug, PartialEq)]
pub struct Motion {
    pub translation: Vector<f32>,
    pub floor: bool,
    pub wall: bool,
    pub ceiling: bool,
}
impl Character {
    /// Supply metres/second including gravity. Sync queries after spawning.
    /// Use a single solid collider and step the world once after all moves.
    pub fn move_and_slide(
        &self,
        w: &mut World,
        handle: ColliderHandle,
        mut velocity: Vector<f32>,
    ) -> Motion {
        self.slide(w, handle, &mut velocity, None)
    }
    /// Like [`Self::move_and_slide`], and adds the speed of a kinematic platform to `velocity`
    /// on the tick the character leaves it, as [`Ride::on_leave`] says. Keep that velocity while
    /// the character is in the air.
    pub fn move_and_ride(
        &self,
        w: &mut World,
        handle: ColliderHandle,
        velocity: &mut Vector<f32>,
        ride: &mut Ride,
    ) -> Motion {
        let motion = self.slide(w, handle, velocity, Some(ride));
        ride.floor = motion.floor;
        motion
    }
    fn slide(
        &self,
        w: &mut World,
        handle: ColliderHandle,
        velocity: &mut Vector<f32>,
        ride: Option<&Ride>,
    ) -> Motion {
        const DT: f32 = 1. / 60.;
        const GAP: f32 = 0.005;
        let c = &w.colliders[handle];
        let id = c.parent().expect("character needs a body");
        assert_eq!(
            w.bodies[id].body_type(),
            RigidBodyType::KinematicPositionBased
        );
        let filter = QueryFilter::default()
            .exclude_rigid_body(id)
            .exclude_sensors()
            .groups(c.collision_groups());
        let k = KinematicCharacterController {
            offset: Absolute(GAP),
            max_slope_climb_angle: self.max_angle,
            min_slope_slide_angle: self.max_angle,
            snap_to_ground: None,
            ..Default::default()
        };
        let down = -Vector::y();
        let near = GAP * 2.;
        let limit = amper_core::det::cos(self.max_angle);
        let initial = w
            .shape_cast(c.position(), &(down * near), c.shape(), filter)
            .filter(|(_, hit)| hit.normal1.y >= limit);
        // Treat an upright capsule as having a flat sole for floor detection.
        // Its rounded shell still handles wall/ceiling sweeps. A tread can
        // support the leading part of the sole before it reaches the centre.
        let sole = c.shape().as_capsule().and_then(|capsule| {
            let axis = c.position().rotation * (capsule.segment.b - capsule.segment.a);
            if axis.x.abs() > 1e-5 || axis.z.abs() > 1e-5 {
                return None;
            }
            let center = c.position().translation.vector;
            let pose = Isometry::translation(center.x, c.compute_aabb().mins.y + GAP, center.z);
            Some((pose, Cylinder::new(GAP, capsule.radius)))
        });
        let tread_contact = |delta: Vector<f32>| {
            sole.as_ref().and_then(|(pose, shape)| {
                let mut at = *pose;
                at.translation.vector += delta;
                w.shape_cast(&at, &(down * near), shape, filter)
                    .filter(|(_, hit)| hit.normal1.y >= limit)
            })
        };
        let on_tread = |delta| tread_contact(delta).is_some();
        let sole_hit = initial
            .is_none()
            .then(|| tread_contact(Vector::zeros()))
            .flatten();
        let falling = velocity.y <= 0.;
        let edge = falling && sole_hit.is_some();
        let grounded = falling && (initial.is_some() || edge);
        // The kinematic platform underfoot and how far it takes the contact this tick.
        let platform = initial.or(sole_hit).and_then(|(floor, hit)| {
            if sole_hit.is_none() && hit.normal1.y <= 0.9999 {
                return None;
            }
            let platform = &w.bodies[w.colliders[floor].parent()?];
            if !platform.is_kinematic() {
                return None;
            }
            let carry = if platform.body_type() == RigidBodyType::KinematicPositionBased {
                platform.next_position()
                    * platform.position().inverse_transform_point(&hit.witness1)
                    - hit.witness1
            } else {
                platform.velocity_at_point(&hit.witness1) * DT
            };
            Some((floor, carry))
        });
        let leave = |carry: Vector<f32>| {
            let mut speed = carry / DT;
            match ride.map_or(PlatformOnLeave::DoNothing, |ride| ride.on_leave) {
                PlatformOnLeave::AddVelocity => {}
                PlatformOnLeave::AddUpwardVelocity => speed.y = amper_core::det::max(speed.y, 0.),
                PlatformOnLeave::DoNothing => return None,
            }
            Some(speed)
        };
        if !falling
            && ride.is_some_and(|ride| ride.floor)
            && let Some(speed) = platform.and_then(|(_, carry)| leave(carry))
        {
            *velocity += speed;
        }
        // Work in the supporting platform's frame. Excluding just its top
        // collider avoids applying Rapier's contact friction a second time.
        let mut desired = *velocity * DT;
        if edge {
            desired.y = 0.;
        }
        let mut sweep_filter = filter;
        let mut carry = Vector::zeros();
        if grounded && let Some((floor, motion)) = platform {
            carry = motion;
            desired.y = 0.;
            desired += carry;
            sweep_filter = filter.exclude_collider(floor);
        }
        let mut hits = Vec::new();
        let mut motion = Motion {
            translation: k
                .move_shape(
                    DT,
                    &w.bodies,
                    &w.colliders,
                    &w.queries,
                    c.shape(),
                    c.position(),
                    desired,
                    sweep_filter,
                    |h| hits.push(h),
                )
                .translation,
            ..Default::default()
        };

        for h in &hits {
            let y = h.hit.normal1.y;
            motion.ceiling |= y <= -limit;
            motion.wall |= y.abs() < limit;
        }
        // Probe the final footprint so walking off a ledge clears floor immediately.

        let support = |delta: Vector<f32>, distance: f32| {
            let mut pose = *c.position();
            pose.translation.vector += delta;
            w.shape_cast(&pose, &(down * distance), c.shape(), filter)
                .filter(|(_, h)| h.normal1.y >= limit)
                .map(|(_, h)| h.time_of_impact * distance)
        };

        // Measure the tread at the riser, independently of this tick's stride.
        // A rounded foot can hit the edge before its centre reaches the step.
        let forward = vector![desired.x, 0., desired.z];
        let mut stepped = false;
        if let Some(wall) = hits
            .iter()
            .find(|h| h.hit.normal1.y > 0.001 && h.hit.normal1.y < limit)
            && desired.y <= 0.
            && motion.translation.y > 0.
        {
            // Never turn a steep wall into a ramp. Stop at the safe prefix
            // of the sweep rather than lowering its end point into the wall.
            motion.translation = wall.translation_applied;
        }
        if grounded
            && motion.wall
            && self.step_height > 0.
            && let Some(dir) = forward.try_normalize(1e-5)
            && let Some(wall) = hits
                .iter()
                .find(|h| h.hit.normal1.y.abs() < limit && h.hit.normal1.dot(&dir) < 0.)
            && w.colliders[wall.handle]
                .parent()
                .is_none_or(|b| !w.bodies[b].is_dynamic())
        {
            let feet = c.compute_aabb().mins.y - GAP;
            let tread = |distance: f32| {
                let mut start = wall.hit.witness1 + dir * distance;
                start.y = feet + self.step_height + near;
                let (id, hit) =
                    w.raycast(&Ray::new(start, down), self.step_height + near, filter)?;
                (id == wall.handle && hit.normal.y >= limit)
                    .then_some(start.y - hit.time_of_impact - feet)
            };
            if let Some(height) = tread(GAP)
                && height > GAP
                && height <= self.step_height + 1e-5
                && [0.5, 1.]
                    .into_iter()
                    .all(|f| tread(self.min_tread * f).is_some_and(|h| (h - height).abs() < near))
            {
                let lift = Vector::y() * height;
                let mut raised = *c.position();
                raised.translation.vector += lift;
                if w.shape_cast(c.position(), &lift, c.shape(), filter)
                    .is_none()
                    && w.shape_cast(&raised, &forward, c.shape(), filter).is_none()
                    && (on_tread(forward + lift) || support(forward + lift, near).is_some())
                {
                    motion.translation = forward + lift;
                    motion.wall = false;
                    stepped = true;
                }
            }
        }
        let reach = if grounded { near + self.snap } else { near };
        if falling && on_tread(motion.translation - carry) {
            motion.floor = true;
        } else if let Some(d) = support(motion.translation - carry, reach) {
            motion.floor = falling;
            if motion.floor && d > near {
                motion.translation.y -= d - GAP;
            }
        }
        if grounded
            && !motion.floor
            && platform.is_some()
            && let Some(speed) = leave(carry)
        {
            *velocity += speed;
        }
        if self.push_mass > 0. && !stepped {
            k.solve_character_collision_impulses(
                DT,
                &mut w.bodies,
                &w.colliders,
                &w.queries,
                c.shape(),
                self.push_mass,
                &hits,
                filter,
            );
        }
        let next = *w.bodies[id].translation() + motion.translation;
        w.bodies[id].set_next_kinematic_translation(next);
        motion
    }
}
