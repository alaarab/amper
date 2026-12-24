//! Standard pad controls and translation from backend samples to actions.

use super::{Input, Vec2, bindings::ControlKey};
use serde::Deserialize;

mod action_source;
mod events;
mod snapshot;
pub use action_source::{
    ActionKind, GamepadActionFrame, GamepadActionSet, GamepadGlyph, PlatformGlyph,
};
pub(super) use events::ReplayedPads;
pub use events::{PadEvent, PadId, PadSide};
pub use snapshot::PadSnapshot;
pub(super) use snapshot::SnapshotPads;

/// A standardized gamepad control, named as in binding data.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
pub enum PadControl {
    /// Bottom face button, such as Xbox A.
    South,
    /// Right face button, such as Xbox B.
    East,
    /// Left face button, such as Xbox X.
    West,
    /// Top face button, such as Xbox Y.
    North,
    /// Left shoulder button or bumper.
    LeftTrigger,
    /// Right shoulder button or bumper.
    RightTrigger,
    /// Digital press of the lower left trigger.
    LeftTrigger2,
    /// Digital press of the lower right trigger.
    RightTrigger2,
    /// Select or back button.
    Select,
    /// Start or menu button.
    Start,
    /// Click of the left stick.
    LeftThumb,
    /// Click of the right stick.
    RightThumb,
    /// Up direction on the digital pad.
    DPadUp,
    /// Down direction on the digital pad.
    DPadDown,
    /// Left direction on the digital pad.
    DPadLeft,
    /// Right direction on the digital pad.
    DPadRight,
    /// System or guide button where exposed.
    Mode,
    /// Additional C button on extended layouts.
    C,
    /// Additional Z button on extended layouts.
    Z,
    /// Two-axis movement of the left stick.
    LeftStick,
    /// Two-axis movement of the right stick.
    RightStick,
    /// Continuous left trigger travel from 0 to 1.
    LeftTriggerAxis,
    /// Continuous right trigger travel from 0 to 1.
    RightTriggerAxis,
}

impl PadControl {
    fn feed(self, input: &mut Input, pad: PadId, value: Vec2) {
        if !self.is_analog() {
            let source = (pad, self);
            if value == Vec2::ZERO {
                input.blocked_buttons.retain(|button| *button != source);
            } else if input.blocked_buttons.contains(&source) {
                return;
            } else if input.intercept_buttons && input.accepting_input() {
                input.intercepted = true;
                input.blocked_buttons.push(source);
                return;
            }
        }
        input.feed(ControlKey::Pad(self), value);
    }

    fn is_analog(self) -> bool {
        matches!(
            self,
            Self::LeftStick | Self::RightStick | Self::LeftTriggerAxis | Self::RightTriggerAxis
        )
    }
}

/// Changes the physical input source and releases the controls owned by the old pad.
fn select_pad<Id: Copy + Eq>(active: &mut Option<Id>, next: Option<Id>, input: &mut Input) -> bool {
    if *active == next {
        return false;
    }
    if active.is_some() {
        input.release_gamepad();
    }
    *active = next;
    input.controller_changed();
    true
}

#[cfg(not(target_arch = "wasm32"))]
#[path = "gamepad/native.rs"]
mod backend;

#[cfg(target_arch = "wasm32")]
#[path = "gamepad/web.rs"]
mod backend;

pub(super) use backend::Gamepads;
#[cfg(target_arch = "wasm32")]
pub use backend::Gamepads as BrowserPads;
#[cfg(not(target_arch = "wasm32"))]
pub use backend::NativePads;

#[cfg(test)]
mod tests {
    use super::{Input, PadControl, PadEvent, PadId, Vec2};
    use amper_client_core::{DataPath, FrameTime};

