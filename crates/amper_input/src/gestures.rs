//! Feed logical pixels and monotonic seconds. Positive rotation is clockwise.
use crate::{LONG_PRESS_SECONDS, TAP_MAX_SECONDS, TAP_SLOP, TouchPhase, Vec2};

#[derive(Debug, PartialEq, Clone, Copy)]
/// Gesture emitted by [`Recognizer`] for one finger or a pair.
pub enum Motion {
    /// A finger lifted within [`TAP_MAX_SECONDS`] without moving beyond [`TAP_SLOP`], starting a possible double tap.
    Tap(
        /// Release position in logical pixels.
        Vec2,
    ),
    /// A second tap within 0.32 seconds and 24 logical pixels of the first.
    DoubleTap(
        /// Second release position in logical pixels.
        Vec2,
    ),
    /// A single finger stayed within [`TAP_SLOP`] for at least [`LONG_PRESS_SECONDS`].
    LongPress(
        /// Finger position in logical pixels when recognized.
        Vec2,
    ),
    /// A release at least 48 logical pixels from the start within half a second.
    Swipe {
        /// Initial contact position in logical pixels.
        start: Vec2,
        /// Displacement from contact to release in logical pixels.
        delta: Vec2,
    },
    /// Relative to the start of the pair.
    Pinch {
        /// Current midpoint in logical pixels.
        centre: Vec2,
        /// Current separation divided by the first separation of at least four logical pixels.
        scale: f32,
    },
    /// Accumulated turn of the line between two fingers.
    Rotate {
        /// Current pivot at the fingers' midpoint in logical pixels.
        centre: Vec2,
        /// Total angle in radians, positive clockwise.
        radians: f32,
    },
}

struct Finger {
    id: u64,
    start: Vec2,
    at: Vec2,
    time: f64,
    moved: bool,
    consumed: bool,
}

#[derive(Default)]
/// Tracks up to two fingers and remembers a prior tap between calls to [`Self::feed`].
pub struct Recognizer {
    fingers: Vec<Finger>,
    tap: Option<(f64, Vec2)>,
    baseline: Option<Vec2>,
    previous: Option<Vec2>,
    rotation: f32,
}
impl Recognizer {
    /// Forgets all contacts, pair measurements and any pending double tap.
    pub fn cancel(&mut self) {
        *self = Self::default()
    }
    /// Call even on stationary frames.
    pub fn advance(&mut self, now: f64, mut emit: impl FnMut(Motion)) {
        if let [f] = self.fingers.as_mut_slice()
            && !f.moved
            && !f.consumed
            && now - f.time >= LONG_PRESS_SECONDS
        {
            f.consumed = true;
            self.tap = None;
            emit(Motion::LongPress(f.at));
        }
    }
    /// Feeds one contact phase in logical pixels and monotonic seconds, emitting motions immediately. Cancelling a tracked finger resets recognition.
    pub fn feed(
        &mut self,
        id: u64,
        phase: TouchPhase,
        at: Vec2,
        now: f64,
        mut emit: impl FnMut(Motion),
    ) {
        use TouchPhase::*;
        if phase == Cancelled && !self.fingers.iter().any(|f| f.id == id) {
            return;
        }
        if !at.is_finite() || !now.is_finite() || phase == Cancelled {
            self.cancel();
            return;
        }
        if phase == Started {
            if self.fingers.len() >= 2 || self.fingers.iter().any(|f| f.id == id) {
                return;
            }
            self.fingers.push(Finger {
                id,
                start: at,
                at,
                time: now,
                moved: false,
                consumed: false,
            });
            if self.fingers.len() > 1 {
                self.tap = None;
                for f in &mut self.fingers {
                    f.consumed = true
                }
                self.baseline = self.vector();
                self.previous = self.baseline;
                self.rotation = 0.;
            }
            return;
        }
        let Some(i) = self.fingers.iter().position(|f| f.id == id) else {
            return;
        };
        let f = &mut self.fingers[i];
        let changed = f.at != at;
        f.at = at;
        f.moved |= f.start.distance(at) > TAP_SLOP;
        if changed && let Some(v) = self.vector() {
            if let Some(base) = self.baseline {
                let centre = (self.fingers[0].at + self.fingers[1].at) * 0.5;
                emit(Motion::Pinch {
                    centre,
                    scale: v.length() / base.length(),
                });
                let last = self.previous.unwrap_or(base);
                self.rotation += last.perp_dot(v).atan2(last.dot(v));
                self.previous = Some(v);
                emit(Motion::Rotate {
                    centre,
                    radians: self.rotation,
                });
            } else {
                self.baseline = Some(v)
            }
        }
        if phase != Ended {
            return;
        }
        self.advance(now, &mut emit);
        let f = self.fingers.remove(i);
        self.baseline = self.vector();
        if f.consumed {
            return;
        }
        let dt = now - f.time;
        let delta = at - f.start;
        let prior = self.tap.take();
        if !f.moved && dt <= TAP_MAX_SECONDS {
            if prior.is_some_and(|(t, p)| now - t <= 0.32 && p.distance(at) <= 24.) {
                emit(Motion::DoubleTap(at))
            } else {
                self.tap = Some((now, at));
                emit(Motion::Tap(at))
            }
        } else if dt <= 0.5 && delta.length() >= 48. {
            emit(Motion::Swipe {
                start: f.start,
                delta,
            })
        }
    }
    fn vector(&self) -> Option<Vec2> {
        let [a, b] = self.fingers.as_slice() else {
            return None;
        };
        let v = b.at - a.at;
        (v.length_squared() >= 16.).then_some(v)
    }
}

#[test]
fn golden() {
    use Motion::*;
    use TouchPhase::*;
    let mut r = Recognizer::default();
    let mut events = vec![];
    let o = Vec2::ZERO;
    let x = Vec2::X * 60.;
    let y = Vec2::Y * 120.;
    for (id, p, v, t) in [
        (0, Started, o, 0.),
        (0, Ended, o, 0.1),
        (1, Started, o, 0.2),
        (1, Ended, o, 0.3),
        (2, Started, o, 1.),
        (2, Ended, o, 1.6),
        (3, Started, o, 2.),
        (3, Ended, x, 2.2),
        (4, Started, o, 3.),
        (5, Started, x, 3.),
        (5, Moved, y, 3.1),
        (4, Ended, o, 3.2),
        (5, Ended, y, 3.2),
        (6, Started, o, 4.),
        (6, Cancelled, o, 4.1),
    ] {
        r.feed(id, p, v, t, |e| events.push(e));
    }
    assert_eq!(
        events,
        [
            Tap(o),
            DoubleTap(o),
            LongPress(o),
            Swipe { start: o, delta: x },
            Pinch {
                centre: y / 2.,
                scale: 2.
            },
            Rotate {
                centre: y / 2.,
                radians: std::f32::consts::FRAC_PI_2
            }
        ]
    );
}
