//! Projected mesh error and hysteresis for camera-dependent detail selection.

use crate::Preset;
use glam::{Mat4, Vec3};
use std::ops::Range;

#[derive(Clone)]
pub(crate) struct Level {
    pub error: f32,
    pub indices: Range<u32>,
}

pub(crate) struct View {
    clip: Mat4,
    pixels: [f32; 2],
}

impl View {
    /// Converts the viewport dimensions in pixels and tier tolerance to projection scales.
    pub fn new(clip: Mat4, size: [u32; 2], preset: Preset) -> Self {
        let tolerance = match preset {
            Preset::High => 1.,
            Preset::Medium => 1.5,
            Preset::Mobile => 2.,
        };
        Self {
            clip,
            pixels: size.map(|v| v as f32 * 0.5 / tolerance),
        }
    }

    /// Selects detail by projected error, using the previous level to avoid oscillation near
    /// thresholds.
    pub fn select(
        &self,
        transform: Mat4,
        center: Vec3,
        half: Vec3,
        levels: &[Level],
        previous: u8,
    ) -> u8 {
        let Some(scale) = projected_scale(self.clip * transform, center, half, self.pixels) else {
            return 0;
        };
        let mut level = 0;
        for lod in levels {
            // Coarsen only below 80% of the budget. Refine at the full budget.
            let limit = if level < previous { 1. } else { 0.8 };
            if lod.error * scale > limit {
                break;
            }
            level += 1;
        }
        level
    }
}

/// Bounds screen displacement per unit of error, or returns None for a box crossing the eye.
pub(crate) fn projected_scale(
    clip: Mat4,
    center: Vec3,
    half: Vec3,
    pixels: [f32; 2],
) -> Option<f32> {
    // Project local displacements along the two screen axes. The nearest
    // box depth also works for orthographic cameras (constant w).
    let w = clip.row(3);
    let depth = w.dot(center.extend(1.)) - half.dot(w.truncate().abs());
    if !depth.is_finite() || depth <= 0. {
        return None;
    }
    // The derivative of x/w also depends on depth displacement.
    // Bound its numerator over the local box, including off-axis
    // objects and nonuniform transforms. Orthographic w has no gradient.
    let projected = clip * center.extend(1.);
    let axis_scale = |axis: usize| {
        let row = clip.row(axis).truncate();
        let gradient = w.truncate();
        let ndc = projected[axis] / projected.w;
        let derivative = row - gradient * ndc;
        let span = half.dot(derivative.abs()) / depth;
        // Only the visible portion of a wide wall affects the screen.
        let low = (ndc - span).clamp(-1., 1.);
        let high = (ndc + span).clamp(-1., 1.);
        let length = (row - gradient * low)
            .length_squared()
            .max((row - gradient * high).length_squared())
            .sqrt();
        length * pixels[axis] / depth
    };
    Some(axis_scale(0).max(axis_scale(1)))
}

pub(crate) fn color(level: u8) -> [u8; 3] {
    match level {
        0 => [20, 210, 65],
        1 => [20, 128, 255],
        2 => [255, 200, 12],
        3 => [255, 60, 15],
        _ => [155, 35, 255],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoom_replay() {
        let levels = [
            Level {
                error: 0.01,
                indices: 0..300,
            },
            Level {
                error: 0.04,
                indices: 300..375,
            },
        ];
        let view = View::new(
            glam::camera::rh::proj::directx::perspective(90_f32.to_radians(), 1., 0.1, 500.),
            [1000; 2],
            Preset::High,
        );
        let mut level = 0;
        let mut changes = vec![];
        for depth in [
            2., 5.9, 6.1, 5.95, 6.2, 7., 6.1, 5.9, 6.2, 5.95, 19., 21., 26., 19.1, 18.9, 17., 5.,
            4.,
        ] {
            let next = view.select(
                Mat4::from_translation(Vec3::NEG_Z * depth),
                Vec3::ZERO,
                Vec3::ZERO,
                &levels,
                level,
            );
            if level != next {
                changes.push(next);
            }
            level = next;
        }
        assert_eq!(changes, [1, 2, 1, 0]);
    }
    #[test]
    fn depth_displacement_matters_off_axis_and_near_the_camera() {
        let levels = [Level {
            error: 0.01,
            indices: 0..30,
        }];
        let view = View::new(
            glam::camera::rh::proj::directx::perspective(90_f32.to_radians(), 1., 0.1, 500.),
            [1000; 2],
            Preset::High,
        );
        let pick = |x, radius| {
            view.select(
                Mat4::IDENTITY,
                Vec3::new(x, 0., -7.),
                Vec3::splat(radius),
                &levels,
                0,
            )
        };
        assert_eq!(pick(0., 0.), 1);
        assert_eq!(pick(6., 0.), 0);
        assert_eq!(pick(0., 7.), 0);
        assert_eq!(
            view.select(
                Mat4::IDENTITY,
                Vec3::NEG_Z * 12.,
                Vec3::new(100., 1., 0.1),
                &levels,
                0
            ),
            1
        );
    }

    #[test]
    fn orthographic_scale_resolution_and_budget() {
        let levels = [Level {
            error: 0.005,
            indices: 0..30,
        }];
        let pick = |preset, size, scale| {
            View::new(Mat4::IDENTITY, [size; 2], preset).select(
                Mat4::from_scale(Vec3::splat(scale)),
                Vec3::ZERO,
                Vec3::ONE,
                &levels,
                0,
            )
        };
        assert_eq!(pick(Preset::High, 500, 1.), 0);
        assert_eq!(pick(Preset::Mobile, 500, 1.), 1);
        assert_eq!(pick(Preset::Medium, 400, 1.), 1);
        assert_eq!(pick(Preset::High, 250, 1.), 1);
        assert_eq!(pick(Preset::High, 250, 2.), 0);
    }
}
