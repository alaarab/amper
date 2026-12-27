//! Platform action sets, sampled values and controller prompt artwork.

use crate::{ActionId, MAX_ACTIONS, Vec2, bindings::ActionMap};
use serde::Deserialize;
use std::{path::Path, sync::Arc};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
/// Shape of the value a controller backend supplies for an action.
pub enum ActionKind {
    /// Digital action with a held or released state.
    Button,
    /// Scalar action carried in the x component.
    Axis1,
    /// Two-component action with x right and y down.
    Axis2,
}

/// The highest-priority enabled context and its actions in map order.
#[derive(Clone, Copy)]
pub struct GamepadActionSet<'a> {
    pub(crate) map: &'a ActionMap,
    pub(crate) index: usize,
    pub(crate) name: &'a str,
}

impl<'a> GamepadActionSet<'a> {
    /// Active context name used to select a platform action set.
    pub fn name(self) -> &'a str {
        self.name
    }

    /// Enumerates action IDs, names and expected value shapes for this context in map order.
    pub fn actions(self) -> impl Iterator<Item = (ActionId, &'a str, ActionKind)> {
        self.map.actions_in_context(self.index)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
/// Platform control identity and optional artwork retained with an action sample.
pub struct PlatformGlyph {
    /// The controller control's origin ID as returned by the platform.
    pub origin: u32,
    /// Shared path to the glyph image when artwork is available.
    pub path: Option<Arc<Path>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Prompt for an action's controller binding, borrowed from the input state.
pub enum GamepadGlyph<'a> {
    /// A standardized control name shared by gilrs and the web Gamepad API.
    Generic(
        /// Standardized control name for generic prompt lookup.
        &'a str,
    ),
    /// Prompt provided by the platform action source.
    Platform {
        /// Platform identifier for the physical control.
        origin: u32,
        /// Glyph image location when supplied by the platform.
        path: Option<&'a Path>,
    },
}

#[derive(Default)]
struct GamepadSample {
    axis: Vec2,
    glyph: Option<PlatformGlyph>,
}

/// A fresh snapshot from a platform action source. Omitted actions are neutral.
#[derive(Default)]
pub struct GamepadActionFrame {
    samples: Vec<GamepadSample>,
    pub(crate) controller: Option<u64>,
}

impl GamepadActionFrame {
    /// Buttons use x=1 for held. Axes use the action map's x/right, y/down convention.
    pub fn set(&mut self, action: ActionId, [x, y]: [f32; 2], glyph: Option<PlatformGlyph>) {
        let index = action.0 as usize;
        if index >= MAX_ACTIONS {
            return;
        }
        if index >= self.samples.len() {
            self.samples.resize_with(index + 1, GamepadSample::default);
        }
        self.samples[index] = GamepadSample {
            axis: Vec2::new(x, y).map(|value| {
                if value.is_finite() {
                    value.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            }),
            glyph,
        };
    }

    /// Identifies the controller that owns this snapshot. Changing controllers
    /// releases the previous controller's actions before applying new values.
    pub fn set_controller(&mut self, controller: u64) {
        self.controller = Some(controller);
    }

    pub(crate) fn clear(&mut self) {
        self.samples.clear();
        self.controller = None;
    }

    pub(crate) fn neutralize(&mut self) {
        for sample in &mut self.samples {
            sample.axis = Vec2::ZERO;
        }
    }

    /// A platform action set exposes logical values without physical control
    /// ownership. Treat controls held in its first snapshot as already down: an action
    /// that `carries` takes the held value, and any other waits for it to go neutral.
    pub(crate) fn suppress_held(
        &mut self,
        held: &mut [bool; MAX_ACTIONS],
        context_changed: bool,
        carries: impl Fn(usize) -> bool,
    ) {
        for (index, suppress) in held.iter_mut().enumerate() {
            let gated = context_changed && !carries(index);
            *suppress = (gated || *suppress) && self.axis(index) != Vec2::ZERO;
            if *suppress {
                self.samples[index].axis = Vec2::ZERO;
            }
        }
    }

    pub(crate) fn new_activity(&self, previous: &Self) -> bool {
        self.samples.iter().enumerate().any(|(index, sample)| {
            let old = previous.axis(index);
            sample.axis != Vec2::ZERO
                && (old == Vec2::ZERO || sample.axis.distance_squared(old) > 0.0001)
        })
    }

    pub(crate) fn axis(&self, index: usize) -> Vec2 {
        self.samples
            .get(index)
            .map_or(Vec2::ZERO, |sample| sample.axis)
    }

    pub(crate) fn glyph(&self, action: ActionId) -> Option<GamepadGlyph<'_>> {
        let glyph = self.samples.get(action.0 as usize)?.glyph.as_ref()?;
        Some(GamepadGlyph::Platform {
            origin: glyph.origin,
            path: glyph.path.as_deref(),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{DataPath, FrameTime, Input};
    use winit::keyboard::KeyCode;

    #[test]
    fn intro_intercepts_only_platform_buttons() {
        let mut input = Input::default();
        input.load_actions(&DataPath::from_bytes("pad.json",br#"{"contexts":{"play":{"actions":{"walk":{"kind":"axis2"},"accept":{"kind":"button"}}}}}"#.as_slice(),0)).unwrap();
        let walk = input.action("walk");
        let accept = input.action("accept");
        let poll = |input: &mut Input, button: bool| {
            input.poll_gamepads_with(true, |_, frame| {
                frame.set(walk, [0.75, 0.], None);
                frame.set(accept, [f32::from(button), 0.], None);
                true
            });
            input.sample(FrameTime::default());
            assert_eq!(input.state().axis(walk).x, 0.75);
        };
        input.intercept_gamepad_buttons(true);
        poll(&mut input, false);
        assert!(!input.intercept_gamepad_buttons(true));
        poll(&mut input, true);
        assert!(input.intercept_gamepad_buttons(false));
        poll(&mut input, true);
        assert_eq!(input.state().pressed(accept), 0);
        poll(&mut input, false);
        poll(&mut input, true);
        assert_eq!(input.state().pressed(accept), 1);
    }

    #[test]
    fn changing_platform_action_sets_suppresses_held_values_until_neutral() {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "platform.json",
                br#"{"contexts":{
                    "match":{"actions":{"attack":{"kind":"button"}}},
                    "shop":{"active":false,"priority":1,"actions":{"buy":{"kind":"button"}}}
                }}"#
                .as_slice(),
                0,
            ))
            .unwrap();
        let attack = input.action("attack");
        let buy = input.action("buy");
        let shop = input.context("shop").unwrap();
        let poll = |input: &mut Input, held| {
            input.poll_gamepads_with(true, |set, frame| {
                let (action, ..) = set.unwrap().actions().next().unwrap();
                frame.set(action, [f32::from(held), 0.0], None);
                true
            });
            input.sample(FrameTime::default());
        };
        poll(&mut input, true);
        assert_eq!(input.state().pressed(attack), 1);
        input.set_context(shop, true);
        for _ in 0..2 {
            poll(&mut input, true);
            assert_eq!(input.state().axis(buy), super::Vec2::ZERO);
            assert_eq!(input.state().pressed(buy), 0);
        }
        poll(&mut input, false);
        poll(&mut input, true);
        assert_eq!(input.state().pressed(buy), 1);
        input.set_context(shop, false);
        poll(&mut input, true);
        assert_eq!(input.state().released(buy), 1);
        assert_eq!(input.state().pressed(attack), 0);
    }

    #[test]
    fn a_button_held_through_a_frame_without_an_action_set_is_not_pressed_again() {
        let map = DataPath::from_bytes(
            "platform.json",
            br#"{"contexts":{
                "match":{"actions":{"attack":{"kind":"button"}}},
                "menu":{"active":false,"actions":{"confirm":{"kind":"button"}}}
            }}"#
            .as_slice(),
            0,
        );
        let poll = |input: &mut Input, held| {
            input.poll_gamepads_with(true, |set, frame| {
                let Some(set) = set else {
                    return false;
                };
                let (action, ..) = set.actions().next().unwrap();
                frame.set(action, [f32::from(held), 0.0], None);
                true
            });
            input.sample(FrameTime::default());
        };
        for reload in [false, true] {
            let mut input = Input::default();
            input.load_actions(&map).unwrap();
            let [attack, confirm] = ["attack", "confirm"].map(|name| input.action(name));
            let [game, menu] = ["match", "menu"].map(|name| input.context(name).unwrap());
            poll(&mut input, true);
            assert_eq!(input.state().pressed(attack), 1);
            input.set_context(game, false);
            for _ in 0..2 {
                poll(&mut input, true);
            }
            if reload {
                input.load_actions(&map).unwrap();
                input.set_context(game, false);
            }
            input.set_context(menu, true);
            for _ in 0..2 {
                poll(&mut input, true);
                assert_eq!(input.state().pressed(confirm), 0, "reload {reload}");
                assert!(!input.state().held(confirm));
            }
            poll(&mut input, false);
            poll(&mut input, true);
            assert_eq!(input.state().pressed(confirm), 1);
        }
    }

    #[test]
    fn another_controller_presses_at_once_after_a_frame_without_an_action_set() {
        for (next, pressed) in [(7, 0), (9, 1)] {
            let mut input = Input::default();
            input
                .load_actions(&DataPath::from_bytes(
                    "platform.json",
                    br#"{"contexts":{"match":{"actions":{"attack":{"kind":"button"}}}}}"#
                        .as_slice(),
                    0,
                ))
                .unwrap();
            let attack = input.action("attack");
            let game = input.context("match").unwrap();
            let poll = |input: &mut Input, controller| {
                input.poll_gamepads_with(true, |set, frame| {
                    frame.set_controller(controller);
                    frame.set(attack, [1.0, 0.0], None);
                    set.is_some()
                });
                input.sample(FrameTime::default());
            };
            poll(&mut input, 7);
            input.set_context(game, false);
            poll(&mut input, 7);
            input.set_context(game, true);
            poll(&mut input, next);
            assert_eq!(input.state().pressed(attack), pressed, "controller {next}");
        }
    }

    #[test]
    fn platform_and_keyboard_share_edges_and_suspend_together() {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "mixed.json",
                br#"{"contexts":{"match":{"actions":{"fire":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"Space"}
                ]}}}}}"#
                    .as_slice(),
                0,
            ))
            .unwrap();
        let fire = input.action("fire");
        let source = |_: Option<super::GamepadActionSet<'_>>,
                      frame: &mut super::GamepadActionFrame| {
            frame.set(fire, [1.0, 0.0], None);
            true
        };
        input.queue_key(KeyCode::Space, true);
        input.poll_gamepads_with(true, source);
        input.sample(FrameTime::default());
        assert_eq!(input.state().pressed(fire), 1);

        input.queue_key(KeyCode::Space, false);
        input.poll_gamepads_with(true, source);
        input.sample(FrameTime::default());
        assert!(input.state().held(fire));
        assert_eq!(input.state().released(fire), 0);

        input.set_gameplay_suspended(true);
        input.poll_gamepads_with(true, source);
        input.sample(FrameTime::default());
        assert!(!input.state().held(fire));
        assert_eq!(input.state().released(fire), 1);
        assert_eq!(input.state().pressed(fire), 0);
    }

    #[test]
    fn a_platform_controller_handoff_advances_the_controller_generation() {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "platform.json",
                br#"{"contexts":{"match":{"actions":{"cast":{"kind":"button"}}}}}"#.as_slice(),
                0,
            ))
            .unwrap();
        let cast = input.action("cast");
        let poll = |input: &mut Input, controller: Option<u64>| {
            input.poll_gamepads_with(true, |_, frame| {
                let Some(controller) = controller else {
                    return false;
                };
                frame.set_controller(controller);
                frame.set(cast, [1.0, 0.0], None);
                true
            });
            input.sample(FrameTime::default());
            input.state().controller_generation()
        };
        let first = poll(&mut input, Some(7));
        assert_eq!(poll(&mut input, Some(7)), first);
        // Same poll: the old controller's hold ends and the new one presses.
        let handoff = poll(&mut input, Some(9));
        assert_ne!(handoff, first);
        assert_eq!(input.state().released(cast), 1);
        assert_eq!(input.state().pressed(cast), 1);
        assert_eq!(poll(&mut input, Some(9)), handoff);
        assert_ne!(poll(&mut input, None), handoff);
    }
}
