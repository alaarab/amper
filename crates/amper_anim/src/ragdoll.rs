//! Physical bones for a rigid, unit-scale simulation skeleton.
use crate::{Pose, Skeleton};
use amper_physics::{
    World,
    rapier::{
        na::{Quaternion, UnitQuaternion},
        parry::query::contact,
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

fn isometry(at: Vec3, q: Quat) -> Isometry<Real> {
    Isometry::from_parts(
        at.to_array().into(),
        UnitQuaternion::new_normalize(Quaternion::new(q.w, q.x, q.y, q.z)),
    )
}

/// How far a joint may turn about each axis of its frame, in radians.
struct Limits {
    /// The axes of the joint in the bone's rest frame.
    axes: Quat,
    angles: [[f32; 2]; 3],
}

impl Limits {
    const LOOSE: Self = Self {
        axes: Quat::IDENTITY,
        angles: [[-1.55, 1.55]; 3],
    };

    /// Makes room for `turn`, the bone's rotation from its rest pose. The solver would turn a
    /// joint that starts outside its limits back within one tick, which throws the body.
    fn include(&mut self, turn: Quat) {
        let turn = self.axes.inverse() * turn * self.axes;
        let turn = if turn.w < 0. { -turn } else { turn };
        for ([low, high], sine) in self.angles.iter_mut().zip([turn.x, turn.y, turn.z]) {
            let angle = 2. * sine.clamp(-1., 1.).asin();
            *low = low.min(angle);
            *high = high.max(angle);
            // At a half-turn, reconstructing the body frames can select either quaternion sign.
            if turn.w <= 1e-5 {
                *low = low.min(-angle);
                *high = high.max(-angle);
            }
        }
    }
}

/// Measure both segments in the knee's local frame so a turned hip or root cannot flip the bend.
fn knee_limits(
    skeleton: &Skeleton,
    pose: &Pose,
    knee: usize,
    lower: usize,
    forward: Vec3,
) -> Option<Limits> {
    let segments = |p: &Pose| {
        let thigh = p.rotations[knee].normalize().inverse() * p.translations[knee];
        Some((
            thigh.try_normalize()?,
            p.translations[lower].try_normalize()?,
        ))
    };
    let (thigh, shin) = segments(&skeleton.rest)?;
    let toes = forward.length_squared() >= 1e-6;
    let mut axis = if toes {
        forward.cross(shin).try_normalize()?
    } else {
        let (upper, lower) = segments(pose)?;
        let bend = upper.cross(lower);
        // Within about ten degrees of straight or fully folded, the direction is unclear.
        if bend.length() < 0.17 {
            return None;
        }
        bend.normalize()
    };
    let mut bent = thigh.cross(shin).dot(axis).atan2(thigh.dot(shin));
    // A creature whose rest pose shows a knee that bends away from the toes.
    if toes && bent < -0.17 {
        (axis, bent) = (-axis, -bent);
    }
    // From just past straight to the calf against the thigh.
    let angles = [[-0.05 - bent, 2.6 - bent], [-0.2, 0.2], [-0.2, 0.2]];
    let axes = Quat::from_rotation_arc(Vec3::X, axis);
    Some(Limits { axes, angles })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Base,
    Knee,
    Hock,
    Foot,
    Toes,
    Helper,
    Other,
}

// Match whole words in names such as front_knee_l and LeftFoot.
fn leg_part(name: &str) -> Part {
    let mut words = String::new();
    let mut lower = false;
    for c in name.chars() {
        if lower && c.is_ascii_uppercase() {
            words.push(' ');
        }
        words.push(c.to_ascii_lowercase());
        lower = c.is_ascii_lowercase();
    }
    let mut part = Part::Other;
    for word in words.split(|c: char| !c.is_ascii_alphabetic()) {
        part = match word {
            "ik" | "fk" | "target" | "pole" | "ctrl" | "ctl" | "mch" | "twist" | "roll"
            | "helper" | "end" | "nub" | "tip" | "socket" | "ref" | "null" => {
                return Part::Helper;
            }
            "hips" | "pelvis" | "root" => Part::Base,
            "knee" => Part::Knee,
            "hock" => Part::Hock,
            "foot" | "ankle" if part != Part::Toes => Part::Foot,
            "toe" | "toes" | "toebase" | "ball" => Part::Toes,
            _ => part,
        };
    }
    part
}

/// Follow each foot up to the point where its leg joins the body.
fn knees(skeleton: &Skeleton, pose: &Pose) -> Vec<(usize, Limits)> {
    let parts: Vec<_> = skeleton
        .skin()
        .bones
        .iter()
        .map(|bone| leg_part(&bone.name))
        .collect();
    let parents = &skeleton.parents;
    let mut children = vec![0; parts.len()];
    for &parent in parents.iter().flatten() {
        children[parent] += 1;
    }
    let feet = parts
        .iter()
        .enumerate()
        .filter_map(|(i, &part)| (part == Part::Foot).then_some(i));
    let infer_knees = feet.clone().count() <= 2;
    let mut rest = vec![Mat4::IDENTITY; parts.len()];
    skeleton.globals(&skeleton.rest, Mat4::IDENTITY, &mut rest);
    feet.filter_map(|foot| {
        let mut named = None;
        let mut lower = foot;
        let mut segments = 0;
        let mut plain = infer_knees;
        for bone in std::iter::successors(parents[foot], |&i| parents[i]) {
            if parts[bone] == Part::Base || children[bone] != 1 {
                break;
            }
            if parts[bone] == Part::Knee {
                if named.is_some() {
                    return None;
                }
                named = Some((bone, lower));
            }
            plain &= parts[bone] == Part::Other;
            lower = bone;
            segments += 1;
        }
        let (knee, lower) = match named {
            Some(pair) => pair,
            None if plain && segments == 2 => (parents[foot]?, foot),
            None => return None,
        };
        let mut forward = parts
            .iter()
            .enumerate()
            .filter(|&(i, part)| parents[i] == Some(foot) && *part == Part::Toes)
            .map(|(i, _)| (rest[i].w_axis - rest[foot].w_axis).truncate())
            .sum::<Vec3>();
        forward.y = 0.;
        let local = rotation(rest[knee]).inverse() * forward;
        Some((knee, knee_limits(skeleton, pose, knee, lower, local)?))
    })
    .collect()
}

impl Ragdoll {
    /// Spawn at the current animated pose. Use a reduced simulation rig without sockets.
    ///
    /// Named knees and knees on simple two-bone legs bend one way when the toes or the
    /// animated bend show the direction. The starting pose is always within the joint limits.
    /// Bones that overlap in it never collide.
    pub fn spawn(
        world: &mut World,
        skeleton: &Skeleton,
        pose: &Pose,
        root: Mat4,
        radius: f32,
    ) -> Result<Self, &'static str> {
        let mut globals = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(pose, root, &mut globals);
        if !rigid(root) || !radius.is_finite() || radius <= 0. || globals.iter().any(|m| !rigid(*m))
        {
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
        let mut knees = knees(skeleton, pose);
        let mut bodies = Vec::with_capacity(globals.len());
        let mut shapes: Vec<(Isometry<Real>, SharedShape)> = Vec::with_capacity(globals.len());
        for (i, m) in globals.into_iter().enumerate() {
            let iso = isometry(m.w_axis.truncate(), rotation(m));
            let h = world.bodies.insert(
                RigidBodyBuilder::dynamic()
                    .position(iso)
                    .angular_damping(1.),
            );
            let d = spans[i];
            let shape = if d.length() > 2. * radius {
                let end = d.normalize() * radius;
                SharedShape::capsule(end.to_array().into(), (d - end).to_array().into(), radius)
            } else {
                SharedShape::ball(radius)
            };
            world.attach(h, ColliderBuilder::new(shape.clone()).density(900.));
            // A disabled joint still filters contacts without linking the bodies for sleep.
            for (j, (other, other_shape)) in shapes.iter().enumerate() {
                if skeleton.parents[i] != Some(j)
                    && let Ok(Some(hit)) = contact(&iso, &*shape, other, &**other_shape, 0.)
                    && hit.dist < 0.
                {
                    let mut apart = GenericJointBuilder::new(JointAxesMask::empty())
                        .contacts_enabled(false)
                        .build();
                    apart.set_enabled(false);
                    world.joints.insert(bodies[j], h, apart, false);
                }
            }
            shapes.push((iso, shape));
            if let Some(j) = skeleton.parents[i] {
                // The child rest frame defines zero swing, including authored bone roll.
                let rest = skeleton.rest.rotations[i].normalize();
                let mut limits = knees
                    .iter()
                    .position(|&(knee, _)| knee == i)
                    .map_or(Limits::LOOSE, |at| knees.swap_remove(at).1);
                limits.include(rest.inverse() * pose.rotations[i].normalize());
                let mut joint = SphericalJointBuilder::new()
                    .contacts_enabled(false)
                    .local_frame1(isometry(pose.translations[i], rest * limits.axes))
                    .local_frame2(isometry(Vec3::ZERO, limits.axes));
                let axes = [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ];
                for (axis, angles) in axes.into_iter().zip(limits.angles) {
                    joint = joint.limits(axis, angles);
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
