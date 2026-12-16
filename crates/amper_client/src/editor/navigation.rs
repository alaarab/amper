//! Desktop camera gestures, kept separate from scene edits and undo.
#![allow(clippy::disallowed_methods, reason = "interactive camera math")]
use super::*;
use std::collections::BTreeSet;
use winit::keyboard::KeyCode::{self, *};

/// Desktop camera gesture state for free flight and smooth framing.
pub struct Navigation {
    speed: f32,
    raw: Option<Vec2>,
    pointer: Option<Vec2>,
    held: bool,
    focus: Option<(Vec3, f32, f32)>,
}
impl Default for Navigation {
    fn default() -> Self {
        Self {
            speed: 5.,
            raw: None,
            pointer: None,
            held: false,
            focus: None,
        }
    }
}
impl Navigation {
    /// Accumulate raw pointer displacement until the next look update.
    pub fn motion(&mut self, delta: Vec2) {
        *self.raw.get_or_insert(Vec2::ZERO) += delta;
    }
    /// Unboosted world units per second during a look gesture, clamped to 0.05 through 1000.
    pub fn speed(&self) -> Option<f32> {
        self.pointer.map(|_| self.speed)
    }
    /// Begin a 0.24-second transition to a world target and viewing distance.
    pub fn focus(&mut self, target: Vec3, distance: f32) {
        self.focus = Some((target, distance, 0.24));
    }
    /// Ease target and distance over the elapsed seconds, or cancel without moving.
    pub fn update_focus(&mut self, target: &mut Vec3, distance: &mut f32, dt: f32, cancel: bool) {
        if cancel {
            self.focus = None;
        }
        if let Some((goal, radius, left)) = self.focus {
            let rest = (left - dt).max(0.);
            let amount = 1. - (rest / left).powi(3);
            *target = target.lerp(goal, amount);
            *distance += (radius - *distance) * amount;
            self.focus = (rest > 0.).then_some((goal, radius, rest));
        }
    }
    /// Track a look drag started inside the viewport, using raw motion when available and wheel
    /// input to change speed.
    pub fn look(
        &mut self,
        held: bool,
        inside: Option<Vec2>,
        cursor: Option<Vec2>,
        wheel: f32,
    ) -> Option<Vec2> {
        let raw = self.raw.take();
        if !held {
            self.pointer = None;
        } else if !self.held {
            self.pointer = inside;
        }
        self.held = held;
        let prev = self.pointer?;
        self.speed = (self.speed * (wheel * 0.002).exp()).clamp(0.05, 1000.);
        let next = cursor.unwrap_or(prev);
        self.pointer = Some(next);
        Some(raw.unwrap_or(next - prev))
    }
    /// Compute local displacement over `dt` seconds from WASD and E/Q, tripling speed with Shift.
    pub fn flight(&self, keys: &BTreeSet<KeyCode>, dt: f32) -> Vec3 {
        let axis = |a, b| f32::from(keys.contains(&a)) - f32::from(keys.contains(&b));
        let boost = if keys.contains(&ShiftLeft) || keys.contains(&ShiftRight) {
            3.
        } else {
            1.
        };
        Vec3::new(axis(KeyD, KeyA), axis(KeyE, KeyQ), axis(KeyS, KeyW)).normalize_or_zero()
            * dt
            * self.speed
            * boost
    }
}
impl Editor {
    /// Mouse and key events can arrive together before the first flight frame.
    pub fn consume_flight_keys(&mut self, cx: &PresentCx<'_>, captured: bool, inside: bool) {
        let right_edge = self.context_action.is_some_and(|id| {
            cx.editor_input
                .as_ref()
                .map_or(cx.input.state(), |i| &i.actions)
                .pressed(id)
                > 0
        });
        if !captured && (!inside || !right_edge || self.editing_text()) {
            return;
        }

        self.keys.retain(|(k, ..)| {
            !matches!(
                k.physical,
                PhysicalKey::Code(KeyW | KeyA | KeyS | KeyD | KeyE | KeyQ)
            )
        });
    }
}
#[test]
fn flight_and_focus() {
    let mut nav = Navigation::default();
    let p = Some(Vec2::ONE);
    assert_eq!(nav.look(true, None, p, 0.), None);
    assert_eq!(nav.look(true, p, p, 0.), None);
    nav.look(false, p, p, 0.);
    assert_eq!(nav.look(true, p, p, 100.), Some(Vec2::ZERO));
    nav.motion(Vec2::X * 80.);
    assert_eq!(nav.look(true, p, p, 0.), Some(Vec2::X * 80.));
    assert!(nav.flight(&[KeyW, KeyD].into(), 1.).length() > 5.);
    let mut t = Vec3::ZERO;
    let mut r = 5.;
    nav.focus(Vec3::Y, 2.);
    nav.update_focus(&mut t, &mut r, 0.1, false);
    assert!(t.y > 0. && t.y < 1.);
    nav.update_focus(&mut t, &mut r, 0.2, false);
    assert_eq!((t, r), (Vec3::Y, 2.));
}
