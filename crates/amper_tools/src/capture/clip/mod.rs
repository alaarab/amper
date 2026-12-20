//! Tick-addressed capture for replay drivers and live clients.

mod palette;
mod recorder;
pub use recorder::{AUDIO_RATE, FrameDigest, Recorder, record};

use serde::{Deserialize, Serialize};
use std::{io, path::PathBuf};

/// Sample a simulation interval into at most 10,000 GIF or MP4 frames.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    /// Inclusive start and exclusive end, in simulation ticks.
    pub ticks: [u32; 2],
    /// Simulation ticks per second, strictly positive.
    pub hz: u32,
    /// Positive output frames per second, at most 100 for GIF. Rates above the tick rate repeat
    /// ticks.
    pub fps: u32,
    /// Frame width and height in pixels, each from 1 through 8192.
    pub size: [u32; 2],
    /// Camera to resolve when rendering a new view.
    pub camera: Camera,
    /// Absolute destination ending in `.gif` or `.mp4`.
    pub output: PathBuf,
    /// Game-defined replay source, initial state or tuning.
    #[serde(default)]
    pub fixture: serde_json::Value,
}

/// Viewpoint held still or positioned relative to a game entity.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum Camera {
    /// Look from a stationary world position toward a fixed point.
    Fixed {
        /// Finite camera position in world coordinates.
        eye: [f32; 3],
        /// Finite look-at point distinct from the eye.
        target: [f32; 3],
        /// Vertical field of view in degrees, strictly between 0 and 180.
        fov: f32,
    },
    /// Aim at an entity and translate the eye with it.
    Follow {
        /// Entity ID passed to the position lookup when resolving this camera.
        entity: u64,
        /// Nonzero world-space displacement from the entity to the camera.
        offset: [f32; 3],
        /// Vertical field of view in degrees, strictly between 0 and 180.
        fov: f32,
    },
}

/// World-space camera with vertical field of view in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Resolved world position of the camera.
    pub eye: [f32; 3],
    /// World point the camera faces at this tick.
    pub target: [f32; 3],
    /// Vertical field of view in degrees, strictly between 0 and 180 after resolution.
    pub fov: f32,
}

impl Camera {
    /// Resolve after advancing the world to the sampled tick.
    pub fn resolve(self, position: impl FnOnce(u64) -> Option<[f32; 3]>) -> io::Result<View> {
        let view = match self {
            Self::Fixed { eye, target, fov } => View { eye, target, fov },
            Self::Follow {
                entity,
                offset,
                fov,
            } => {
                let target = position(entity)
                    .ok_or_else(|| io::Error::other(format!("missing camera entity {entity}")))?;
                View {
                    eye: std::array::from_fn(|i| target[i] + offset[i]),
                    target,
                    fov,
                }
            }
        };
        if !(view.fov > 0. && view.fov < 180.)
            || view.eye == view.target
            || !view.eye.into_iter().chain(view.target).all(f32::is_finite)
        {
            return Err(io::Error::other(
                "expected distinct finite eye and target and 0 < fov < 180",
            ));
        }
        Ok(view)
    }
}

impl Clip {
    /// Validate the request and return the exact number of output frames.
    pub fn frame_count(&self) -> io::Result<u32> {
        let [start, end] = self.ticks;
        let format = self.output.extension().and_then(|s| s.to_str());
        if !matches!(format, Some("gif" | "mp4")) || !self.output.is_absolute() {
            return Err(io::Error::other("expected absolute .gif or .mp4 output"));
        }
        if start >= end
            || self.hz == 0
            || self.fps == 0
            || (format == Some("gif") && self.fps > 100)
            || !self.size.iter().all(|n| (1..=8192).contains(n))
        {
            return Err(io::Error::other(
                "expected increasing ticks, positive hz and fps (GIF up to 100), size 1..8192",
            ));
        }
        self.camera.resolve(|_| Some([0.; 3]))?;
        let frames = (u64::from(end - start) * u64::from(self.fps)).div_ceil(self.hz.into());
        if frames > 10000 {
            return Err(io::Error::other("clip exceeds 10000 frames"));
        }
        Ok(frames as u32)
    }

    fn tick(&self, frame: u32) -> u32 {
        self.ticks[0] + (u64::from(frame) * u64::from(self.hz) / u64::from(self.fps)) as u32
    }
}

#[cfg(test)]
mod tests;
