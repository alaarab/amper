//! The retarget maths: rest alignment between two rigs, and the per-frame transfer of
//! model-space rotations from the source skeleton to the target skeleton.
//!
//! For a mapped bone with source bone `s` and target bone `t`, all rotations in model space:
//!
//! - `Rs`, `Rt`: the rest rotations of `s` and `t`.
//! - `C`: the quarter turn about +Y that turns the source's facing into the target's.
//! - `Q`: the rest alignment, the shortest rotation that turns the target bone's rest
//!   direction (its head to the head of its mapped child) onto the source bone's rest
//!   direction. It is what makes a T-pose source drive an A-pose target. A bone with no
//!   mapped child in both rigs takes the alignment of its nearest mapped parent, so it keeps
//!   its rest relation to that parent.
//! - `Gs(f)`: the source bone's animated rotation at frame `f`.
//!
//! The target bone's model-space rotation is `Gt(f) = C·Gs(f)·Rs⁻¹·C⁻¹ · Q · Rt`: the source
//! bone's rotation away from its rest, applied to the target bone's aligned rest. Because the
//! change is applied in model space, the bones' own axes (their roll) do not enter it. The
//! local rotation written to the clip is `Gt(parent)⁻¹·Gt(f)`. Unmapped target bones keep
//! their local rest. The hips also move: `Pt(f) = Pt + g + k·C·(Ps(f) − Ps)`, where `k` is the
//! target's leg length over the source's and `g` is a vertical offset chosen so that the
//! target, posed in the source's rest shape, has its feet at its own rest height. Without it a
//! target whose rest knees bend would push its feet into the ground once its legs take the
//! source's straighter shape.

use crate::{BoneTrack, Clip, ClipMarkers, Marker, Skin, Track};
use amper_client_core::{
    Error,
    glam::{Mat4, Quat, Vec3},
};

use super::profile::{BoneMap, CANONICAL, canonical, is_finger, named};

/// A rig's bones in model space for one pose.
#[derive(Clone)]
pub struct Globals {
    /// Model-space rotations indexed by rig bone.
    pub rotations: Vec<Quat>,
    /// Bone-to-model transforms including rest scale, indexed by rig bone.
    pub matrices: Vec<Mat4>,
}

impl Globals {
    /// Allocates identity rotations and matrices for every bone in the skin.
    pub fn new(skin: &Skin) -> Self {
        Self {
            rotations: vec![Quat::IDENTITY; skin.bones.len()],
            matrices: vec![Mat4::IDENTITY; skin.bones.len()],
        }
    }

    /// Computes model-space rest transforms in parent-first bone order.
    ///
    /// # Panics
    ///
    /// Panics if a parent index falls outside the skin's bone array.
    pub fn rest(skin: &Skin) -> Self {
        let mut globals = Self::new(skin);
        let local = Local::rest(skin);
        globals.update(skin, &local);
        globals
    }

    /// Returns the bone origin in model space, in metres.
    ///
    /// # Panics
    ///
    /// Panics if `bone` is outside the matrix array.
    pub fn position(&self, bone: u32) -> Vec3 {
        self.matrices[bone as usize].w_axis.truncate()
    }

    /// Recomputes every bone from a local pose, parents first.
    pub fn update(&mut self, skin: &Skin, local: &Local) {
        for index in 0..skin.bones.len() {
            self.set(
                skin,
                index,
                local.rotations[index],
                local.translations[index],
            );
        }
    }

    /// Sets one bone from its local transform. Its parent must already be current.
    fn set(&mut self, skin: &Skin, index: usize, rotation: Quat, translation: Vec3) {
        let bone = &skin.bones[index];
        let matrix = Mat4::from_scale_rotation_translation(bone.rest.scale, rotation, translation);
        match bone.parent {
            Some(parent) => {
                let parent = parent as usize;
                self.rotations[index] = (self.rotations[parent] * rotation).normalize();
                self.matrices[index] = self.matrices[parent] * matrix;
            }
            None => {
                self.rotations[index] = rotation;
                self.matrices[index] = matrix;
            }
        }
    }
}

