//! Skeleton hierarchies, local poses and clip sampling.

use amper_assets::{Skin, Track};
use amper_client_core::Error;
use glam::{Mat4, Quat, Vec3};

pub use amper_assets::Clip;

/// Local transforms in skeleton order. Scale is fixed by the skin.
#[derive(Clone, Debug)]
pub struct Pose {
    /// Local offsets in metres, one per bone.
    pub translations: Vec<Vec3>,
    /// Local unit quaternions, one per bone.
    pub rotations: Vec<Quat>,
}

impl Pose {
    pub(crate) fn heap_bytes(&self) -> usize {
        amper_client_core::vec_bytes(&self.translations)
            + amper_client_core::vec_bytes(&self.rotations)
    }

    /// Copies the skeleton’s rest pose for editing.
    pub fn rest(skeleton: &Skeleton) -> Self {
        skeleton.rest.clone()
    }

    pub(crate) fn copy_from(&mut self, other: &Self) {
        self.translations.copy_from_slice(&other.translations);
        self.rotations.copy_from_slice(&other.rotations);
    }

    pub(crate) fn blend(&mut self, sample: &Self, mask: &[f32], weight: f32) {
        for (i, &mask) in mask.iter().enumerate() {
            let t = weight * mask;
            if t == 1.0 {
                self.translations[i] = sample.translations[i];
                self.rotations[i] = sample.rotations[i];
            } else if t > 0.0 {
                self.translations[i] = self.translations[i].lerp(sample.translations[i], t);
                self.rotations[i] = shortest(self.rotations[i], sample.rotations[i], t);
            }
        }
    }

    pub(crate) fn mix(&mut self, sample: &Self, t: f32) {
        for i in 0..self.translations.len() {
            self.translations[i] = self.translations[i].lerp(sample.translations[i], t);
            self.rotations[i] = shortest(self.rotations[i], sample.rotations[i], t);
        }
    }

    pub(crate) fn relative_to(&mut self, reference: &Self) {
        for i in 0..self.translations.len() {
            self.translations[i] -= reference.translations[i];
            self.rotations[i] =
                (self.rotations[i] * reference.rotations[i].conjugate()).normalize();
        }
    }

    pub(crate) fn add(&mut self, delta: &Self, mask: &[f32], weight: f32) {
        for (i, &mask) in mask.iter().enumerate() {
            let t = weight * mask;
            if t > 0.0 {
                self.translations[i] += delta.translations[i] * t;
                self.rotations[i] = (shortest(Quat::IDENTITY, delta.rotations[i], t)
                    * self.rotations[i])
                    .normalize();
            }
        }
    }
}

/// Bone hierarchy and rest transforms with the source skin’s joints and sockets.
pub struct Skeleton {
    pub(crate) rest: Pose,
    pub(crate) parents: Vec<Option<usize>>,
    scales: Vec<Vec3>,
    pub(crate) skin: Skin,
}

impl Skeleton {
    pub(crate) fn heap_bytes(&self) -> usize {
        self.rest.heap_bytes()
            + self.skin.heap_bytes()
            + amper_client_core::vec_bytes(&self.parents)
            + amper_client_core::vec_bytes(&self.scales)
    }

    /// Builds a skeleton in the skin’s bone order.
    ///
    /// # Errors
    /// Rejects empty bones, parents that do not precede their children, and invalid joint or
    /// socket indices. Rest transforms require finite translations and scales, scale magnitudes
    /// of at least `1e-8` per axis and normalized rotations.
    pub fn from_skin(skin: &Skin) -> Result<Self, Error> {
        let len = skin.bones.len();
        if len == 0
            || skin.bones.iter().enumerate().any(|(i, bone)| {
                bone.parent.is_some_and(|p| p as usize >= i)
                    || !bone.rest.translation.is_finite()
                    || !bone.rest.rotation.is_normalized()
                    || !bone.rest.scale.is_finite()
                    || bone.rest.scale.abs().min_element() < 1e-8
            })
            || skin.joints.iter().any(|j| j.bone as usize >= len)
            || skin.sockets.iter().any(|s| s.bone as usize >= len)
        {
            return Err("invalid animation skeleton".into());
        }
        Ok(Self {
            rest: Pose {
                translations: skin.bones.iter().map(|b| b.rest.translation).collect(),
                rotations: skin.bones.iter().map(|b| b.rest.rotation).collect(),
            },
            parents: skin
                .bones
                .iter()
                .map(|b| b.parent.map(|x| x as usize))
                .collect(),
            scales: skin.bones.iter().map(|b| b.rest.scale).collect(),
            skin: skin.clone(),
        })
    }

    /// Returns the number of skinning joints.
    pub fn joint_count(&self) -> usize {
        self.skin.joints.len()
    }

    /// Returns the number of bones, including those without skinning joints.
    pub fn bone_count(&self) -> usize {
        self.parents.len()
    }

