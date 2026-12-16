//! Physical bones for a rigid, unit-scale simulation skeleton.
use crate::{Pose, Skeleton};
use amper_physics::{
    World,
    rapier::{
        na::{Quaternion, UnitQuaternion},
        prelude::*,
    },
};
use glam::{Mat4, Quat, Vec3};

/// A set of jointed physics bodies corresponding to a skeleton’s bones.
pub struct Ragdoll {
    bodies: Vec<RigidBodyHandle>,
    parents: Vec<Option<usize>>,
}

fn rigid(m: Mat4) -> bool {
    m.is_finite()
        && (m.determinant() - 1.).abs() < 1e-4
        && (glam::Mat3::from_mat4(m).transpose() * glam::Mat3::from_mat4(m))
            .abs_diff_eq(glam::Mat3::IDENTITY, 1e-4)
}

fn rotation(m: Mat4) -> Quat {
    m.to_scale_rotation_translation().1.normalize()
}
impl Ragdoll {
    /// Spawn at the current animated pose. Use a reduced simulation rig without sockets.
    pub fn spawn(
        world: &mut World,
        skeleton: &Skeleton,
        pose: &Pose,
        root: Mat4,
        radius: f32,
    ) -> Result<Self, &'static str> {
        let mut globals = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(pose, root, &mut globals);
        if !radius.is_finite() || radius <= 0. || globals.iter().any(|m| !rigid(*m)) {
            return Err("physical bones need a positive radius and rigid transforms");
        }
        let mut spans = vec![Vec3::ZERO; globals.len()];
        for (i, &parent) in skeleton.parents.iter().enumerate() {
            if let Some(j) = parent
                && pose.translations[i].length_squared() > spans[j].length_squared()
            {
                spans[j] = pose.translations[i]
            }
        }
        let mut bodies = Vec::with_capacity(globals.len());
        for (i, m) in globals.into_iter().enumerate() {
            let q = rotation(m);
            let iso = Isometry::from_parts(
                m.w_axis.truncate().to_array().into(),
                UnitQuaternion::new_normalize(Quaternion::new(q.w, q.x, q.y, q.z)),
            );
            let h = world.bodies.insert(
                RigidBodyBuilder::dynamic()
                    .position(iso)
                    .angular_damping(1.),
            );
            let d = spans[i];
            let shape = if d.length() > 2. * radius {
                let end = d.normalize() * radius;
                ColliderBuilder::new(SharedShape::capsule(
                    end.to_array().into(),
                    (d - end).to_array().into(),
                    radius,
                ))
            } else {
                ColliderBuilder::ball(radius)
            };
            world.attach(h, shape.density(900.));
            if let Some(j) = skeleton.parents[i] {
                // The child rest frame defines zero swing, including authored bone roll.
                let rest = skeleton.rest.rotations[i];
                let frame = Isometry::from_parts(
                    pose.translations[i].to_array().into(),
                    UnitQuaternion::new_normalize(Quaternion::new(rest.w, rest.x, rest.y, rest.z)),
                );
                let mut joint = SphericalJointBuilder::new()
                    .contacts_enabled(false)
                    .local_frame1(frame);
                for axis in [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ] {
                    joint = joint.limits(axis, [-1.55, 1.55]);
                }
                world.joints.insert(bodies[j], h, joint, true);
            }
            bodies.push(h);
        }
        Ok(Self {
            bodies,
            parents: skeleton.parents.clone(),
        })
    }
    /// Returns rigid body handles in skeleton order.
    pub fn bodies(&self) -> &[RigidBodyHandle] {
        &self.bodies
    }
    /// Mix into a freshly sampled animation. Returns false after any body was removed.
    pub fn blend(&self, world: &World, pose: &mut Pose, root: Mat4, weight: f32) -> bool {
        if !rigid(root)
            || !weight.is_finite()
            || self.bodies.len() != pose.rotations.len()
            || self.bodies.len() != pose.translations.len()
            || self.bodies.iter().any(|&h| !world.bodies.contains(h))
        {
            return false;
        }
        let t = weight.clamp(0., 1.);
        if t == 0. {
            return true;
        }
        let transform = |i: usize| {
            let iso = world.bodies[self.bodies[i]].position();
            let q = iso.rotation.quaternion();
            Mat4::from_rotation_translation(
                Quat::from_xyzw(q.i, q.j, q.k, q.w),
                Vec3::from_array(iso.translation.vector.into()),
            )
        };
        for (i, parent) in self.parents.iter().enumerate() {
            let m = parent.map_or(root, transform).inverse() * transform(i);
            pose.translations[i] = pose.translations[i].lerp(m.w_axis.truncate(), t);
            pose.rotations[i] = crate::pose::shortest(pose.rotations[i], rotation(m), t);
        }
        true
    }
    /// Removes the ragdoll’s bodies from the supplied world. Pass the world that spawned them to
    /// avoid removing unrelated bodies with matching handles.
    pub fn remove(self, world: &mut World) {
        for h in self.bodies {
            world.remove_body(h);
        }
    }
}