/// Local rotations and translations in bone order.
#[derive(Clone)]
pub struct Local {
    /// Rotations relative to the parent bone.
    pub rotations: Vec<Quat>,
    /// Translations relative to the parent bone, in metres.
    pub translations: Vec<Vec3>,
}

impl Local {
    /// Copies the skin's local rest rotations and translations in bone order.
    pub fn rest(skin: &Skin) -> Self {
        Self {
            rotations: skin.bones.iter().map(|bone| bone.rest.rotation).collect(),
            translations: skin
                .bones
                .iter()
                .map(|bone| bone.rest.translation)
                .collect(),
        }
    }

    /// Samples `clip` at a source position `(a, b, t)`: between samples `a` and `b`, with
    /// the importer's interpolation. `t == 0` reads sample `a` exactly.
    pub fn sample(&mut self, skin: &Skin, clip: &Clip, at: Position) {
        for (index, bone) in skin.bones.iter().enumerate() {
            self.rotations[index] = bone.rest.rotation;
            self.translations[index] = bone.rest.translation;
        }
        let Position(a, b, t) = at;
        for track in &clip.tracks {
            let bone = track.bone as usize;
            match &track.rotation {
                Some(Track::Constant(value)) => self.rotations[bone] = *value,
                Some(Track::Samples(keys)) => {
                    self.rotations[bone] = if t == 0.0 {
                        keys[a]
                    } else {
                        shortest(keys[a], keys[b], t)
                    }
                }
                None => {}
            }
            match &track.translation {
                Some(Track::Constant(value)) => self.translations[bone] = *value,
                Some(Track::Samples(keys)) => {
                    self.translations[bone] = if t == 0.0 {
                        keys[a]
                    } else {
                        keys[a].lerp(keys[b], t)
                    }
                }
                None => {}
            }
        }
    }
}

fn shortest(a: Quat, b: Quat, t: f32) -> Quat {
    a.slerp(if a.dot(b) < 0.0 { -b } else { b }, t)
}

/// A place in a source clip: between samples `.0` and `.1`, `.2` of the way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Position(
    /// Zero-based starting sample index.
    pub usize,
    /// Zero-based ending sample index, equal to the start for a single sample.
    pub usize,
    /// Fraction from the starting sample to the ending sample in `0..=1`.
    pub f32,
);

/// The output sample count for `clip` at `fps` and the source position of every output
/// sample. At the clip's own rate every output sample is a source sample.
pub fn timing(clip: &Clip, fps: u16) -> Result<Vec<Position>, Error> {
    check_clip(clip)?;
    if clip.fps == fps {
        return Ok((0..clip.sample_count as usize)
            .map(|frame| Position(frame, frame, 0.0))
            .collect());
    }
    // The importer's sample count for this duration at the new rate.
    let count = ((clip.duration * f32::from(fps) - 0.001).ceil().max(0.0) as u32).saturating_add(1);
    if count > 100_000 {
        return Err(format!("{}: resampled clip exceeds the sample limit", clip.name).into());
    }
    let last = clip.sample_count as usize - 1;
    let source_fps = f64::from(clip.fps);
    let duration = f64::from(clip.duration);
    Ok((0..count)
        .map(|frame| {
            let time = (f64::from(frame) / f64::from(fps)).min(duration);
            let at = time * source_fps;
            let a = (at.floor() as usize).min(last);
            let b = (a + 1).min(last);
            let t = if a == b {
                0.0
            } else if b == last {
                // The importer's last sample sits at the clip's exact end.
                let start = a as f64 / source_fps;
                ((time - start) / (duration - start).max(f64::EPSILON)).clamp(0.0, 1.0)
            } else {
                at - a as f64
            };
            Position(a, b, t as f32)
        })
        .collect())
}

fn check_clip(clip: &Clip) -> Result<(), Error> {
    let count = clip.sample_count as usize;
    let bad = |len: usize| len != count;
    if clip.fps == 0
        || count == 0
        || !clip.duration.is_finite()
        || clip.duration < 0.0
        || clip.tracks.iter().any(|track| {
            matches!(&track.rotation, Some(Track::Samples(keys)) if bad(keys.len()))
                || matches!(&track.translation, Some(Track::Samples(keys)) if bad(keys.len()))
        })
    {
        return Err(format!("{}: invalid clip samples", clip.name).into());
    }
    Ok(())
}

