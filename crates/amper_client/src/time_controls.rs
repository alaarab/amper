//! Pause, step, slow motion and restart for a development build.
//!
//! A game turns them on with [`InitCx::time_controls`](crate::app::InitCx::time_controls), for
//! example in a mode that shows one unit. Frames keep coming while time is paused, so files
//! saved then are still picked up.

use crate::clock::Clock;
use winit::keyboard::{KeyCode, PhysicalKey};

const SPEEDS: [f64; 6] = [0.05, 0.1, 0.25, 0.5, 1., 2.];
const NORMAL: usize = 4;

/// The keys, and how far one step goes.
///
/// ```
/// use amper_client::time_controls::TimeControls;
/// let controls = TimeControls { step: 1.0 / 30.0, ..Default::default() };
/// ```
#[derive(Clone, Debug)]
pub struct TimeControls {
    /// Seconds one step advances. Use the length of a simulation tick. 1/60 by default.
    pub step: f64,
    /// Pauses or continues. Space by default.
    pub pause: KeyCode,
    /// Pauses, then advances one step per press. Full stop by default.
    pub advance: KeyCode,
    /// Runs one step a frame until [`Game::moments`](crate::app::Game::moments) changes, then
    /// pauses. Enter by default.
    pub next: KeyCode,
    /// Slows down to 0.05 times. `[` by default.
    pub slower: KeyCode,
    /// Speeds up to 2 times. `]` by default.
    pub faster: KeyCode,
    /// Calls [`Game::restart`](crate::app::Game::restart). Backspace by default.
    pub restart: KeyCode,
}

/// The controls of a running game.
pub(crate) struct Running {
    keys: TimeControls,
    paused: bool,
    /// An index into [`SPEEDS`].
    speed: usize,
    steps: u32,
    /// The count of moments when `next` was pressed.
    seeking: Option<u64>,
    seek: bool,
    restart: bool,
    note: String,
}

impl Default for TimeControls {
    fn default() -> Self {
        Self {
            step: 1. / 60.,
            pause: KeyCode::Space,
            advance: KeyCode::Period,
            next: KeyCode::Enter,
            slower: KeyCode::BracketLeft,
            faster: KeyCode::BracketRight,
            restart: KeyCode::Backspace,
        }
    }
}

impl From<TimeControls> for Running {
    fn from(keys: TimeControls) -> Self {
        Self {
            keys,
            paused: false,
            speed: NORMAL,
            steps: 0,
            seeking: None,
            seek: false,
            restart: false,
            note: String::new(),
        }
    }
}

impl Running {
    /// Whether this key is one of the controls. Holding `advance` or a speed key repeats it.
    pub(crate) fn key(&mut self, key: PhysicalKey, pressed: bool) -> bool {
        let PhysicalKey::Code(key) = key else {
            return false;
        };
        let known = [
            self.keys.pause,
            self.keys.advance,
            self.keys.next,
            self.keys.slower,
            self.keys.faster,
            self.keys.restart,
        ]
        .contains(&key);
        if !known || !pressed {
            return known;
        }
        if key == self.keys.pause {
            self.paused = !self.paused;
            self.seek = false;
        } else if key == self.keys.advance {
            self.steps += u32::from(self.paused);
            self.paused = true;
        } else if key == self.keys.next {
            self.paused = true;
            self.seek = true;
            self.seeking = None;
        } else if key == self.keys.slower {
            self.speed = self.speed.saturating_sub(1);
        } else if key == self.keys.faster {
            self.speed = (self.speed + 1).min(SPEEDS.len() - 1);
        } else if key == self.keys.restart {
            self.restart = true;
        }
        true
    }

    /// Sets the pace of the next frame. True when the game should start again.
    /// `moments` is the game's count so far.
    pub(crate) fn begin(&mut self, clock: &mut Clock, moments: u64) -> bool {
        self.seek &= *self.seeking.get_or_insert(moments) == moments;
        let speed = SPEEDS[self.speed];
        if self.paused && (self.seek || self.steps > 0) {
            self.steps = self.steps.saturating_sub(1);
            clock.step_once(self.keys.step);
        } else {
            clock.set_speed(if self.paused { 0. } else { speed });
        }
        self.note.clear();
        if self.paused {
            self.note.push_str("Paused");
        } else if speed != 1. {
            self.note = format!("{speed}x speed");
        }
        std::mem::take(&mut self.restart)
    }

    pub(crate) fn note(&self) -> &str {
        &self.note
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{Game, PresentCx, SimCx, UiCx},
        headless::Headless,
        ui::KeyStroke,
    };

    #[derive(Default)]
    struct Fight {
        time: f64,
        dt: f32,
        ticks: u64,
        restarts: u32,
    }

    impl Game for Fight {
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            self.dt = cx.time.dt;
            self.time += f64::from(cx.time.dt);
            self.ticks = (self.time * 30. + 0.01) as u64;
        }
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, _: &mut UiCx<'_>) {}
        fn restart(&mut self) {
            self.restarts += 1;
            self.time = 0.;
        }
        fn moments(&self) -> u64 {
            self.ticks / 10
        }
    }

    #[test]
    fn keys_pause_step_slow_and_restart() {
        let mut client = Headless::new(Default::default(), |cx| {
            cx.time_controls(TimeControls {
                step: 1. / 30.,
                ..Default::default()
            });
            Ok(Fight::default())
        })
        .unwrap();
        let press = |client: &mut Headless<Fight>, key| {
            client.key(&KeyStroke::text(key, "", true));
            client.key(&KeyStroke::text(key, "", false));
        };
        client.step(3);
        let full = client.game().dt;
        assert!(full > 0.);

        press(&mut client, KeyCode::Space);
        client.step(3);
        assert_eq!(client.game().dt, 0., "paused");
        press(&mut client, KeyCode::Period);
        client.step(1);
        assert!((client.game().dt - 1. / 30.).abs() < 1e-6);
        client.step(1);
        assert_eq!(client.game().dt, 0., "one step only");

        press(&mut client, KeyCode::Backspace);
        client.step(2);
        assert_eq!((client.game().restarts, client.game().dt), (1, 0.));

        press(&mut client, KeyCode::Enter);
        client.step(40);
        assert_eq!((client.game().ticks, client.game().dt), (10, 0.));

        press(&mut client, KeyCode::Space);
        press(&mut client, KeyCode::BracketLeft);
        client.step(1);
        assert!((client.game().dt - full * 0.5).abs() < 1e-6, "half speed");
    }
}
