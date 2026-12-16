use super::{Camera, Mat4, Vec2, Vec3};
use amper_ui::ScreenShake;

/// Camera shake driven by squared trauma. Distance and duration have hard upper bounds.
#[derive(Clone, Copy)]
pub struct Shake {
    /// Phase seed, default 1.
    pub seed: u32,
    /// Maximum displacement in view units, default 0.2.
    pub distance: f32,
    /// Ignored for compatibility. Shake never rotates the view.
    pub roll: f32,
    /// Trauma lost per second, default 2.
    pub decay: f32,
}
impl Default for Shake {
    fn default() -> Self {
        Self {
            seed: 1,
            distance: 0.2,
            roll: 0.,
            decay: 2.,
        }
    }
}
/// Camera tracking settings for [Camera::follow]. Negative radius and rate act as zero.
pub struct Follow {
    /// World-space dead zone.
    pub radius: f32,
    /// Seconds of velocity to anticipate.
    pub ahead: f32,
    /// Exponential response per second.
    pub rate: f32,
}
#[derive(Default)]
pub(super) struct Motion {
    config: Option<Shake>,
    trauma: f64,
    impact: f64,
    strength: ScreenShake,
    age: f64,
    quiet: f64,
    triggered: bool,
    phase: f64,
    pub(super) offset: Option<Mat4>,
}
// At unit depth and a 90-degree vertical field of view this is about two
// pixels on a 1080p screen. Clamp before applying the player's multiplier.
const MAX_DISTANCE: f32 = 0.0036;
// Allow for rounding when summing f32 frame intervals at the boundary.
const DURATION: f64 = amper_ui::SHAKE_SECONDS as f64 - f32::EPSILON as f64;