/// One canonical bone mapped in both rigs.
#[derive(Clone, Debug)]
pub struct Pair {
    /// Zero-based index into the canonical humanoid bone list.
    pub canonical: usize,
    /// Zero-based bone index in the source skin.
    pub source: u32,
    /// Zero-based bone index in the target skin.
    pub target: u32,
    /// The canonical bone whose head gives this bone's direction, when both rigs have it.
    pub tip: Option<usize>,
    /// True when no canonical bone between this one and its tip is in either rig, so the
    /// segment is made of the same joints in both and its direction must match exactly.
    pub direct: bool,
    /// The rest alignment `Q`.
    pub align: Quat,
    /// The angle between the two rigs' rest directions for this bone, in degrees.
    pub rest_degrees: f32,
}

/// Everything about a pair of rigs that does not change from clip to clip.
pub struct Plan {
    /// Rotation about +Y that aligns the source facing to the nearest target quarter turn.
    pub facing: Quat,
    /// Source-to-target yaw in degrees, one of 0, 90, 180 or 270.
    pub facing_degrees: f32,
    /// Mean source leg length at rest in metres, measured through the knee to the foot.
    pub source_leg: f32,
    /// Mean target leg length at rest in metres, measured through the knee to the foot.
    pub target_leg: f32,
    /// Target leg length over source leg length.
    pub scale: f32,
    /// How far the target's hips move up (negative: down) so its feet stand at their rest
    /// height when it takes the source's rest shape, in metres.
    pub ground: f32,
    /// Bones mapped in both rigs, in canonical order.
    pub pairs: Vec<Pair>,
    /// Problems a person should know about: missing bones, degenerate rest directions.
    pub notes: Vec<String>,
    /// Model-space rest pose of the source rig.
    pub source_rest: Globals,
    /// Model-space rest pose of the target rig.
    pub target_rest: Globals,
    /// Zero-based hips index in the source skin.
    pub source_hips: u32,
    /// Zero-based hips index in the target skin.
    pub target_hips: u32,
    /// Per target bone: the source bone that drives it and `Rs⁻¹·C⁻¹·Q·Rt`.
    drive: Vec<Option<(u32, Quat)>>,
    /// Per source bone: the canonical bone it stands for.
    source_canonical: Vec<Option<usize>>,
}

