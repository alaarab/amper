//! Foot contacts, ground placement and two-bone leg kinematics.

use amper_client_core::{Error, IdMap};
use glam::{Mat4, Quat, Vec3};
use serde::Deserialize;

use crate::{
    Pose, Skeleton,
    pose::{rotation_delta, shortest},
};

#[derive(Clone, Copy)]
pub(crate) struct Leg {
    pub(crate) hip: usize,
    pub(crate) knee: usize,
    pub(crate) ankle: usize,
    pub(crate) toe: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub yaw: f32,
    stride: [f32; 2],
    drop: f32,
    reach: f32,
    pub release: Option<f32>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            yaw: 60.0_f32.to_radians(),
            stride: [0.45, 1.55],
            drop: 0.13,
            reach: 0.99,
            release: None,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
pub(crate) struct FootPlacement {
    #[serde(rename = "Default")]
    default: FootPreset,
    units: IdMap<String, FootPreset>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct FootPreset {
    pelvis: Option<String>,
    torso: Option<String>,
    left: LegPreset,
    right: LegPreset,
    max_yaw: Option<f32>,
    min_stride: Option<f32>,
    max_stride: Option<f32>,
    max_pelvis_drop: Option<f32>,
    reach: Option<f32>,
    release_seconds: Option<f32>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct LegPreset {
    hip: Option<String>,
    knee: Option<String>,
    ankle: Option<String>,
    toe: Option<String>,
}

impl FootPlacement {
    fn resolve(&self, unit: &str) -> (&FootPreset, &FootPreset) {
        (self.units.get(unit).unwrap_or(&self.default), &self.default)
    }

    fn limits(unit: &FootPreset, default: &FootPreset) -> Result<Limits, Error> {
        let yaw = unit.max_yaw.or(default.max_yaw).unwrap_or(60.0);
        let min = unit.min_stride.or(default.min_stride).unwrap_or(0.45);
        let max = unit.max_stride.or(default.max_stride).unwrap_or(1.55);
        let drop = unit
            .max_pelvis_drop
            .or(default.max_pelvis_drop)
            .unwrap_or(0.13);
        let reach = unit.reach.or(default.reach).unwrap_or(0.99);
        let release = unit.release_seconds.or(default.release_seconds);
        let rule = if !(0.0..=60.0).contains(&yaw) {
            "\"MaxYaw\" must be from 0 to 60 degrees"
        } else if !min.is_finite() || min <= 0.0 || min > 1.0 {
            "\"MinStride\" must be above 0 and at most 1"
        } else if !max.is_finite() || max < 1.0 {
            "\"MaxStride\" must be a finite number, 1 or more"
        } else if !drop.is_finite() || drop < 0.0 {
            "\"MaxPelvisDrop\" must be a finite number of metres, 0 or more"
        } else if !(0.0..=1.0).contains(&reach) || reach == 0.0 {
            "\"Reach\" must be above 0 and at most 1"
        } else if release.is_some_and(|v| !v.is_finite() || v <= 0.0) {
            "\"ReleaseSeconds\" must be a finite number above 0"
        } else {
            ""
        };
        if !rule.is_empty() {
            return Err(rule.into());
        }
        Ok(Limits {
            yaw: yaw.to_radians(),
            stride: [min, max],
            drop,
            reach,
            release: release.map(|seconds| seconds.max(0.060)),
        })
    }

    pub(crate) fn validate(&self) -> Result<(), Error> {
        Self::limits(&self.default, &self.default)
            .map_err(|error| format!("FootPlacement Default: {error}"))?;
        for (name, spec) in &self.units {
            Self::limits(spec, &self.default)
                .map_err(|error| format!("FootPlacement Units {name:?}: {error}"))?;
        }
        Ok(())
    }

    pub(crate) fn bind(&self, name: &str, skeleton: &Skeleton) -> Result<Feet, Error> {
        let (unit, default) = self.resolve(name);
        let pelvis = joint(skeleton, &unit.pelvis, &default.pelvis, "pelvis")?;
        let torso = joint(skeleton, &unit.torso, &default.torso, "spine_01")?;
        let name = |index: usize| skeleton.skin.bones[index].name.as_str();
        let leg = |side: &str, unit: &LegPreset, default: &LegPreset, names: [&str; 4]| {
            let hip = joint(skeleton, &unit.hip, &default.hip, names[0])?;
            let knee = joint(skeleton, &unit.knee, &default.knee, names[1])?;
            let ankle = joint(skeleton, &unit.ankle, &default.ankle, names[2])?;
            let toe = joint(skeleton, &unit.toe, &default.toe, names[3])?;
            let rule = if skeleton.parents[knee] != Some(hip) {
                Some(("Knee", knee, "a child of the hip", hip))
            } else if skeleton.parents[ankle] != Some(knee) {
                Some(("Ankle", ankle, "a child of the knee", knee))
            } else if !descends_from(skeleton, toe, ankle) {
                Some(("Toe", toe, "below the ankle", ankle))
            } else if !descends_from(skeleton, hip, pelvis) {
                Some(("Hip", hip, "below the pelvis", pelvis))
            } else {
                None
            };
            if let Some((field, bone, rule, other)) = rule {
                return Err(format!(
                    "{side}: {field} {:?} is not {rule}, {:?}",
                    name(bone),
                    name(other)
                )
                .into());
            }
            Ok::<_, Error>(Leg {
                hip,
                knee,
                ankle,
                toe,
            })
        };
        if torso == pelvis || !descends_from(skeleton, torso, pelvis) {
            return Err(format!(
                "Torso {:?} is not below the pelvis, {:?}",
                name(torso),
                name(pelvis)
            )
            .into());
        }
        let legs = [
            leg(
                "Left",
                &unit.left,
                &default.left,
                ["thigh_l", "calf_l", "foot_l", "ball_l"],
            )?,
            leg(
                "Right",
                &unit.right,
                &default.right,
                ["thigh_r", "calf_r", "foot_r", "ball_r"],
            )?,
        ];
        Ok(Feet::new(
            skeleton,
            pelvis,
            torso,
            legs,
            Self::limits(unit, default)?,
        ))
    }
}

fn joint(
    skeleton: &Skeleton,
    unit: &Option<String>,
    default: &Option<String>,
    name: &str,
) -> Result<usize, Error> {
    crate::graph::joint(
        skeleton,
        unit.as_deref().or(default.as_deref()).unwrap_or(name),
    )
}

fn descends_from(skeleton: &Skeleton, mut joint: usize, ancestor: usize) -> bool {
    while let Some(parent) = skeleton.parents[joint] {
        if parent == ancestor {
            return true;
        }
        joint = parent;
    }
    false
}

#[derive(Clone, Copy)]
pub(crate) struct Feet {
    pub(crate) pelvis: usize,
    pub(crate) torso: usize,
    pub(crate) legs: [Leg; 2],
    pub(crate) forward: Vec3,
    pub(crate) limits: Limits,
    dash_axes: [Vec3; 7],
    pelvis_down: Vec3,
    rest_ankles: [Vec3; 2],
    rest_toe_pitch: [f32; 2],
}

impl Feet {
    pub(crate) fn bind(
        skeleton: &Skeleton,
        ankles: &[String; 2],
        toes: &[String; 2],
    ) -> Result<Self, Error> {
        let bone = |name: &str| skeleton.find(name).ok_or_else(|| format!("missing {name}"));
        let leg = |side: usize| -> Result<Leg, Error> {
            let ankle = bone(&ankles[side])?;
            let knee = skeleton.parents[ankle].ok_or("missing knee")?;
            let hip = skeleton.parents[knee].ok_or("missing thigh")?;
            let toe = skeleton.find(&toes[side]).unwrap_or(ankle);
            Ok(Leg {
                hip,
                knee,
                ankle,
                toe,
            })
        };
        let legs = [leg(0)?, leg(1)?];
        let pelvis = skeleton.parents[legs[0].hip].ok_or("missing pelvis")?;
        let torso = bone("spine_01")?;
        Ok(Self::new(skeleton, pelvis, torso, legs, Limits::default()))
    }

    fn new(
        skeleton: &Skeleton,
        pelvis: usize,
        torso: usize,
        legs: [Leg; 2],
        limits: Limits,
    ) -> Self {
        let mut global = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(&skeleton.rest, Mat4::IDENTITY, &mut global);
        let forward = legs
            .iter()
            .map(|leg| point(global[leg.toe]) - point(global[leg.ankle]))
            .sum::<Vec3>();
        let forward = if forward.z >= 0.0 {
            Vec3::Z
        } else {
            Vec3::NEG_Z
        };
        let parent = |joint: usize| skeleton.parents[joint].map_or(Mat4::IDENTITY, |i| global[i]);
        let [left, right] = legs;
        let joints = [
            torso,
            left.hip,
            left.knee,
            left.ankle,
            right.hip,
            right.knee,
            right.ankle,
        ];
        let pitch_axis = Vec3::Y.cross(forward);
        let dash_axes = joints.map(|j| {
            parent(j)
                .inverse()
                .transform_vector3(pitch_axis)
                .normalize()
        });
        let pelvis_down = parent(pelvis).inverse().transform_vector3(Vec3::NEG_Y);
        let rest_ankles = legs.map(|leg| flat(point(global[leg.ankle]) - point(global[pelvis])));
        let rest_toe_pitch = legs.map(|leg| {
            let toe = point(global[leg.toe]) - point(global[leg.ankle]);
            toe.y.atan2(flat(toe).length())
        });
        Self {
            pelvis,
            torso,
            legs,
            forward,
            limits,
            dash_axes,
            pelvis_down,
            rest_ankles,
            rest_toe_pitch,
        }
    }

    pub(crate) fn dash_pose(&self, pose: &mut Pose, lead: usize) {
        pose.translations[self.pelvis] += self.pelvis_down * 0.09;
        let lean = Quat::from_axis_angle(self.dash_axes[0], 20.0_f32.to_radians());
        pose.rotations[self.torso] = (lean * pose.rotations[self.torso]).normalize();
        for (side, leg) in self.legs.iter().enumerate() {
            let angles: [f32; 3] = if side == lead {
                [-28.0, 36.0, -8.0]
            } else {
                [5.0, 29.0, -27.0]
            };
            for (i, (joint, angle)) in [leg.hip, leg.knee, leg.ankle]
                .into_iter()
                .zip(angles)
                .enumerate()
            {
                let turn =
                    Quat::from_axis_angle(self.dash_axes[1 + side * 3 + i], angle.to_radians());
                pose.rotations[joint] = (turn * pose.rotations[joint]).normalize();
            }
        }
    }
}

pub(crate) fn point(matrix: Mat4) -> Vec3 {
    matrix.w_axis.truncate()
}

fn rotation(matrix: Mat4) -> Quat {
    matrix.to_scale_rotation_translation().1.normalize()
}

pub(crate) fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

pub(crate) fn angle_delta(from: f32, to: f32) -> f32 {
    (to - from + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI
}

pub(crate) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// Tight contacts in short gaits and lateral steps benefit from the
// ankle's authored roll instead of fixing it at its landing orientation.
fn contact_roll(stride_yaw: f32, cycle_seconds: f32, ease: f32) -> f32 {
    let cadence = 1.0 - smooth((cycle_seconds - 6.0 * ease) / (3.0 * ease));
    let lateral = smooth((angle_delta(0.0, stride_yaw).abs() - 0.55) / 0.75);
    cadence.max(lateral)
}

fn approach(from: f32, to: f32, step: f32) -> f32 {
    from + (to - from).clamp(-step, step)
}

fn perpendicular(v: Vec3, axis: Vec3) -> Vec3 {
    v - axis * v.dot(axis)
}

/// Solves for knee and ankle positions in metres, bending toward `pole` with `forward` as fallback.
/// Segments at or below 0.1 mm yield `(hip, hip)`. Otherwise the minimum hip-to-ankle
/// distance of `abs(thigh - calf) + 0.0001` metres overrides a smaller `reach`.
///
/// # Panics
/// Panics if neither segment is at or below 0.1 mm and the difference between their lengths
/// is NaN.
pub fn solve_two_bone(
    hip: Vec3,
    target: Vec3,
    lengths: [f32; 2],
    reach: f32,
    pole: Vec3,
    forward: Vec3,
) -> (Vec3, Vec3) {
    let [thigh, calf] = lengths;
    if thigh <= 1e-4 || calf <= 1e-4 {
        return (hip, hip);
    }
    let ray = target - hip;
    let distance = ray.length();
    let axis = if distance > 0.00001 {
        ray / distance
    } else {
        Vec3::NEG_Y
    };
    let min = (thigh - calf).abs() + 0.0001;
    let distance = distance.clamp(min, reach.min(thigh + calf).max(min));
    let mut bend = perpendicular(pole, axis);
    if bend.length_squared() < 0.0001 {
        bend = perpendicular(forward, axis);
    }
    if bend.length_squared() < 0.0001 {
        bend = perpendicular(if axis.y.abs() < 0.9 { Vec3::Y } else { Vec3::X }, axis);
    }
    let along = (thigh * thigh - calf * calf + distance * distance) / (2.0 * distance);
    let height = (thigh * thigh - along * along).max(0.0).sqrt();
    (
        hip + axis * along + bend.normalize() * height,
        hip + axis * distance,
    )
}

fn required_drop(hip: Vec3, goal: Vec3, reach: f32) -> f32 {
    let offset = hip - goal;
    if offset.y <= 0.0 || offset.length_squared() <= reach * reach {
        return 0.0;
    }
    offset.y
        - (reach * reach - flat(offset).length_squared())
            .max(0.0)
            .sqrt()
}

#[derive(Default)]
struct Lock {
    anchor: Vec3,
    offset: Vec3,
    rotation: Quat,
    blend: f32,
    planted: bool,
}

impl Lock {
    fn step(
        &mut self,
        contact: bool,
        free: Vec3,
        landing: Vec3,
        landing_rotation: Quat,
        increment: f32,
        firm: bool,
    ) -> Vec3 {
        if contact {
            if !self.planted && (firm || self.blend == 0.0) {
                self.anchor = landing;
                self.rotation = landing_rotation;
            } else if !self.planted {
                self.anchor = free + self.offset;
            }
            self.offset = self.anchor - free;
        }
        self.planted = contact;
        self.blend = if firm && contact {
            1.0
        } else {
            approach(self.blend, f32::from(contact), increment)
        };
        if firm {
            free.lerp(self.anchor, self.weight())
        } else {
            free + self.offset * self.weight()
        }
    }

    fn weight(&self) -> f32 {
        smooth(self.blend)
    }
}

#[derive(Default)]
struct LegState {
    lock: Lock,
    /// A clip on another layer took the foot off the ground, or moved it away.
    released: bool,
    /// It was planted where a clip on another layer had it.
    borrowed: bool,
    /// The body moved too far away from it while a contact mark held it.
    outrun: bool,
    ankle: Vec3,
    toe: Vec3,
    rotation: Quat,
    anchor_toe: Vec3,
    correction: [Quat; 3],
    displayed: [Quat; 3],
}

#[derive(Default)]
pub(crate) struct FootLocks {
    legs: [LegState; 2],
    support: Option<usize>,
    swing: Option<Swing>,
    settle: f32,
    stopped: bool,
    have_feet: bool,
    was_moving: bool,
    warp_yaw: f32,
    stride_yaw: f32,
    stride: f32,
    drop: f32,
    hip_height: f32,
}

struct Swing {
    from: Vec3,
    to: Vec3,
    from_rotation: Quat,
    turn_radians: f32,
    age: f32,
    duration: f32,
}

pub(crate) struct Pivot {
    pub aim: f32,
    pub remaining: f32,
}

pub(crate) struct Step {
    pub root: Mat4,
    pub yaw: f32,
    pub pivot: Option<Pivot>,
    pub velocity: Vec3,
    pub pose_speed: f32,
    pub stationary_support: bool,
    pub procedural_stop: bool,
    pub starting: bool,
    pub reverse_cycle: bool,
    pub warp: f32,
    pub stride_warp: bool,
    pub stride_yaw: Option<f32>,
    pub ground: [f32; 2],
    /// Where the clip has its floor, however uneven the ground below it is.
    pub clip_floor: [f32; 2],
    pub queried: [bool; 2],
    pub terrain: [Option<f32>; 2],
    pub contacts: [bool; 2],
    pub near_contact: [bool; 2],
    /// How much of the legs other layers show instead of the one the contacts come from.
    pub cover: f32,
    /// The contacts of the clip that shows most of them, if it has any marks.
    pub marks: Option<[bool; 2]>,
    pub cycle_seconds: Option<f32>,
    pub dt: f32,
    pub ease: f32,
}

impl FootLocks {
    /// Returns 0 for left or 1 for right, preferring the sole planted foot. On a tie the right
    /// toe must be over 2 mm lower to win.
    ///
    /// # Panics
    /// Panics if a tie requires a toe index outside `global`.
    pub fn planted(&self, feet: &Feet, global: &[Mat4]) -> usize {
        match (self.legs[0].lock.planted, self.legs[1].lock.planted) {
            (true, false) => 0,
            (false, true) => 1,
            _ => {
                let [left, right] = feet.legs.map(|leg| point(global[leg.toe]).y);
                usize::from(right + 0.002 < left)
            }
        }
    }

    /// Lets go of everything that is a place in the world, for a rig that is somewhere else now.
    /// What belongs to the body itself, such as the knee's correction, goes on.
    pub(crate) fn forget_place(&mut self) {
        for leg in &mut self.legs {
            leg.lock = Lock::default();
        }
        self.support = None;
        self.swing = None;
        self.settle = 0.0;
        self.have_feet = false;
    }

    pub(crate) fn contacts(&self) -> [bool; 2] {
        self.legs.each_ref().map(|leg| leg.lock.planted)
    }

    /// Returns left and right lock strengths from 0 (free) to 1 (fully locked).
    pub fn weights(&self) -> [f32; 2] {
        self.legs.each_ref().map(|leg| leg.lock.weight())
    }

    fn support_contacts(&mut self, feet: &Feet, global: &[Mat4], step: &Step) -> [bool; 2] {
        if let Some(pivot) = &step.pivot {
            if self.swing.is_none() && self.have_feet {
                let origin = point(step.root);
                let support = self.support.unwrap_or_else(|| {
                    let [left, right] = &self.legs;
                    // With both feet on the floor, use the one closer to the
                    // turn axis so the rotating pelvis stays within reach.
                    if left.lock.planted
                        && right.lock.planted
                        && (left.toe.y - right.toe.y).abs() < 0.04
                    {
                        usize::from(
                            flat(right.ankle - origin).length_squared()
                                < flat(left.ankle - origin).length_squared(),
                        )
                    } else {
                        usize::from(right.toe.y < left.toe.y)
                    }
                });
                let swing = &self.legs[1 - support];
                let turn_radians = angle_delta(step.yaw, pivot.aim);
                let turn = Quat::from_rotation_y(turn_radians);
                self.support = Some(support);
                self.swing = Some(Swing {
                    from: swing.ankle,
                    to: origin + turn * (swing.ankle - origin),
                    from_rotation: swing.rotation,
                    turn_radians,
                    age: 0.0,
                    duration: pivot.remaining + 0.035,
                });
            }
            self.settle = 0.13_f32.max(step.ease);
        } else if self.was_moving && self.support.is_none() {
            self.support = Some(self.planted(feet, global));
            self.settle = 0.13_f32.max(step.ease);
        } else {
            self.settle -= step.dt;
            if self.settle <= 0.0 {
                self.swing = None;
            }
        }
        // During idle the settled stance remains available for a turn command.
        // The free leg starts its step only once the new heading is commanded.
        if self.settle <= 0.0 {
            let [left, right] = feet.legs.map(|leg| point(global[leg.toe]).y);
            let [displayed_left, displayed_right] = self.legs.each_ref().map(|leg| leg.toe.y);
            // A foot still descending from a turn cannot take over as support.
            let lower = if self.have_feet && (displayed_left - displayed_right).abs() > 0.08 {
                Some(usize::from(displayed_right < displayed_left))
            } else if (left - right).abs() > 0.006 {
                Some(usize::from(right < left))
            } else {
                None
            };
            self.support = lower.or(self.support).or(Some(0));
        }
        [self.support == Some(0), self.support == Some(1)]
    }

    pub(crate) fn apply(
        &mut self,
        feet: &Feet,
        skeleton: &Skeleton,
        pose: &mut Pose,
        global: &mut [Mat4],
        step: Step,
    ) {
        let speed = step.velocity.length();
        let moving = speed > 0.3;
        // Keep the feet that land during a stop planted as the take hands
        // off to idle. A pivot or renewed movement takes over the stance.
        if moving || step.pivot.is_some() {
            self.stopped = false;
        } else if step.procedural_stop || (self.was_moving && !step.stationary_support) {
            self.stopped = true;
        }
        let support = step.pivot.is_some() || (!moving && step.stationary_support && !self.stopped);
        let contacts = if !support {
            self.support = None;
            self.swing = None;
            self.settle = 0.0;
            step.contacts
        } else {
            self.support_contacts(feet, global, &step)
        };
        let center = point(global[feet.pelvis]);
        let authored = feet.legs.map(|leg| point(global[leg.ankle]));
        let travel = step.velocity.normalize_or_zero();

        let desired_yaw = step.warp;
        self.warp_yaw = approach(self.warp_yaw, desired_yaw, 460.0_f32.to_radians() * step.dt);
        let target_yaw = step.stride_yaw.unwrap_or(desired_yaw);
        self.stride_yaw +=
            angle_delta(self.stride_yaw, target_yaw).clamp(-14.0 * step.dt, 14.0 * step.dt);
        let redirecting = angle_delta(self.stride_yaw, target_yaw).abs() > 0.2;
        let stride_speed = step.pose_speed;
        let desired_stride = if moving && step.stride_warp {
            (speed / stride_speed.max(0.05)).clamp(feet.limits.stride[0], feet.limits.stride[1])
        } else {
            1.0
        };
        if !self.have_feet {
            self.stride = 1.0;
        }
        self.stride += (desired_stride - self.stride) * (1.0 - (-step.dt / 0.035).exp());
        let yaw = Quat::from_rotation_y(self.warp_yaw);
        let stride_turn = Quat::from_rotation_y(self.stride_yaw);
        let model_turn = Quat::from_rotation_y(step.yaw);
        let world_scale = step.root.y_axis.truncate().length();
        let drop_limit = feet.limits.drop * world_scale;
        let parent_rotation = |index: usize, global: &[Mat4]| {
            rotation(skeleton.parents[index].map_or(step.root, |parent| global[parent]))
        };
        if self.warp_yaw.abs() > 0.0008 {
            let aimed = rotation(global[feet.torso]);
            let parent = parent_rotation(feet.pelvis, global);
            pose.rotations[feet.pelvis] =
                parent.conjugate() * yaw * parent * pose.rotations[feet.pelvis];
            skeleton.globals(pose, step.root, global);
            pose.rotations[feet.torso] = parent_rotation(feet.torso, global).conjugate() * aimed;
        }
        let starting = moving && !self.was_moving && self.have_feet;
        let roll = step
            .cycle_seconds
            .filter(|_| !step.reverse_cycle)
            .map_or(0.0, |seconds| {
                contact_roll(self.stride_yaw, seconds, step.ease)
            });
        let release = if step.reverse_cycle {
            1.5 * step.ease
        } else {
            step.ease
        };
        let mut goals = [Vec3::ZERO; 2];
        let mut swing_rotations = [None; 2];
        let mut roll_rotations = [Quat::IDENTITY; 2];
        let mut drop: f32 = 0.0;
        if let Some(swing) = &mut self.swing {
            swing.age += step.dt;
        }
        for (side, leg) in feet.legs.iter().enumerate() {
            let state = &mut self.legs[side];
            let hip = point(global[leg.hip]);
            let knee = point(global[leg.knee]);
            let ankle = point(global[leg.ankle]);
            let reach = hip.distance(knee) + knee.distance(ankle);
            // Redirect the stride around each leg's neutral stance. Keep easing
            // the redirection when a transition turns off the orientation warp.
            let neutral = model_turn * (feet.rest_ankles[side] * feet.forward.z) * world_scale;
            let offset = yaw * neutral + stride_turn * (authored[side] - center - neutral);
            let free = center + offset + travel * ((self.stride - 1.0) * offset.dot(travel));
            // Contact intervals select the stance. A height check prevents grabbing a
            // foot during the airborne part of a transition into that interval.
            let toe = point(global[leg.toe]);
            let airborne = toe.y > step.ground[side] + 0.08 * world_scale;
            let was_grounded = state.toe.y <= step.ground[side] + 0.08 * world_scale;
            let ankle_rotation = rotation(global[leg.ankle]);
            let toe_offset = toe - ankle;
            // Small slides stay hidden under a clip on another layer, but a foot that it lifts
            // or takes a step with goes along, until it is down again or the layer is gone.
            // A standing rig's feet return to its own stance while the layer fades out.
            let covered = step.cover >= 0.5;
            let marked = step.marks.filter(|_| covered).map(|marks| marks[side]);
            let was_released = state.released;
            // The clip knows nothing of the ground, so only its own floor tells what it lifts.
            let lifted = toe.y > step.clip_floor[side] + 0.08 * world_scale;
            let easing = state.lock.blend > 0.0;
            let away = easing && state.lock.anchor.distance(free) > 0.5 * reach;
            let down = toe.y <= step.clip_floor[side] + 0.01 * world_scale;
            // It stays free until the body stands or the mark ends. Planting it again at once
            // would tug at the leg several times.
            state.outrun = marked == Some(true) && (away || (state.outrun && moving));
            state.released = match marked {
                // A mark may begin before the foot is down, when one clip replaces another, or
                // while the foot is still on its way from the last place.
                Some(contact) => {
                    !contact || state.outrun || (!state.lock.planted && (easing || !down))
                }
                None if covered && (lifted || away) => true,
                None if covered || moving => {
                    was_released && (easing || (step.cover > 0.0 && !down))
                }
                None => (was_released || state.borrowed) && (easing || step.cover > 0.0),
            };
            let contact = if state.released {
                false
            } else if marked.is_some() {
                true
            } else if self.stopped {
                !airborne || state.lock.planted || contacts[side]
            } else {
                contacts[side] && (support || state.lock.planted || !airborne)
                    || (step.starting
                        && state.lock.planted
                        && !airborne
                        && hip.distance(state.lock.anchor) < reach + 0.5 * drop_limit)
                    || (!support && step.near_contact[side] && !airborne)
                    || (step.reverse_cycle
                        && redirecting
                        && self.have_feet
                        && was_grounded
                        && !airborne)
            };
            state.borrowed = contact
                && if state.lock.planted {
                    state.borrowed && step.cover > 0.0
                } else {
                    covered
                };
            let reuse = self.have_feet && !was_released && (!moving || starting || was_grounded);
            let (mut landing, mut landing_rotation, anchor_toe) =
                if reuse || (step.reverse_cycle && self.have_feet) {
                    (state.ankle, state.rotation, state.toe - state.ankle)
                } else {
                    (free, ankle_rotation, toe_offset)
                };
            if contact && !state.lock.planted {
                // Keep the horizontal idle lock. Capturing the previous terrain
                // height or tilt here would carry it into the next surface.
                if support && step.queried[side] && self.swing.is_none() {
                    landing.y = free.y;
                    landing_rotation = ankle_rotation;
                    state.anchor_toe = toe_offset;
                } else {
                    state.anchor_toe = anchor_toe;
                }
                if step.reverse_cycle {
                    let local_toe = ankle_rotation.conjugate() * toe_offset;
                    let landing_toe = landing_rotation * local_toe;
                    let (sin, cos) = feet.rest_toe_pitch[side].sin_cos();
                    let level = flat(landing_toe).normalize_or_zero() * cos + Vec3::Y * sin;
                    // Retain some of the incoming pitch for the toe-first step.
                    landing_rotation =
                        shortest(Quat::IDENTITY, arc(landing_toe, level), 0.8) * landing_rotation;
                    let leveled_toe = landing_rotation * local_toe;
                    // Project the airborne landing onto the reachable part of
                    // the contact plane before turning it into a world anchor.
                    // The authored take can reach farther with a raised heel.
                    if !reuse {
                        let horizontal = flat(landing + anchor_toe - leveled_toe - hip);
                        let vertical = hip.y - self.drop - step.ground[side] + leveled_toe.y;
                        let radius = ((feet.limits.reach * reach).powi(2) - vertical * vertical)
                            .max(0.0)
                            .sqrt();
                        landing += horizontal.clamp_length_max(radius) - horizontal;
                    }
                }
            }
            let mut goal = state.lock.step(
                contact,
                free,
                landing,
                landing_rotation,
                step.dt / release,
                !support,
            );
            let weight = state.lock.weight();
            let planted_rotation =
                shortest(ankle_rotation, state.lock.rotation, weight * (1.0 - roll));
            roll_rotations[side] = planted_rotation;
            if step.reverse_cycle && contact {
                // Anchor the toe against the contact plane as the heel settles.
                let rotated_toe = planted_rotation * (ankle_rotation.conjugate() * toe_offset);
                goal = state.lock.anchor + state.anchor_toe - rotated_toe;
                goal.y = step.ground[side] - rotated_toe.y;
            } else if moving && !support {
                goal.y += if contact {
                    (free.y - goal.y) * roll
                } else {
                    (free.y - goal.y).max(0.0)
                };
                // When a foot rolls, put the ankle under the same toe contact.
                let rotated_toe = planted_rotation * (ankle_rotation.conjugate() * toe_offset);
                goal -= flat(rotated_toe - state.anchor_toe) * weight * roll;
            }
            if !contact && !support && state.lock.blend > 0.0 {
                // Lift a releasing foot as it returns from its world anchor to
                // the moving stride, especially when redirection widens the gap.
                let distance = flat(free - state.lock.anchor).length();
                goal.y += (0.35 * distance).min(0.10) * 4.0 * weight * (1.0 - weight);
            }
            if self.stopped && contact {
                let settled = step.ground[side] - state.anchor_toe.y;
                state.lock.anchor.y = approach(state.lock.anchor.y, settled, 0.45 * step.dt);
                goal.y = state.lock.anchor.y;
            }
            if let Some(swing) = &self.swing
                && self.support != Some(side)
            {
                let phase = (swing.age / swing.duration).min(1.0);
                // Carry the foot from its displayed position to the finished yaw.
                // Lift before translating it and finish the translation before touchdown.
                let travel = smooth((phase - 0.19) / 0.61);
                let release = smooth((swing.age - swing.duration) / step.ease);
                let lift = 0.08 * (std::f32::consts::PI * phase).sin();
                let swing_goal = swing.from.lerp(swing.to, travel) + Vec3::Y * lift;
                goal = swing_goal.lerp(goal, release);
                let swing_rotation =
                    Quat::from_rotation_y(swing.turn_radians * travel) * swing.from_rotation;
                let swing_toe = swing_rotation * (ankle_rotation.conjugate() * toe_offset);
                goal.y = goal.y.max(step.ground[side] + lift - swing_toe.y);
                swing_rotations[side] = Some(shortest(swing_rotation, ankle_rotation, release));
            }
            if let Some(terrain) = step.terrain[side] {
                let floor = terrain - toe_offset.y;
                let stands = step.queried[side] && self.swing.is_none();
                goal.y = if stands && support && state.released {
                    // As high above this ground as the clip has it above its own.
                    (goal.y + terrain - step.clip_floor[side]).max(floor)
                } else if stands && (contact || support) {
                    floor
                } else {
                    goal.y.max(floor)
                };
            }
            goals[side] = goal;
            drop = drop.max(required_drop(hip, goal, feet.limits.reach * reach));
        }
        self.drop = approach(
            self.drop,
            drop.min(drop_limit),
            ((if drop > self.drop { 3.5_f32 } else { 1.5 }) * step.dt).min(0.040) * world_scale,
        );
        let parent = skeleton.parents[feet.pelvis].map_or(step.root, |node| global[node]);
        let raw_height = center.y - point(step.root).y;
        let wanted_height = raw_height - self.drop;
        // The clip and reach correction both move the pelvis. Limit their
        // combined vertical speed so entering or leaving contact stays smooth.
        self.hip_height = if self.have_feet {
            approach(self.hip_height, wanted_height, 2.65 * world_scale * step.dt)
        } else {
            wanted_height
        };
        let pelvis_drop = raw_height - self.hip_height;
        pose.translations[feet.pelvis] -= parent.inverse().transform_vector3(Vec3::Y * pelvis_drop);

        let forward = Quat::from_rotation_y(step.yaw) * Vec3::Z;
        for (side, leg) in feet.legs.iter().enumerate() {
            let lower = Vec3::Y * pelvis_drop;
            let hip = point(global[leg.hip]) - lower;
            let knee = point(global[leg.knee]) - lower;
            let ankle = point(global[leg.ankle]) - lower;
            let lengths = [hip.distance(knee), knee.distance(ankle)];
            let old_hip = rotation(global[leg.hip]);
            let old_knee = rotation(global[leg.knee]);
            let mut hip_rotation = old_hip;
            let mut knee_rotation = old_knee;
            if goals[side].distance_squared(ankle) > 0.00000025
                && lengths.iter().all(|&length| length > 0.005)
            {
                let ray = ankle - hip;
                let target = goals[side] - hip;
                let authored_bend = perpendicular(knee - hip, ray.normalize_or_zero());
                let pole = arc(ray, target) * authored_bend;
                let (new_knee, new_ankle) = solve_two_bone(
                    hip,
                    goals[side],
                    lengths,
                    feet.limits.reach * lengths.iter().sum::<f32>(),
                    pole.normalize_or_zero(),
                    forward,
                );
                let hip_turn = arc(knee - hip, new_knee - hip);
                hip_rotation = hip_turn * old_hip;
                knee_rotation =
                    arc(hip_turn * (ankle - knee), new_ankle - new_knee) * hip_turn * old_knee;
            }
            let state = &mut self.legs[side];
            let ankle_rotation = swing_rotations[side].unwrap_or(roll_rotations[side]);
            let parent = parent_rotation(leg.hip, global);
            let solved = [
                parent.conjugate() * hip_rotation,
                hip_rotation.conjugate() * knee_rotation,
                knee_rotation.conjugate() * ankle_rotation,
            ];
            // Match the unlocked ankle's orientation to the animated pose only to the
            // degree the leg is corrected. With no correction these reduce to the clip.
            for (i, node) in [leg.hip, leg.knee, leg.ankle].into_iter().enumerate() {
                let authored = pose.rotations[node];
                let wanted = authored.conjugate() * solved[i];
                let angle = rotation_delta(state.correction[i], wanted).length();
                let correction_rate = if self.swing.is_some() { 1400.0 } else { 900.0 };
                let limit = (correction_rate * step.dt).min(18.0).to_radians();
                let correction = state.correction[i];
                let mut next = shortest(correction, wanted, (limit / angle.max(1e-6)).min(1.0));
                let mut output = (authored * next).normalize();
                // At low display rates, the authored step and the correction can
                // add up on the same joint. Spend the remaining step on IK.
                let displayed = state.displayed[i];
                let max_step = 27.5_f32.to_radians();
                if self.have_feet && ((!support && state.lock.planted) || self.swing.is_some()) {
                    let step = rotation_delta(displayed, solved[i]).length();
                    output = shortest(displayed, solved[i], (max_step / step.max(1e-6)).min(1.0));
                    next = authored.conjugate() * output;
                }
                if self.have_feet && displayed.dot(output).abs() < (max_step * 0.5).cos() {
                    let unchanged = (authored * correction).normalize();
                    let baseline = rotation_delta(displayed, unchanged).length();
                    let step = rotation_delta(displayed, output).length();
                    if step > baseline {
                        let budget = (max_step - baseline).max(0.0);
                        let correction_step = rotation_delta(correction, next).length();
                        next = shortest(
                            correction,
                            next,
                            (budget / correction_step.max(1e-6)).min(1.0),
                        );
                        output = (authored * next).normalize();
                    }
                }
                state.correction[i] = next;
                state.displayed[i] = output;
                pose.rotations[node] = output;
            }
        }
        skeleton.globals(pose, step.root, global);
        for (leg, state) in feet.legs.iter().zip(&mut self.legs) {
            state.ankle = point(global[leg.ankle]);
            state.toe = point(global[leg.toe]);
            state.rotation = rotation(global[leg.ankle]);
        }
        self.have_feet = true;
        self.was_moving = moving;
    }
}

fn arc(from: Vec3, to: Vec3) -> Quat {
    if from.length_squared() > 1e-10 && to.length_squared() > 1e-10 {
        Quat::from_rotation_arc(from.normalize(), to.normalize())
    } else {
        Quat::IDENTITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, TAU};

    #[test]
    fn full_stride_turns_return_to_forward_contact_roll() {
        // A long cycle leaves the roll determined by the stride heading.
        for direction in [-1.0, 1.0] {
            assert_eq!(contact_roll(direction * TAU, 1.0, 0.05), 0.0);
            assert_eq!(contact_roll(direction * FRAC_PI_2, 1.0, 0.05), 1.0);
        }
    }

    #[test]
    fn solves_reachable_and_clamped_targets_without_changing_segment_lengths() {
        let hip = Vec3::Y;
        for (target, expected) in [
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::NEG_Y * 2.0, Vec3::NEG_Y * 0.2),
        ] {
            let (knee, ankle) = solve_two_bone(hip, target, [0.65, 0.6], 1.2, Vec3::Z, Vec3::X);
            assert!(ankle.abs_diff_eq(expected, 1e-5));
            assert!((hip.distance(knee) - 0.65).abs() < 1e-5);
            assert!((knee.distance(ankle) - 0.6).abs() < 1e-5);
            assert!(knee.z > 0.0);
        }
    }
}
