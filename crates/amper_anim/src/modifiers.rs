//! Ordered pose edits. Targets, poles and ray distances are in world space.
//! Reuse one workspace across frames. Use rigid or uniformly scaled roots.
use crate::{Pose, Skeleton, solve_two_bone};
#[cfg(feature = "physics")]
use amper_physics::{
    World,
    rapier::prelude::{QueryFilter, Ray},
};
use glam::{Mat4, Quat, Vec3};

/// Inverse kinematics method for a joint chain.
#[derive(Clone, Copy)]
pub enum Solver {
    /// Pole is a direction from the base joint.
    TwoBone(
        /// World-space direction toward the preferred bend.
        Vec3,
    ),
    /// Moves joints in forward and backward passes while preserving segment lengths.
    Fabrik,
    /// Rotates joints from tip toward base to bring the tip closer to the goal.
    Ccd,
}

/// Reusable buffers for computing global transforms and solving joint chains.
#[derive(Default)]
pub struct Modifiers {
    globals: Vec<Mat4>,
    points: Vec<Vec3>,
    lengths: Vec<f32>,
    turns: Vec<Quat>,
}

/// A borrowed animation sample. Start a new pass after outside edits.
pub struct Pass<'a> {
    work: &'a mut Modifiers,
    skeleton: &'a Skeleton,
    pose: &'a mut Pose,
    root: Mat4,
}

impl Modifiers {
    /// Computes world transforms and starts an edit pass on the local pose.
    ///
    /// # Panics
    /// Panics if either pose array has fewer entries than the skeleton has bones.
    pub fn begin<'a>(
        &'a mut self,
        skeleton: &'a Skeleton,
        pose: &'a mut Pose,
        root: Mat4,
    ) -> Pass<'a> {
        self.globals.resize(skeleton.bone_count(), Mat4::IDENTITY);
        skeleton.globals(pose, root, &mut self.globals);
        Pass {
            work: self,
            skeleton,
            pose,
            root,
        }
    }
}