impl Plan {
    /// Computes rest alignment and motion scale for two mapped skins.
    ///
    /// # Errors
    ///
    /// Returns an error if either rig lacks hips, head, leg or foot mappings,
    /// has indistinguishable horizontal hip joint positions or has a mean leg
    /// length of at most one micrometre.
    ///
    /// # Panics
    ///
    /// Can panic if a map lacks canonical slots or a bone or parent index
    /// is outside its skin.
    pub fn new(
        source: &Skin,
        source_map: &BoneMap,
        target: &Skin,
        target_map: &BoneMap,
    ) -> Result<Self, Error> {
        let source_rest = Globals::rest(source);
        let target_rest = Globals::rest(target);
        let mut notes = Vec::new();
        let required = |map: &BoneMap, name: &str| {
            map.get(canonical(name).expect("canonical bone"))
                .ok_or_else(|| -> Error { format!("rig has no {name}").into() })
        };
        let lateral = |map: &BoneMap, rest: &Globals| -> Result<Vec3, Error> {
            let side = rest.position(required(map, "upper_leg_l")?)
                - rest.position(required(map, "upper_leg_r")?);
            Ok(Vec3::new(side.x, 0.0, side.z))
        };
        for (label, map, rest, skin) in [
            ("source", source_map, &source_rest, source),
            ("target", target_map, &target_rest, target),
        ] {
            let up = rest.position(required(map, "head")?) - rest.position(required(map, "hips")?);
            if up.y <= 0.5 * up.length() {
                notes.push(format!(
                    "{label}: the head is not above the hips at rest; the rig may not be Y-up"
                ));
            }
            if skin.bones.iter().any(|bone| {
                let s = bone.rest.scale;
                (s.x - s.y).abs() > 1e-4 * s.x.abs()
                    || (s.x - s.z).abs() > 1e-4 * s.x.abs()
                    || s.x <= 0.0
            }) {
                notes.push(format!(
                    "{label}: a bone has non-uniform or negative rest scale; rotations below it are approximate"
                ));
            }
        }
        let (from, to) = (
            lateral(source_map, &source_rest)?,
            lateral(target_map, &target_rest)?,
        );
        if from.length_squared() < 1e-12 || to.length_squared() < 1e-12 {
            return Err("the legs share a position at rest; cannot tell left from right".into());
        }
        let turn = from.cross(to).y.atan2(from.dot(to));
        let quarter = (turn / std::f32::consts::FRAC_PI_2).round();
        let quarters = (quarter as i32).rem_euclid(4);
        let h = std::f32::consts::FRAC_1_SQRT_2;
        let facing = match quarters {
            0 => Quat::IDENTITY,
            1 => Quat::from_xyzw(0.0, h, 0.0, h),
            2 => Quat::from_xyzw(0.0, 1.0, 0.0, 0.0),
            _ => Quat::from_xyzw(0.0, -h, 0.0, h),
        };
        let facing_degrees = quarters as f32 * 90.0;
        let off = (turn - quarter * std::f32::consts::FRAC_PI_2)
            .to_degrees()
            .abs();
        if off > 10.0 {
            notes.push(format!(
                "the rigs' facings differ by {:.1}°, which was rounded to {facing_degrees}°",
                turn.to_degrees()
            ));
        }

        let leg = |map: &BoneMap, rest: &Globals| -> Result<f32, Error> {
            let mut total = 0.0;
            for side in ["l", "r"] {
                let upper = rest.position(required(map, &format!("upper_leg_{side}"))?);
                let lower = rest.position(required(map, &format!("lower_leg_{side}"))?);
                let foot = rest.position(required(map, &format!("foot_{side}"))?);
                total += upper.distance(lower) + lower.distance(foot);
            }
            Ok(total * 0.5)
        };
        let source_leg = leg(source_map, &source_rest)?;
        let target_leg = leg(target_map, &target_rest)?;
        if !(source_leg > 1e-6 && target_leg > 1e-6) {
            return Err("a rig has zero leg length at rest".into());
        }
        let scale = target_leg / source_leg;

        let mut pairs: Vec<Pair> = Vec::new();
        let mut fingers = [0; 2];
        for (index, bone) in CANONICAL.iter().enumerate() {
            let (source_bone, target_bone) = (source_map.get(index), target_map.get(index));
            match (source_bone, target_bone) {
                (Some(source_bone), Some(target_bone)) => {
                    let tip = bone.tips.iter().copied().find(|&tip| {
                        source_map.get(tip).is_some() && target_map.get(tip).is_some()
                    });
                    let nearest = bone.tips.iter().copied().find(|&tip| {
                        source_map.get(tip).is_some() || target_map.get(tip).is_some()
                    });
                    let mut pair = Pair {
                        canonical: index,
                        source: source_bone,
                        target: target_bone,
                        tip,
                        direct: tip.is_some() && tip == nearest,
                        align: inherited(&pairs, bone.parent),
                        rest_degrees: 0.0,
                    };
                    if let Some(tip) = tip {
                        let (source_tip, target_tip) = (
                            source_map.get(tip).expect("tip"),
                            target_map.get(tip).expect("tip"),
                        );
                        let from =
                            target_rest.position(target_tip) - target_rest.position(target_bone);
                        let to = facing
                            * (source_rest.position(source_tip)
                                - source_rest.position(source_bone));
                        // A segment under 1% of the leg gives a direction made mostly of noise.
                        let short = [
                            ("target", target, target_bone, target_tip, from, target_leg),
                            ("source", source, source_bone, source_tip, to, source_leg),
                        ]
                        .into_iter()
                        .find(|(.., segment, leg)| segment.length() < 0.01 * leg);
                        if let Some((rig, skin, head, tip, segment, _)) = short {
                            notes.push(format!(
                                "{}: {} to {} is {:.1} mm at rest in the {rig}, under 1% of the leg length; it keeps its rest relation to its parent",
                                bone.name,
                                skin.bones[head as usize].name,
                                skin.bones[tip as usize].name,
                                segment.length() * 1000.0
                            ));
                            pair.tip = None;
                            pair.direct = false;
                        } else {
                            let (from, to) = (from.normalize(), to.normalize());
                            if from.dot(to) < -0.999 {
                                notes.push(format!(
                                    "{}: points the opposite way in the two rest poses; the turn between them is ambiguous",
                                    bone.name
                                ));
                            }
                            pair.align = Quat::from_rotation_arc(from, to);
                            pair.rest_degrees = from.angle_between(to).to_degrees();
                        }
                    }
                    pairs.push(pair);
                }
                (Some(_), None) if is_finger(&bone.name) => fingers[0] += 1,
                (None, Some(_)) if is_finger(&bone.name) => fingers[1] += 1,
                (Some(source_bone), None) => notes.push(format!(
                    "{}: the target has no bone; the motion of source {} is dropped",
                    bone.name, source.bones[source_bone as usize].name
                )),
                (None, Some(target_bone)) => notes.push(format!(
                    "{}: the source has no bone; target {} stays at rest",
                    bone.name, target.bones[target_bone as usize].name
                )),
                (None, None) => {}
            }
        }
        if fingers[0] > 0 {
            notes.push(format!(
                "fingers: the target lacks {} of the source's finger bones; their motion is dropped",
                fingers[0]
            ));
        }
        if fingers[1] > 0 {
            notes.push(format!(
                "fingers: the source lacks {} of the target's finger bones; they stay at rest",
                fingers[1]
            ));
        }
        let mut drive = vec![None; target.bones.len()];
        for pair in &pairs {
            let post = source_rest.rotations[pair.source as usize].conjugate()
                * facing.conjugate()
                * pair.align
                * target_rest.rotations[pair.target as usize];
            drive[pair.target as usize] = Some((pair.source, post.normalize()));
        }
        let hips = canonical("hips").expect("canonical hips");
        let mut plan = Self {
            facing,
            facing_degrees,
            source_leg,
            target_leg,
            scale,
            ground: 0.0,
            source_hips: source_map.get(hips).expect("hips are required"),
            target_hips: target_map.get(hips).expect("hips are required"),
            pairs,
            notes,
            source_rest,
            target_rest,
            drive,
            source_canonical: (0..source.bones.len() as u32)
                .map(|bone| source_map.canonical_of(bone))
                .collect(),
        };
        // Pose the target in the source's rest shape and lift or drop its hips by however far
        // its feet then sit from their own rest height.
        let mut local = Local::rest(target);
        let mut posed = Globals::new(target);
        plan.solve(&plan.source_rest, target, &mut local, &mut posed);
        let mut offset = 0.0;
        for side in ["l", "r"] {
            let foot = target_map
                .get(canonical(&format!("foot_{side}")).expect("canonical foot"))
                .expect("feet are required");
            offset += plan.target_rest.position(foot).y - posed.position(foot).y;
        }
        plan.ground = offset * 0.5;
        Ok(plan)
    }