impl Camera {
    /// Enable shake or replace its settings without clearing trauma. Shake starts disabled.
    pub fn enable_shake(&mut self, config: Shake) {
        self.motion.config = Some(config);
    }
    /// Clear the shake offset, accumulated trauma, phase and settings.
    pub fn disable_shake(&mut self) {
        let m = &mut self.motion;
        m.config = None;
        m.trauma = 0.;
        m.impact = 0.;
        m.phase = 0.;
        m.offset = None;
    }
    pub(super) fn add_trauma(&mut self, value: f32) {
        if self.motion.config.is_some() && value > 0. {
            self.motion.triggered = true;
            self.motion.trauma = (self.motion.trauma + value.max(0.) as f64).min(1.);
        }
    }
    // Keep a single impact envelope independent of manually authored camera motion.
    pub(crate) fn impact_shake(&mut self, kick: f32, level: ScreenShake) {
        self.motion.strength = level;
        let strength = f32::from(level);
        self.motion.impact = if strength > 0. {
            self.motion.impact.max(f64::from(kick)).min(1.)
        } else {
            0.
        };
        if kick * strength > 0. {
            self.motion.triggered = true;
            self.observer.emit(super::CameraCall::Kick(kick * strength));
        }
    }
    pub(super) fn advance_shake(&mut self, dt: f32) {
        let state = &mut self.motion;
        let dt = f64::from(dt.max(0.));
        // Only a quiet gap arms another burst. Hits can add strength but
        // cannot move the deadline, even when a game kicks every frame.
        if std::mem::take(&mut state.triggered) {
            if state.quiet >= DURATION {
                state.age = 0.;
            }
            state.quiet = 0.;
        }
        state.quiet += dt;
        state.age += dt;
        let strength = f32::from(state.strength);
        if state.age >= DURATION || strength <= 0. {
            state.offset = None;
            state.trauma = 0.;
            state.impact = 0.;
            return;
        }
        let c = state.config.unwrap_or_default();
        state.phase += dt;
        state.trauma = (state.trauma - dt * c.decay.max(0.) as f64).max(0.);
        state.impact = (state.impact - dt * f64::from(Shake::default().decay)).max(0.);
        let envelope = (1. - state.age / DURATION).max(0.);
        let amplitude = state.trauma.max(state.impact).min(envelope).powi(2) as f32 * strength;
        state.offset = (amplitude > 0.).then(|| {
            let wave = |freq: f64| {
                (state.phase * freq + f64::from(c.seed.wrapping_mul(2654435761)) * 1e-8).sin()
                    as f32
            };
            let xy = Vec2::new(wave(83.), wave(107.)).clamp_length_max(1.)
                * c.distance.clamp(0., MAX_DISTANCE)
                * amplitude;
            Mat4::from_translation(xy.extend(0.))
        });
    }
    /// Returns the smoothed target for the caller's view matrix.
    pub fn follow(&mut self, position: Vec3, velocity: Vec3, settings: Follow, dt: f32) -> Vec3 {
        let delta = position + velocity * settings.ahead - self.target;
        let outside = delta - delta.clamp_length_max(settings.radius.max(0.));
        self.set_target(self.target + outside * response(settings.rate, dt));
        self.target
    }
    /// Cursor and viewport in pixels. Returns displacement along screen right and down.
    pub fn edge_scroll(cursor: Vec2, size: Vec2, margin: f32, speed: f32, dt: f32) -> Vec2 {
        if margin <= 0.
            || size.min_element() <= 0.
            || cursor.min_element() < 0.
            || cursor.cmpgt(size).any()
        {
            return Vec2::ZERO;
        }
        let width = margin.min(size.min_element() * 0.5);
        let pressure = |d: Vec2| (Vec2::ONE - d / width).max(Vec2::ZERO);
        (pressure(size - cursor) - pressure(cursor)).clamp_length_max(1.) * speed * dt.max(0.)
    }
    /// Move toward the goal exponentially. Use the same units for both zoom values, rate per
    /// second and elapsed seconds for `dt`. Nonpositive rate or time holds the current zoom.
    pub fn smooth_zoom(current: f32, goal: f32, rate: f32, dt: f32) -> f32 {
        current + (goal - current) * response(rate, dt)
    }
}
fn response(rate: f32, dt: f32) -> f32 {
    -(-rate.max(0.) * dt.max(0.)).exp_m1()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn sample(n: u32, seed: u32, kick: f32) -> (Vec3, f32, Mat4) {
        let mut c = Camera::default();
        c.set_matrices(Mat4::IDENTITY, Mat4::IDENTITY);
        c.enable_shake(Shake {
            seed,
            ..Default::default()
        });
        c.kick(kick);
        let mut zoom = 1.;
        for _ in 0..n {
            let dt = 0.2 / n as f32;
            c.follow(
                Vec3::X * 10.,
                Vec3::X,
                Follow {
                    radius: 2.,
                    ahead: 1.,
                    rate: 5.,
                },
                dt,
            );
            zoom = Camera::smooth_zoom(zoom, 3., 5., dt);
            c.advance_shake(dt * 0.5);
        }
        (c.listener(), zoom, c.view().unwrap())
    }
    #[test]
    fn independent() {
        let (p, z, m) = sample(6, 7, 3.);
        let (q, w, b) = sample(24, 7, 1.);
        assert!(p.abs_diff_eq(q, 1e-5) && (z - w).abs() < 1e-5 && m.abs_diff_eq(b, 1e-5));
        assert!((p.x - 9. * (1. - (-1f32).exp())).abs() < 1e-5);
        assert_ne!(m, sample(6, 8, 1.).2);
        assert!(
            m.w_axis.truncate().length() > 0.
                && m.w_axis.truncate().length() <= 0.2
                && m.x_axis.y == 0.
        );
    }
    #[test]
    fn one_kick_expires_without_decay() {
        let mut c = Camera::default();
        c.enable_shake(Shake {
            decay: 0.,
            ..Default::default()
        });
        c.kick(f32::MAX);
        c.advance_shake(0.01);
        assert!(c.motion.offset.is_some());
        c.advance_shake(0.14);
        assert!(c.motion.offset.is_none());
    }
    #[test]
    fn burst_deadline_and_cap() {
        let mut c = Camera::default();
        c.enable_shake(Shake {
            distance: f32::MAX,
            roll: f32::MAX,
            decay: 0.,
            seed: 7,
        });
        for i in 1..=60 {
            c.kick(f32::MAX);
            c.impact_shake(f32::MAX, ScreenShake::Full);
            c.advance_shake(0.01);
            if i < 15 {
                let m = c.motion.offset.unwrap();
                assert!(m.w_axis.truncate().length() <= MAX_DISTANCE);
                assert_eq!(m, Mat4::from_translation(m.w_axis.truncate()));
            } else {
                assert!(c.motion.offset.is_none());
            }
        }
        c.advance_shake(0.2);
        c.kick(1.);
        c.impact_shake(0., ScreenShake::Off);
        c.advance_shake(0.01);
        assert!(c.motion.offset.is_none());
    }
    #[test]
    fn dead_zone_and_edges() {
        let mut camera = Camera::default();
        let settings = Follow {
            radius: 2.,
            ahead: 0.,
            rate: 8.,
        };
        assert_eq!(camera.follow(Vec3::X, Vec3::ZERO, settings, 1.), Vec3::ZERO);
        let size = Vec2::splat(100.);
        assert_eq!(
            Camera::edge_scroll(size * 0.5, size, 10., 5., 1.),
            Vec2::ZERO
        );
        assert!((Camera::edge_scroll(size, size, 10., 5., 1.).length() - 5.).abs() < 1e-5);
    }
    #[test]
    fn legacy_and_decay() {
        let mut c = Camera::default();
        let v = Mat4::from_rotation_x(1.);
        c.set_matrices(v, Mat4::IDENTITY);
        c.kick(1.);
        c.advance_shake(0.1);
        assert_eq!(c.view_projection(), v);
        c.enable_shake(Shake::default());
        c.kick(1.);
        c.advance_shake(0.01);
        assert_ne!(c.view_projection(), v);
        c.advance_shake(2.);
        assert_eq!(c.view(), Some(v));
        assert_eq!(
            Camera::edge_scroll(Vec2::new(100., 50.), Vec2::splat(100.), 10., 8., 0.5),
            Vec2::X * 4.
        );
    }
}