    /// The source skin in the same bone order as the skeleton and local poses.
    pub fn skin(&self) -> &Skin {
        &self.skin
    }

    /// Returns the first zero-based bone index with this exact name, or `None` if absent.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.skin.bones.iter().position(|bone| bone.name == name)
    }

    /// Writes one transform per bone in skeleton order, composing the local pose under `root`.
    ///
    /// # Panics
    /// Panics if `out` or either pose array has fewer than `bone_count()` entries.
    pub fn globals(&self, pose: &Pose, root: Mat4, out: &mut [Mat4]) {
        for (i, parent) in self.parents.iter().enumerate() {
            out[i] = parent.map_or(root, |p| out[p]) * self.local(pose, i);
        }
    }

    /// One bone's transform below its parent.
    pub(crate) fn local(&self, pose: &Pose, bone: usize) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            self.scales[bone],
            pose.rotations[bone],
            pose.translations[bone],
        )
    }

    /// One bone's transform as [`globals`](Self::globals) finds it under an identity root. It
    /// follows only the bone's own chain and allocates nothing.
    pub(crate) fn global_of(&self, bone: usize, local: &impl Fn(usize) -> (Vec3, Quat)) -> Mat4 {
        let (translation, rotation) = local(bone);
        self.parents[bone].map_or(Mat4::IDENTITY, |parent| self.global_of(parent, local))
            * Mat4::from_scale_rotation_translation(self.scales[bone], rotation, translation)
    }

    /// Sampling uses the asset importer's fixed-rate tracks and exact final endpoint.
    pub fn sample(&self, clip: &Clip, seconds: f32, looped: bool, out: &mut Pose) {
        self.sample_at_times(clip, sample_time(seconds, clip.duration, looped), &[], out);
    }

    pub(crate) fn sample_at_times(
        &self,
        clip: &Clip,
        time: f32,
        times: &[Option<f32>],
        out: &mut Pose,
    ) {
        out.copy_from(&self.rest);
        let authored = sample_frames(clip, time);
        for track in &clip.tracks {
            let i = track.bone as usize;
            let (a, b, t) = times
                .get(i)
                .copied()
                .flatten()
                .map_or(authored, |time| sample_frames(clip, time));
            if let Some(track) = &track.translation {
                out.translations[i] = match track {
                    Track::Constant(value) => *value,
                    Track::Samples(keys) => keys[a].lerp(keys[b], t),
                };
            }
            if let Some(track) = &track.rotation {
                out.rotations[i] = match track {
                    Track::Constant(value) => *value,
                    Track::Samples(keys) => shortest(keys[a], keys[b], t),
                };
            }
        }
    }

    /// Samples one authored track's translation at `time`, leaving its rotation and every other bone untouched.
    pub(crate) fn sample_translation_at(
        &self,
        clip: &Clip,
        index: usize,
        time: f32,
        out: &mut Pose,
    ) {
        let track = &clip.tracks[index];
        let i = track.bone as usize;
        let (a, b, t) = sample_frames(clip, time);
        if let Some(track) = &track.translation {
            out.translations[i] = match track {
                Track::Constant(value) => *value,
                Track::Samples(keys) => keys[a].lerp(keys[b], t),
            };
        }
    }

    /// Samples one authored track's rotation at `time`, leaving its translation and every other bone untouched.
    pub(crate) fn sample_rotation_at(&self, clip: &Clip, index: usize, time: f32, out: &mut Pose) {
        let track = &clip.tracks[index];
        let i = track.bone as usize;
        let (a, b, t) = sample_frames(clip, time);
        if let Some(track) = &track.rotation {
            out.rotations[i] = match track {
                Track::Constant(value) => *value,
                Track::Samples(keys) => shortest(keys[a], keys[b], t),
            };
        }
    }
}

pub(crate) fn sample_time(seconds: f32, duration: f32, looped: bool) -> f32 {
    if looped && duration > 0.0 {
        seconds.rem_euclid(duration)
    } else {
        seconds.clamp(0.0, duration)
    }
}

pub(crate) fn sample_frames(clip: &Clip, time: f32) -> (usize, usize, f32) {
    let last = clip.sample_count.saturating_sub(1) as usize;
    let frame = time * f32::from(clip.fps);
    let a = (frame as usize).min(last);
    let b = (a + 1).min(last);
    let t = if a == b {
        0.0
    } else if b == last {
        let start = a as f32 / f32::from(clip.fps);
        ((time - start) / (clip.duration - start).max(f32::EPSILON)).clamp(0.0, 1.0)
    } else {
        frame - a as f32
    };
    (a, b, t)
}

pub(crate) fn shortest(a: Quat, b: Quat, t: f32) -> Quat {
    a.slerp(if a.dot(b) < 0.0 { -b } else { b }, t)
}

pub(crate) fn rotation_delta(from: Quat, to: Quat) -> Vec3 {
    let delta = (to * from.conjugate()).normalize();
    (if delta.w < 0.0 { -delta } else { delta }).to_scaled_axis()
}
