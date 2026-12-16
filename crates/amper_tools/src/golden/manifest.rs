//! Replay frame descriptions, camera imports and headless backend selection.

use amper_client::{
    Error,
    capture::{CameraMatrices, FixedStep},
    glam::Mat4,
    headless::Gpu,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use super::Scores;

/// Simulation ticks per second used to locate replay frames.
pub const TICK_HZ: u32 = 60;

/// One frame to render from a game replay. File paths are relative to this manifest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneManifest {
    /// Nonempty scene key made of ASCII letters, digits, underscores and hyphens.
    pub id: String,
    /// Replay file passed to the game's loader.
    pub journal: PathBuf,
    /// Whole simulation tick at which to anchor the capture.
    pub tick: u64,
    /// Fraction of a tick past the anchor, from zero inclusive to one exclusive.
    pub subtick: f64,
    /// External matrices or a camera to resolve in the game adapter.
    pub camera: SceneCamera,
    /// Nonzero width and height in pixels, defaulting to 1920 by 1080. Width must fit three
    /// panels in a `u32`.
    #[serde(default = "default_resolution")]
    pub resolution: [u32; 2],
    /// Whether to draw the game's interface over the scene.
    pub ui: Ui,
    /// Presentation seed for the replay adapter to reproduce visual randomness.
    pub seed: u64,
    /// Optional human-readable context for the comparison, empty by default.
    #[serde(default)]
    pub notes: String,
    /// Defaults to `<id>.png` in the manifest directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<PathBuf>,
    /// Named pixel selections scored in addition to the entire frame.
    #[serde(default)]
    pub masks: BTreeMap<String, SceneMask>,
    /// Whole-frame limits inherited by masks without overrides.
    pub thresholds: Scores,
}

fn default_resolution() -> [u32; 2] {
    [1920, 1080]
}

/// Camera source for one replay frame. The adapter resolves named cameras and rigs.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SceneCamera {
    /// Apply an inline camera export.
    Matrices(
        /// View and projection in the exported depth convention.
        MatrixExport,
    ),
    /// Read camera matrices from a separate JSON file.
    Sidecar {
        /// Path to a serialized [`MatrixExport`] relative to the manifest.
        sidecar: PathBuf,
    },
    /// Select a camera known to the game.
    Named(
        /// Camera identifier interpreted by the replay adapter.
        String,
    ),
    /// Ask the game to configure a parameterized camera.
    Rig {
        /// Game-defined camera rig identifier.
        rig: String,
        /// Rig settings passed through as JSON, defaulting to null.
        #[serde(default)]
        parameters: serde_json::Value,
    },
}

/// Arrays contain rows in the source projection. Depth defaults to the OpenGL range.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MatrixExport {
    /// Row-major world-to-camera transform.
    pub view: [[f32; 4]; 4],
    /// Row-major camera-to-clip transform in the declared depth convention.
    pub projection: [[f32; 4]; 4],
    /// Depth range to interpret before conversion to wgpu.
    #[serde(default)]
    pub clip_depth: ClipDepth,
}

impl MatrixExport {
    fn camera(self) -> CameraMatrices {
        let view = Mat4::from_cols_array_2d(&self.view).transpose();
        let projection = Mat4::from_cols_array_2d(&self.projection).transpose();
        match self.clip_depth {
            ClipDepth::OpenGl => CameraMatrices::from_opengl(view, projection),
            ClipDepth::Wgpu => CameraMatrices { view, projection },
        }
    }
}

/// Normalized depth convention of the imported projection.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipDepth {
    /// Convert depths from −1 through 1 to the wgpu range.
    #[default]
    #[serde(rename = "opengl")]
    OpenGl,
    /// Use depths from zero through one unchanged.
    Wgpu,
}

/// Interface visibility during golden capture.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Ui {
    /// Omit the game UI from the frame.
    Off,
    /// Include the game UI in the comparison.
    On,
}