    /// The pair for a target bone.
    pub fn pair_for_target(&self, bone: u32) -> Option<&Pair> {
        self.pairs.iter().find(|pair| pair.target == bone)
    }

    /// The pair for a source bone.
    pub fn pair_for_source(&self, bone: u32) -> Option<&Pair> {
        self.pairs.iter().find(|pair| pair.source == bone)
    }

    /// The target's local pose for one source pose. `out` is updated in bone order.
    pub fn solve(
        &self,
        source: &Globals,
        target_skin: &Skin,
        local: &mut Local,
        out: &mut Globals,
    ) {
        for (index, bone) in target_skin.bones.iter().enumerate() {
            let parent = bone.parent.map(|parent| parent as usize);
            let rotation = match self.drive[index] {
                Some((source_bone, post)) => {
                    let global = self.facing * source.rotations[source_bone as usize] * post;
                    let parent = parent.map_or(Quat::IDENTITY, |p| out.rotations[p]);
                    (parent.conjugate() * global).normalize()
                }
                None => bone.rest.rotation,
            };
            let translation = if index == self.target_hips as usize {
                let moved =
                    source.position(self.source_hips) - self.source_rest.position(self.source_hips);
                let world = self.target_rest.position(self.target_hips)
                    + Vec3::new(0.0, self.ground, 0.0)
                    + self.scale * (self.facing * moved);
                match parent {
                    Some(parent) => out.matrices[parent].inverse().transform_point3(world),
                    None => world,
                }
            } else {
                bone.rest.translation
            };
            local.rotations[index] = rotation;
            local.translations[index] = translation;
            out.set(target_skin, index, rotation, translation);
        }
    }