fn arc(a: Vec3, b: Vec3) -> Quat {
    match (a.try_normalize(), b.try_normalize()) {
        (Some(x), Some(y)) => Quat::from_rotation_arc(x, y),
        _ => Quat::IDENTITY,
    }
}
impl Pass<'_> {
    fn refresh(&mut self) {
        self.skeleton
            .globals(self.pose, self.root, &mut self.work.globals);
    }
    fn turn(&mut self, i: usize, q: Quat, weight: f32) {
        let parent = self.skeleton.parents[i].map_or(self.root, |p| self.work.globals[p]);
        let r = parent.to_scale_rotation_translation().1.normalize();
        let old = self.pose.rotations[i];
        self.pose.rotations[i] = crate::pose::shortest(
            old,
            (r.conjugate() * q * r * old).normalize(),
            weight.clamp(0., 1.),
        );
    }
    /// Advance the same chain state used by rig spring presets.
    pub fn springs(
        &mut self,
        springs: &mut [crate::Spring],
        acceleration: Vec3,
        dt: f32,
        weight: f32,
    ) {
        if weight <= 0.
            || !dt.is_finite()
            || dt < 0.
            || !weight.is_finite()
            || !acceleration.is_finite()
        {
            return;
        }
        for spring in springs {
            spring.apply_weighted(self.pose, acceleration, dt, weight.clamp(0., 1.));
        }
        self.refresh();
    }

    /// Aim a local axis, limiting the swing in radians.
    pub fn look_at(&mut self, i: usize, axis: Vec3, target: Vec3, limit: f32, weight: f32) {
        if weight <= 0. {
            return;
        }
        let Some(m) = self.work.globals.get(i) else {
            return;
        };
        if !weight.is_finite() || !target.is_finite() {
            return;
        }
        let q = arc(m.transform_vector3(axis), target - m.w_axis.truncate());
        self.turn(
            i,
            Quat::from_scaled_axis(q.to_scaled_axis().clamp_length_max(limit.max(0.))),
            weight,
        );
        self.refresh();
    }
    /// Return final tip error, or None for a malformed chain. The tip is included.
    pub fn solve(
        &mut self,
        chain: &[usize],
        goal: Vec3,
        solver: Solver,
        iterations: u32,
        weight: f32,
    ) -> Option<f32> {
        if chain.len() < 2
            || !goal.is_finite()
            || !weight.is_finite()
            || chain
                .windows(2)
                .any(|w| self.skeleton.parents.get(w[1]) != Some(&Some(w[0])))
        {
            return None;
        }
        let w = &mut self.work;
        w.points.clear();
        w.points
            .extend(chain.iter().map(|&i| w.globals[i].w_axis.truncate()));
        w.lengths.clear();
        w.lengths
            .extend(w.points.windows(2).map(|p| p[0].distance(p[1])));
        if w.lengths.iter().any(|&l| l <= 1e-4) {
            return None;
        }
        let p = &mut w.points;
        let n = p.len() - 1;
        let base = p[0];
        let count = iterations.clamp(1, 64);
        if weight <= 0. {
            return Some(p[n].distance(goal));
        }
        let reach: f32 = w.lengths.iter().sum();
        // A perfectly straight chain has zero angular gradient for an
        // axial target. Seed a deterministic bend without changing lengths.
        let axis = (p[1] - base).normalize();
        // FABRIK replaces the tip with the target before its first sweep.
        // Only the interior joints can supply a bend in that sweep.
        let last = if matches!(solver, Solver::Fabrik) {
            n - 1
        } else {
            n
        };
        if !matches!(solver, Solver::TwoBone(_))
            && n > 1
            && (goal - base).cross(axis).length_squared() < 1e-10
            && goal.distance(base) < reach
            && goal.distance_squared(p[n]) > 1e-8
            && p[1..=last]
                .iter()
                .all(|v| (*v - base).cross(axis).length_squared() < 1e-10)
        {
            // Completely folded tips have no base-to-tip axis. Rebuild
            // a shallow arc toward the target using the first link as fallback.
            let forward = (goal - base).normalize_or(axis);
            let normal = forward.any_orthonormal_vector();
            for i in 0..n {
                let angle = 0.6 * (i as f32 / (n - 1) as f32 - 0.5);
                p[i + 1] = p[i] + Quat::from_axis_angle(normal, angle) * forward * w.lengths[i];
            }
        }
        match solver {
            Solver::Ccd | Solver::Fabrik if goal.distance(base) >= reach => {
                let direction = (goal - base).normalize();
                for i in 0..n {
                    p[i + 1] = p[i] + direction * w.lengths[i];
                }
            }
            Solver::TwoBone(pole) => {
                if n != 2 || !pole.is_finite() {
                    return None;
                }
                (p[1], p[2]) = solve_two_bone(
                    base,
                    goal,
                    [w.lengths[0], w.lengths[1]],
                    f32::MAX,
                    pole,
                    p[1] - base,
                );
            }
            Solver::Fabrik => {
                for _ in 0..count {
                    p[n] = goal;
                    for i in (0..n).rev() {
                        p[i] = p[i + 1] + (p[i] - p[i + 1]).normalize_or(Vec3::X) * w.lengths[i];
                    }
                    p[0] = base;
                    for i in 0..n {
                        p[i + 1] =
                            p[i] + (p[i + 1] - p[i]).normalize_or(Vec3::NEG_X) * w.lengths[i];
                    }
                    if p[n].distance_squared(goal) < 1e-8 {
                        break;
                    }
                }
            }
            Solver::Ccd => {
                for _ in 0..count {
                    for i in (0..n).rev() {
                        let center = p[i];
                        let q = arc(p[n] - center, goal - center);
                        for x in &mut p[i + 1..] {
                            *x = center + q * (*x - center)
                        }
                    }
                    if p[n].distance_squared(goal) < 1e-8 {
                        break;
                    }
                }
            }
        }
        if n == 2
            && matches!(solver, Solver::Fabrik | Solver::Ccd)
            && p[n].distance_squared(goal) > 1e-8
        {
            let pole = p[1] - base;
            let fallback = w.globals[chain[1]].w_axis.truncate() - base;
            (p[1], p[2]) = solve_two_bone(
                base,
                goal,
                [w.lengths[0], w.lengths[1]],
                reach,
                pole,
                fallback,
            );
        }
        // Transport solved directions down the original hierarchy before blending.
        w.turns.clear();
        let mut inherited = Quat::IDENTITY;
        for (i, pair) in chain.windows(2).enumerate() {
            let old = (w.globals[pair[1]].w_axis - w.globals[pair[0]].w_axis).truncate();
            let delta = arc(old, inherited.conjugate() * (p[i + 1] - p[i]));
            w.turns.push(delta);
            inherited = (inherited * delta).normalize();
        }
        for (k, &bone) in chain[..n].iter().enumerate() {
            self.turn(bone, self.work.turns[k], weight);
        }
        self.refresh();
        Some(self.work.globals[chain[n]].w_axis.truncate().distance(goal))
    }

    #[cfg(feature = "physics")]
    /// Probe above and below the animated ankle. Filter out the character itself.
    pub fn plant(
        &mut self,
        world: &World,
        filter: QueryFilter<'_>,
        leg: [usize; 3],
        foot: FootProbe,
    ) -> Option<f32> {
        if !foot.range.is_finite() || foot.range <= 0. || !foot.sole.is_finite() {
            return None;
        }
        let ankle = leg[2];
        let start = self.work.globals.get(ankle)?.w_axis.truncate() + Vec3::Y * foot.range;
        let ray = Ray::new(start.to_array().into(), [0., -1., 0.].into());
        let (_, hit) = world.raycast(&ray, foot.range * 2., filter)?;
        let normal = Vec3::new(hit.normal.x, hit.normal.y, hit.normal.z);
        if normal.y <= 0. {
            return None;
        }
        let goal = start - Vec3::Y * hit.time_of_impact + normal * foot.sole;
        let error = self.solve(&leg, goal, Solver::TwoBone(foot.pole), 1, foot.weight)?;
        let up = self.work.globals[ankle].transform_vector3(Vec3::Y);
        self.turn(ankle, arc(up, normal), foot.weight);
        self.refresh();
        Some(error)
    }
}

#[cfg(feature = "physics")]
/// Settings for a downward ground query and leg adjustment.
#[derive(Clone, Copy)]
pub struct FootProbe {
    /// Positive finite distance in metres to search both above and below the ankle.
    pub range: f32,
    /// Finite ankle offset from the hit point in metres along the surface normal.
    pub sole: f32,
    /// World-space direction from the hip toward the preferred knee bend.
    pub pole: Vec3,
    /// Finite leg and ankle influence, clamped to 0–1.
    pub weight: f32,
}
