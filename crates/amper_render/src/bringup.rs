//! Sidecar-driven input for capturing a scene without running a game simulation.

use amper_assets::{Clip, Model, Track};
use amper_client_core::Error;
use glam::{Mat4, Vec3, Vec4};
use serde::Deserialize;

use crate::{FrameInputs, InstancePayload, LightingFrame, ShadowFrame};

/// Camera matrices and origin recorded by the capture tool.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Camera {
    /// Column-major view matrix, including the source camera-space Z reflection.
    pub world_to_camera_matrix: [f32; 16],
    /// Column-major projection matrix, OpenGL depth range and non-reversed.
    pub projection_matrix: [f32; 16],
    /// Camera origin in source world coordinates before Z reflection.
    pub position: Vec3,
}

/// The renderer uses right-handed world space, with source +Z mapped to renderer -Z.
pub const SOURCE_TO_WORLD: Mat4 = Mat4::from_cols(Vec4::X, Vec4::Y, Vec4::NEG_Z, Vec4::W);

/// The old name of `SOURCE_TO_WORLD`.
#[doc(hidden)]
#[deprecated(note = "renamed to SOURCE_TO_WORLD")]
pub const UNITY_TO_WORLD: Mat4 = SOURCE_TO_WORLD;

impl Camera {
    /// Maps renderer world coordinates into the recorded camera space.
    pub fn view(&self) -> Mat4 {
        Mat4::from_cols_array(&self.world_to_camera_matrix) * SOURCE_TO_WORLD
    }

    /// Combines view and projection, remapping clip depth to the WebGPU range of 0 through 1.
    pub fn view_projection(&self) -> Mat4 {
        let projection = Mat4::from_cols_array(&self.projection_matrix);
        let mut depth = Mat4::IDENTITY;
        depth.z_axis.z = 0.5;
        depth.w_axis.z = 0.5;
        depth * projection * self.view()
    }
}

/// Captured shader clocks for deterministic frame replay.
#[derive(Debug, Deserialize)]
pub struct ShaderTime {
    /// Source time vector whose second component supplies elapsed seconds.
    #[serde(rename = "_Time")]
    pub source: [f32; 4],
    /// Separate effects clock in seconds.
    #[serde(rename = "vfxClock")]
    pub vfx: f32,
}

/// One recorded instance with its pose selection and shader inputs.
#[derive(Debug, Deserialize)]
pub struct Unit {
    /// Definition key identifying the asset to replay.
    pub def: String,
    /// Root transform positioning the instance.
    pub root: Mat4,
    /// Animation clip name to sample.
    pub clip: String,
    /// Fraction of the clip duration from 0 through 1.
    pub normalized_time: f32,
    /// Two shader vectors captured for this instance.
    pub payload: InstancePayload,
}

/// JSON capture description sufficient to replay a frame without simulation.
#[derive(Debug, Deserialize)]
pub struct Sidecar {
    /// Identifier distinguishing this capture from other replay inputs.
    pub id: String,
    /// Capture width and height in pixels, both nonzero.
    pub resolution: [u32; 2],
    /// View and projection recorded for the capture.
    pub camera: Camera,
    /// Shader and effects clocks at capture.
    pub time: ShaderTime,
    /// Recorded sun, fill lights and ambient coefficients.
    pub lighting: LightingFrame,
    /// Optional recorded cascade fits for the captured camera.
    #[serde(default)]
    pub shadows: Option<ShadowFrame>,
    /// Four-float vectors copied in order into the game uniform.
    #[serde(default)]
    pub globals: Vec<[f32; 4]>,
    /// Animated instances to reconstruct for the frame.
    pub units: Vec<Unit>,
}

impl Sidecar {
    /// Parses and checks a JSON capture.
    /// # Errors
    /// Rejects malformed input, zero dimensions, unusable camera matrices, nonfinite positions,
    /// transforms or clocks and clip times outside 0 through 1.
    pub fn read(bytes: &[u8]) -> Result<Self, Error> {
        let scene: Self = serde_json::from_slice(bytes)?;
        if scene.resolution.contains(&0)
            || !scene.camera.position.is_finite()
            || !scene.camera.view_projection().inverse().is_finite()
            || !scene.time.source.into_iter().all(f32::is_finite)
            || !scene.time.vfx.is_finite()
            || scene
                .units
                .iter()
                .any(|unit| !unit.root.is_finite() || !(0.0..=1.0).contains(&unit.normalized_time))
        {
            return Err("sidecar has invalid camera, timing, resolution or unit transform".into());
        }
        Ok(scene)
    }

    /// Converts the camera origin and matrices, packs globals as bytes and copies the captured
    /// lighting and clocks.
    pub fn frame_inputs(&self) -> FrameInputs {
        FrameInputs {
            view: Some(self.camera.view()),
            eye: Some(SOURCE_TO_WORLD.transform_point3(self.camera.position)),
            clocks: Some([self.time.source[1], self.time.vfx]),
            lighting: Some(self.lighting),
            shadows: self.shadows,
            game_uniform: bytemuck::cast_slice(&self.globals).to_vec(),
        }
    }
}

/// Sample a single imported clip, producing model-space skin matrices in palette order.
pub fn sample_pose(
    model: &Model,
    clip: &Clip,
    normalized_time: f32,
    palette: &mut [Mat4],
) -> Result<(), Error> {
    let skin = model.skin.as_ref().ok_or("model has no skin")?;
    if palette.len() < skin.joints.len()
        || clip.sample_count == 0
        || !(0.0..=1.0).contains(&normalized_time)
    {
        return Err("invalid clip sample time, sample count or palette capacity".into());
    }
    let sample = normalized_time * (clip.sample_count - 1) as f32;
    let lo = sample.floor() as usize;
    let hi = (lo + 1).min(clip.sample_count as usize - 1);
    let t = sample.fract();
    let mut local: Vec<_> = skin.bones.iter().map(|bone| bone.rest).collect();
    for track in &clip.tracks {
        let pose = local
            .get_mut(track.bone as usize)
            .ok_or("invalid track bone")?;
        if let Some(track) = &track.translation {
            let (a, b) = track_pair(track, lo, hi)?;
            pose.translation = a.lerp(b, t);
        }
        if let Some(track) = &track.rotation {
            let (a, b) = track_pair(track, lo, hi)?;
            pose.rotation = a.slerp(b, t);
        }
    }
    let mut world = Vec::with_capacity(skin.bones.len());
    for (bone, pose) in skin.bones.iter().zip(local) {
        let parent = match bone.parent {
            Some(index) => *world.get(index as usize).ok_or("invalid bone hierarchy")?,
            None => Mat4::IDENTITY,
        };
        world.push(parent * pose.matrix());
    }
    for (dst, joint) in palette.iter_mut().zip(&skin.joints) {
        *dst = *world.get(joint.bone as usize).ok_or("invalid joint bone")? * joint.inverse_bind;
    }
    Ok(())
}

fn track_pair<T: Copy>(track: &Track<T>, lo: usize, hi: usize) -> Result<(T, T), Error> {
    match track {
        Track::Constant(value) => Ok((*value, *value)),
        Track::Samples(samples) => {
            let a = *samples.get(lo).ok_or("invalid track sample count")?;
            let b = *samples.get(hi).ok_or("invalid track sample count")?;
            Ok((a, b))
        }
    }
}
