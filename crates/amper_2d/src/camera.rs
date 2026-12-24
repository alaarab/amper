//! Framing rules on top of [`Camera2D::follow`].
// Presentation math only, outside deterministic rules.
#![allow(clippy::disallowed_methods)]
use crate::{Camera2D, Vec2};

/// Moves a [`Camera2D`] with a dead zone and look-ahead. Keep one for each camera. The camera's own `limits`
/// and `smoothing` still apply. Without a dead zone and look-ahead this is the same as [`Camera2D::follow`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFollow2D {
    /// Width and height, in screen pixels, of the box around the view's center in which the target moves
    /// without moving the camera.
    pub dead_zone: Vec2,
    /// Show the place the target reaches after this many seconds at its current speed.
    pub look_ahead: f32,
    /// Most world pixels to look ahead on each axis. Set an axis to zero to look ahead only on the other.
    pub look_ahead_limit: Vec2,
    /// Exponential response rate of the look-ahead per second. Zero follows the speed immediately.
    pub look_ahead_smoothing: f32,
    /// Last target and the point the dead zone surrounds.
    state: Option<[Vec2; 2]>,
    lead: Vec2,
}
impl CameraFollow2D {
    /// A rule with this dead zone and look-ahead time, a limit of 128 pixels and a smooth look-ahead.
    pub fn new(dead_zone: Vec2, look_ahead: f32) -> Self {
        Self {
            dead_zone,
            look_ahead,
            look_ahead_limit: Vec2::splat(128.),
            look_ahead_smoothing: 4.,
            state: None,
            lead: Vec2::ZERO,
        }
    }
    /// Forget the target's motion. Call this after a teleport or a cut. The next update centers the target.
    pub fn reset(&mut self) {
        self.state = None;
        self.lead = Vec2::ZERO;
    }
    /// Tracks a world point over `dt` seconds in a viewport of the given pixel size.
    pub fn update(&mut self, camera: &mut Camera2D, target: Vec2, dt: f32, viewport: Vec2) {
        let [last, mut anchor] = self.state.unwrap_or([target; 2]);
        let half =
            self.dead_zone.clamp(Vec2::ZERO, viewport.max(Vec2::ZERO)) * 0.5 / camera.scale().abs();
        let gap = target - anchor;
        anchor = if half == Vec2::ZERO {
            target
        } else {
            anchor + gap - gap.clamp(-half, half)
        };
        if dt > 0. {
            let limit = self.look_ahead_limit.max(Vec2::ZERO);
            let lead = ((target - last) / dt * self.look_ahead).clamp(-limit, limit);
            let weight = if self.look_ahead_smoothing > 0. {
                1. - (-self.look_ahead_smoothing * dt).exp()
            } else {
                1.
            };
            self.lead += (lead - self.lead) * weight;
        }
        self.state = Some([target, anchor]);
        camera.follow(anchor + self.lead, dt, viewport);
    }
}

#[test]
fn dead_zone_and_look_ahead_frame_the_target() {
    let viewport = Vec2::new(320., 180.);
    let mut camera = Camera2D {
        zoom: Vec2::splat(2.),
        ..Default::default()
    };
    // 40 by 20 screen pixels are 10 by 5 world pixels to each side.
    let mut follow = CameraFollow2D::new(Vec2::new(40., 20.), 0.);
    let mut go = |follow: &mut CameraFollow2D, x: f32, y: f32| {
        follow.update(&mut camera, Vec2::new(x, y), 0.5, viewport);
        camera.center
    };
    assert_eq!(go(&mut follow, 100., 50.), Vec2::new(100., 50.));
    assert_eq!(go(&mut follow, 108., 46.), Vec2::new(100., 50.));
    assert_eq!(go(&mut follow, 115., 50.), Vec2::new(105., 50.));
    assert_eq!(go(&mut follow, 100., 40.), Vec2::new(105., 45.));

    // 20 pixels in half a second is 40 a second, so a quarter second ahead is 10 pixels.
    let mut follow = CameraFollow2D::new(Vec2::ZERO, 0.25);
    follow.look_ahead_smoothing = 0.;
    follow.look_ahead_limit = Vec2::new(15., 0.);
    assert_eq!(go(&mut follow, 0., 0.), Vec2::ZERO);
    assert_eq!(go(&mut follow, 20., 20.), Vec2::new(30., 20.));
    assert_eq!(go(&mut follow, 120., 20.), Vec2::new(135., 20.));
    assert_eq!(go(&mut follow, 120., 20.), Vec2::new(120., 20.));
    follow.reset();
    assert_eq!(go(&mut follow, 900., 0.), Vec2::new(900., 0.));
}

#[test]
fn plain_rules_match_follow() {
    let viewport = Vec2::new(320., 180.);
    let mut a = Camera2D {
        smoothing: 5.,
        limits: Some([Vec2::ZERO, Vec2::splat(900.)]),
        ..Default::default()
    };
    let mut b = a;
    let mut follow = CameraFollow2D::new(Vec2::ZERO, 0.);
    for i in 0..60 {
        let target = Vec2::new(i as f32 * 13.7, 300.1 - i as f32 * 9.3);
        a.follow(target, 0.016, viewport);
        follow.update(&mut b, target, 0.016, viewport);
        assert_eq!(a, b);
    }
}