/// Region defined by nontransparent pixels with at least one nonzero RGB channel.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SceneMask {
    /// Mask image matching the scene resolution, relative to the manifest.
    pub png: PathBuf,
    /// When absent, use the scene's thresholds for this mask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thresholds: Option<Scores>,
}

/// Headless GPU selection for rendering and grouping scores.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    /// Request software Vulkan rendering with Lavapipe.
    #[default]
    Lavapipe,
    /// Request the GL backend.
    Gl,
    /// Allow any available backend.
    Any,
}

impl Backend {
    /// Parse a backend name from the command line.
    ///
    /// # Errors
    ///
    /// Rejects anything except `lavapipe`, `gl` or `any`, including invalid UTF-8.
    pub fn parse(name: &OsStr) -> Result<Self, Error> {
        match name.to_str() {
            Some("lavapipe") => Ok(Self::Lavapipe),
            Some("gl") => Ok(Self::Gl),
            Some("any") => Ok(Self::Any),
            _ => Err("backend must be lavapipe, gl or any".into()),
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Lavapipe => "lavapipe",
            Self::Gl => "gl",
            Self::Any => "any",
        }
    }

    pub(super) fn gpu(self) -> Gpu {
        match self {
            Self::Lavapipe => Gpu::Lavapipe,
            Self::Gl => Gpu::Gl,
            Self::Any => Gpu::Any,
        }
    }
}

pub(super) struct LoadedScene {
    pub path: PathBuf,
    pub base: PathBuf,
    pub scene: SceneManifest,
}

impl LoadedScene {
    /// Read a scene and retain its parent directory for resolving assets.
    ///
    /// # Errors
    ///
    /// Fails on file or JSON errors, invalid names, frame timing, dimensions or score limits.
    pub fn read(path: &Path) -> Result<Self, Error> {
        let source = fs::read(path)?;
        let scene: SceneManifest =
            serde_json::from_slice(&source).map_err(|err| format!("{}: {err}", path.display()))?;
        let base = path.parent().unwrap_or_else(|| Path::new("")).into();
        let loaded = Self {
            path: path.into(),
            base,
            scene,
        };
        loaded.validate()?;
        Ok(loaded)
    }

    fn validate(&self) -> Result<(), Error> {
        let scene = &self.scene;
        if !valid_name(&scene.id) {
            return Err(
                "scene id must contain only ASCII letters, digits, underscores and hyphens".into(),
            );
        }
        self.step()?;
        if scene.resolution.contains(&0) || scene.resolution[0] > u32::MAX / 3 {
            return Err(
                "scene requires a nonzero resolution that fits a three-panel montage".into(),
            );
        }
        if !scene.thresholds.valid() {
            return Err("scene FLIP limits must be in [0, 1] and SSIM in [-1, 1]".into());
        }
        for (id, mask) in &scene.masks {
            if !valid_name(id) || mask.thresholds.is_some_and(|limits| !limits.valid()) {
                return Err(format!("invalid mask name or thresholds: {id}").into());
            }
        }
        Ok(())
    }

    /// Anchor a fixed-rate capture to the requested replay tick and fraction.
    ///
    /// # Errors
    ///
    /// Rejects a fractional tick outside `[0, 1)`.
    pub fn step(&self) -> Result<FixedStep, Error> {
        FixedStep::new(self.scene.tick, self.scene.subtick, TICK_HZ, TICK_HZ)
    }

    /// Prepare external camera matrices, leaving game-defined cameras as `None`.
    ///
    /// # Errors
    ///
    /// Propagates sidecar read and JSON decoding errors.
    pub fn camera(&self) -> Result<Option<CameraMatrices>, Error> {
        let matrices = match &self.scene.camera {
            SceneCamera::Named(_) | SceneCamera::Rig { .. } => return Ok(None),
            SceneCamera::Matrices(matrices) => *matrices,
            SceneCamera::Sidecar { sidecar } => {
                let path = self.base.join(sidecar);
                serde_json::from_slice(&fs::read(&path)?)
                    .map_err(|err| format!("{}: {err}", path.display()))?
            }
        };
        Ok(Some(matrices.camera()))
    }
}

fn valid_name(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}