    #[test]
    fn intro_intercepts_held_buttons_until_release() {
        let mut input = Input::default();
        assert!(!input.intercept_gamepad_buttons(true));
        PadControl::South.feed(&mut input, PadId(0), Vec2::X);
        assert!(input.intercept_gamepad_buttons(false));
        PadControl::South.feed(&mut input, PadId(0), Vec2::X);
        assert_eq!(input.blocked_buttons, [(PadId(0), PadControl::South)]);
        PadControl::South.feed(&mut input, PadId(0), Vec2::ZERO);
        assert!(input.blocked_buttons.is_empty());
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn two_native_pads_drive_two_players() {
        use super::PadSide;
        use crate::controllers::Seats;
        use std::collections::BTreeMap;

        let [mut a, mut b] = [Input::default(), Input::default()];
        for input in [&mut a, &mut b] {
            input.load_actions(&DataPath::from_bytes("pad.json",br#"{"contexts":{"play":{"actions":{
                "jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]},
                "fire":{"kind":"button","bindings":[{"device":"gamepad","control":"RightTrigger2"}]},
                "move":{"kind":"axis2","bindings":[{"device":"gamepad","control":"LeftStick"}]}}}}}"#.as_slice(),0)).unwrap();
        }
        let (jump, fire, movement) = (a.action("jump"), a.action("fire"), a.action("move"));
        let mut players = [a, b];
        let pads = [PadId(3), PadId(9)];
        let mut frames: BTreeMap<_, _> =
            pads.map(|pad| (pad, super::PadSnapshot::default())).into();
        let mut seats = Seats::default();
        seats.assign(0, Some(pads[0]));
        seats.assign(1, Some(pads[1]));
        seats.route(&mut players, &frames);
        let button = |pad, pressed| PadEvent::Button {
            pad,
            control: PadControl::South,
            pressed,
        };
        // The first player taps between two polls. The second pulls an axis-only trigger.
        for event in [
            button(pads[0], true),
            PadEvent::Trigger {
                pad: pads[1],
                side: PadSide::Right,
                value: 0.9,
            },
            button(pads[0], false),
            PadEvent::Stick {
                pad: pads[1],
                side: PadSide::Left,
                x: 0.,
                y: 1.,
            },
        ] {
            let frame = frames.get_mut(&event.pad()).unwrap();
            assert!(frame.apply(event));
            seats.route_transition(&mut players, event.pad(), *frame);
        }
        seats.route(&mut players, &frames);
        for player in &mut players {
            player.sample(FrameTime::default());
        }
        let [a, b] = players.each_ref().map(Input::state);
        assert_eq!((a.pressed(jump), a.released(jump)), (1, 1));
        assert!(!a.held(fire) && a.axis(movement) == Vec2::ZERO);
        assert_eq!(b.pressed(jump), 0);
        assert!(b.held(fire) && b.axis(movement).y < -0.9);
        assert!(
            !frames
                .get_mut(&pads[0])
                .unwrap()
                .apply(button(pads[0], false))
        );
    }

    #[test]
    fn intro_release_off_focus_and_switch_pad() {
        for switch in [false, true] {
            let mut input = Input::default();
            input.load_actions(&DataPath::from_bytes("pad.json",br#"{"contexts":{"play":{"actions":{"jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]}}}}}"#.as_slice(),0)).unwrap();
            let jump = input.action("jump");
            let press = |pad, pressed| PadEvent::Button {
                pad: PadId(pad),
                control: PadControl::South,
                pressed,
            };
            input.intercept_gamepad_buttons(true);
            input.replay_pad_events(&[
                PadEvent::Connected(PadId(0)),
                PadEvent::Connected(PadId(1)),
                press(0, true),
            ]);
            assert!(input.intercept_gamepad_buttons(false));
            if !switch {
                input.set_focused(false);
                input.replay_pad_events(&[press(0, false)]);
                input.set_focused(true);
            }
            input.replay_pad_events(&[press(u32::from(switch), true)]);
            input.sample(FrameTime::default());
            assert_eq!(input.state().pressed(jump), 1);
            if switch {
                input.replay_pad_events(&[press(0, false)]);
                assert!(input.blocked_buttons.is_empty());
            }
        }
    }

    #[test]
    fn switching_pads_releases_the_old_pad_before_the_new_press() {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "pads.json",
                br#"{"contexts":{"match":{"actions":{
                    "jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]},
                    "cast":{"kind":"button","bindings":[{"device":"gamepad","control":"East"}]}
                }}}}"#
                    .as_slice(),
                0,
            ))
            .unwrap();
        let jump = input.action("jump");
        let cast = input.action("cast");
        let mut active = None;
        assert!(super::select_pad(&mut active, Some(0), &mut input));
        PadControl::South.feed(&mut input, PadId(0), Vec2::X);
        input.sample(FrameTime::default());
        assert!(input.state().held(jump));

        let first = input.state().controller_generation();
        assert_eq!(
            input.tick_latch().consume().state().controller_generation(),
            first
        );

        assert!(super::select_pad(&mut active, Some(1), &mut input));
        PadControl::East.feed(&mut input, PadId(0), Vec2::X);
        assert!(!super::select_pad(&mut active, Some(1), &mut input));
        input.sample(FrameTime::default());
        assert_eq!(input.state().released(jump), 1);
        assert_eq!(input.state().pressed(cast), 1);
        assert_eq!(active, Some(1));
        // The handoff is visible to both consumers, once.
        assert_eq!(input.state().controller_generation(), first.wrapping_add(1));
        let tick = input.tick_latch().consume();
        assert_eq!(tick.state().controller_generation(), first.wrapping_add(1));
        input.sample(FrameTime::default());
        assert_eq!(input.state().controller_generation(), first.wrapping_add(1));
    }

    #[test]
    fn radial_sticks_and_scalar_triggers_use_data_deadzones() {
        let mut input = Input::default();
        input
            .load_actions(&DataPath::from_bytes(
                "pads.json",
                br#"{
                    "deadzones": {
                        "left_stick": {"inner": 0.2, "outer": 0.8},
                        "triggers": {"inner": 0.25, "outer": 0.75}
                    },
                    "contexts": {"match": {"actions": {
                        "move": {"kind":"axis2","bindings":[
                            {"device":"gamepad","control":"LeftStick"}
                        ]},
                        "throttle": {"kind":"axis1","bindings":[
                            {"device":"gamepad","control":"RightTriggerAxis"}
                        ]}
                    }}}
                }"#
                .as_slice(),
                0,
            ))
            .unwrap();
        let movement = input.action("move");
        let throttle = input.action("throttle");
        let diagonal = Vec2::ONE.normalize();
        for (raw, expected) in [(0.19, 0.0), (0.5, 0.5), (0.9, 1.0)] {
            PadControl::LeftStick.feed(&mut input, PadId(0), diagonal * raw);
            PadControl::RightTriggerAxis.feed(&mut input, PadId(0), Vec2::X * raw);
            input.sample(FrameTime::default());
            assert!(
                input
                    .state()
                    .axis(movement)
                    .abs_diff_eq(diagonal * expected, 1e-6)
            );
            assert!(
                input
                    .state()
                    .axis(throttle)
                    .abs_diff_eq(Vec2::X * expected, 1e-6)
            );
        }

        input.release_gamepad();
        input.sample(FrameTime::default());
        assert_eq!(input.state().released(movement), 1);
        assert_eq!(input.state().released(throttle), 1);
    }
}