    /// Retargets one clip onto the target skeleton at `fps`, named `name`.
    pub fn clip(
        &self,
        source_skin: &Skin,
        target_skin: &Skin,
        clip: &Clip,
        fps: u16,
        name: &str,
    ) -> Result<Clip, Error> {
        let positions = timing(clip, fps)?;
        if clip
            .tracks
            .iter()
            .any(|track| track.bone as usize >= source_skin.bones.len())
        {
            return Err(format!("{}: track names a bone outside the source rig", clip.name).into());
        }
        let bones = target_skin.bones.len();
        let mut rotations = vec![Vec::with_capacity(positions.len()); bones];
        let mut hips = Vec::with_capacity(positions.len());
        let mut source_local = Local::rest(source_skin);
        let mut source = Globals::new(source_skin);
        let mut target_local = Local::rest(target_skin);
        let mut target = Globals::new(target_skin);
        for &at in &positions {
            source_local.sample(source_skin, clip, at);
            source.update(source_skin, &source_local);
            self.solve(&source, target_skin, &mut target_local, &mut target);
            for (index, samples) in rotations.iter_mut().enumerate() {
                if self.drive[index].is_some() {
                    samples.push(target_local.rotations[index]);
                }
            }
            hips.push(target_local.translations[self.target_hips as usize]);
        }
        let mut tracks = Vec::new();
        for (index, mut samples) in rotations.into_iter().enumerate() {
            let rest = target_skin.bones[index].rest;
            let rotation = if samples.is_empty() {
                None
            } else {
                let mut previous = rest.rotation;
                for sample in &mut samples {
                    if previous.dot(*sample) < 0.0 {
                        *sample = -*sample;
                    }
                    previous = *sample;
                }
                compact(samples, rest.rotation, |a, b| a.abs_diff_eq(b, 1e-6))
            };
            let translation = if index == self.target_hips as usize {
                compact(std::mem::take(&mut hips), rest.translation, |a, b| {
                    a.abs_diff_eq(b, 1e-6)
                })
            } else {
                None
            };
            if rotation.is_some() || translation.is_some() {
                tracks.push(BoneTrack {
                    bone: index as u32,
                    rotation,
                    translation,
                });
            }
        }
        if tracks
            .iter()
            .flat_map(|track| &track.rotation)
            .any(|track| match track {
                Track::Constant(q) => !q.is_finite(),
                Track::Samples(keys) => keys.iter().any(|q| !q.is_finite()),
            })
            || tracks
                .iter()
                .flat_map(|track| &track.translation)
                .any(|track| match track {
                    Track::Constant(v) => !v.is_finite(),
                    Track::Samples(keys) => keys.iter().any(|v| !v.is_finite()),
                })
        {
            return Err(format!("{}: retarget produced a non-finite sample", clip.name).into());
        }
        Ok(Clip {
            name: name.to_owned(),
            fps,
            duration: clip.duration,
            sample_count: positions.len() as u32,
            tracks,
        })
    }

    /// The sidecar markers for a retargeted clip: loop flag, events, strike and contacts kept
    /// (frames converted to the new rate, contact feet renamed to the target's bones), root
    /// travel turned to the target's facing and scaled, cycle speed scaled.
    pub fn markers(
        &self,
        source_skin: &Skin,
        target_skin: &Skin,
        markers: Option<&ClipMarkers>,
        source_fps: u16,
        out: &Clip,
        notes: &mut Vec<String>,
    ) -> Result<ClipMarkers, Error> {
        let last = out.sample_count.saturating_sub(1);
        let Some(markers) = markers else {
            return Ok(ClipMarkers {
                frames: last,
                ..ClipMarkers::default()
            });
        };
        let same = source_fps == out.fps;
        let frames = if same { markers.frames } else { last };
        let ratio = f64::from(out.fps) / f64::from(source_fps);
        let convert = |frame: f32| -> f32 {
            if same {
                frame
            } else {
                ((f64::from(frame) * ratio) as f32).clamp(0.0, frames as f32)
            }
        };
        let mut contacts = std::collections::BTreeMap::<String, Vec<[f32; 2]>>::new();
        for (foot, spans) in &markers.contacts {
            let Some(bone) = self.contact_bone(source_skin, target_skin, foot, &out.name)? else {
                notes.push(format!(
                    "{}: contacts on {foot} dropped; the target has no matching bone",
                    out.name
                ));
                continue;
            };
            contacts
                .entry(bone)
                .or_default()
                .extend(spans.iter().map(|span| span.map(convert)));
        }
        for spans in contacts.values_mut() {
            spans.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
            spans.dedup();
        }
        Ok(ClipMarkers {
            tracks: markers
                .tracks
                .iter()
                .cloned()
                .map(|mut track| {
                    for k in &mut track.keys {
                        k.frame = convert(k.frame);
                    }
                    track
                })
                .collect(),
            frames,
            looped: markers.looped,
            root_travel: markers
                .root_travel
                .map(|travel| self.scale * (self.facing * travel)),
            cycle_speed: markers.cycle_speed.map(|speed| speed * self.scale),
            contacts,
            events: markers
                .events
                .iter()
                .map(|event| Marker {
                    name: event.name.clone(),
                    frame: convert(event.frame),
                })
                .collect(),
            strike: markers.strike.map(|span| span.map(convert)),
            run_phase: markers.run_phase,
        })
    }

    /// The target bone for a source contact bone. A toe contact lands on the target's foot
    /// when the target has no toes. Contacts name bones, so a name two bones share on either
    /// side is an error rather than a guess.
    fn contact_bone(
        &self,
        source_skin: &Skin,
        target_skin: &Skin,
        name: &str,
        clip: &str,
    ) -> Result<Option<String>, Error> {
        let bone = match named(source_skin, name).as_slice() {
            [] => return Ok(None),
            [only] => *only as usize,
            several => {
                return Err(format!(
                    "{clip}: contacts on {name}: {} source bones have that name",
                    several.len()
                )
                .into());
            }
        };
        let Some(found) = self.source_canonical[bone] else {
            return Ok(None);
        };
        let Some(pair) = self
            .pairs
            .iter()
            .find(|pair| pair.canonical == found)
            .or_else(|| {
                let side = CANONICAL[found].name.strip_prefix("toes_")?;
                let foot = canonical(&format!("foot_{side}"))?;
                self.pairs.iter().find(|pair| pair.canonical == foot)
            })
        else {
            return Ok(None);
        };
        let target = &target_skin.bones[pair.target as usize].name;
        let shared = named(target_skin, target).len();
        if shared > 1 {
            return Err(format!(
                "{clip}: contacts on {name} would land on {target}, but {shared} target bones have that name"
            )
            .into());
        }
        Ok(Some(target.clone()))
    }
}

/// The alignment of the nearest mapped canonical ancestor, or none.
fn inherited(pairs: &[Pair], mut parent: Option<usize>) -> Quat {
    while let Some(index) = parent {
        if let Some(pair) = pairs.iter().find(|pair| pair.canonical == index) {
            return pair.align;
        }
        parent = CANONICAL[index].parent;
    }
    Quat::IDENTITY
}

/// The importer's track compaction: one value for a still track, none for a track at rest.
fn compact<T: Copy>(samples: Vec<T>, rest: T, equal: impl Fn(T, T) -> bool) -> Option<Track<T>> {
    let first = *samples.first()?;
    if samples.iter().copied().all(|sample| equal(sample, first)) {
        (!equal(first, rest)).then_some(Track::Constant(first))
    } else {
        Some(Track::Samples(samples))
    }
}
