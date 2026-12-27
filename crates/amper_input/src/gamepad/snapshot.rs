//! Standard button ordering and snapshot replay for polled controllers.

use super::{Input, PadControl, PadId, Vec2, select_pad};
#[cfg(not(target_arch = "wasm32"))]
use super::{PadEvent, PadSide};

/// The Gamepad API's standard button order.
const BUTTONS: [PadControl; 17] = [
    PadControl::South,
    PadControl::East,
    PadControl::West,
    PadControl::North,
    PadControl::LeftTrigger,
    PadControl::RightTrigger,
    PadControl::LeftTrigger2,
    PadControl::RightTrigger2,
    PadControl::Select,
    PadControl::Start,
    PadControl::LeftThumb,
    PadControl::RightThumb,
    PadControl::DPadUp,
    PadControl::DPadDown,
    PadControl::DPadLeft,
    PadControl::DPadRight,
    PadControl::Mode,
];

/// One standard-mapped pad as a browser's Gamepad API reports it in a poll.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadSnapshot {
    /// Pressed flags in standard order: South, East, West, North, LeftTrigger,
    /// RightTrigger, LeftTrigger2, RightTrigger2, Select, Start, LeftThumb, RightThumb,
    /// DPadUp, DPadDown, DPadLeft, DPadRight, Mode.
    pub buttons: [bool; 17],
    /// Left and right trigger travel from 0 to 1.
    pub triggers: [f32; 2],
    /// Stick positions with x right and y down, as browsers report them.
    pub left_stick: Vec2,
    /// Right stick deflection on each axis from −1 to 1, positive right and down.
    pub right_stick: Vec2,
}

/// Pad selection and control mapping for snapshot-polled pads.
#[derive(Default)]
pub(crate) struct SnapshotPads {
    pub(super) pad: Option<usize>,
    previous: PadSnapshot,
    pad_buttons: Vec<[bool; BUTTONS.len()]>,
}

impl SnapshotPads {
    /// [Self::poll], after the pads in the `replaced` slots left or made room for others.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(super) fn poll_replaced(
        &mut self,
        replaced: &[bool],
        pads: &[Option<PadSnapshot>],
        input: &mut Input,
    ) {
        if replaced.contains(&true) {
            // Only they let go. Without what the others held, that would be pressed again.
            let kept = pads.iter().zip(replaced);
            let kept: Vec<_> = kept
                .map(|(pad, replaced)| pad.filter(|_| !replaced))
                .collect();
            self.poll(&kept, input);
        }
        self.poll(pads, input);
    }

    /// Apply one poll. Slots are browser pad indices; `None` is an empty slot or a pad
    /// without the standard mapping.
    pub(crate) fn poll(&mut self, pads: &[Option<PadSnapshot>], input: &mut Input) {
        input.blocked_buttons.retain(|(pad, button)| {
            pads.get(pad.0 as usize)
                .and_then(Option::as_ref)
                .is_some_and(|sample| {
                    BUTTONS
                        .iter()
                        .position(|control| control == button)
                        .is_some_and(|i| sample.buttons[i])
                })
        });
        self.pad_buttons.resize(pads.len(), [false; BUTTONS.len()]);
        let mut first = None;
        let mut current = None;
        let mut pressed = None;
        for (index, (previous, pad)) in self.pad_buttons.iter_mut().zip(pads).enumerate() {
            let Some(pad) = pad else {
                *previous = [false; BUTTONS.len()];
                continue;
            };
            let pressed_now = pad
                .buttons
                .iter()
                .zip(*previous)
                .any(|(&held, was)| held && !was);
            let candidate = (index, *previous, pad);
            *previous = pad.buttons;
            if input.accepting_input() && pressed_now {
                pressed = Some(candidate);
            }
            if self.pad == Some(index) {
                current = Some(candidate);
            }
            first.get_or_insert(candidate);
        }
        let chosen = pressed.or(current).or(first);
        if select_pad(&mut self.pad, chosen.map(|(index, ..)| index), input) {
            self.previous = PadSnapshot::default();
            if let Some((_, previous, _)) = chosen {
                self.previous.buttons = previous;
            }
        }
        let Some((slot, _, &snapshot)) = chosen else {
            return;
        };
        for (index, control) in BUTTONS.into_iter().enumerate() {
            if snapshot.buttons[index] != self.previous.buttons[index] {
                control.feed(
                    input,
                    PadId(slot as u32),
                    if snapshot.buttons[index] {
                        Vec2::X
                    } else {
                        Vec2::ZERO
                    },
                );
            }
        }
        for (control, current, previous) in [
            (
                PadControl::LeftStick,
                snapshot.left_stick,
                self.previous.left_stick,
            ),
            (
                PadControl::RightStick,
                snapshot.right_stick,
                self.previous.right_stick,
            ),
            (
                PadControl::LeftTriggerAxis,
                Vec2::X * snapshot.triggers[0],
                Vec2::X * self.previous.triggers[0],
            ),
            (
                PadControl::RightTriggerAxis,
                Vec2::X * snapshot.triggers[1],
                Vec2::X * self.previous.triggers[1],
            ),
        ] {
            if current != previous {
                control.feed(input, PadId(slot as u32), current);
            }
        }
        self.previous = snapshot;
    }
}

impl PadSnapshot {
    /// Takes over one event of this pad. Returns whether it changed the snapshot.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn apply(&mut self, event: PadEvent) -> bool {
        let before = *self;
        let index = |side| usize::from(side == PadSide::Right);
        match event {
            PadEvent::Button {
                control, pressed, ..
            } => {
                if let Some(i) = BUTTONS.iter().position(|button| *button == control) {
                    self.buttons[i] = pressed;
                }
            }
            PadEvent::TriggerPressure { side, value, .. } => {
                self.triggers[index(side)] = value.clamp(0.0, 1.0);
            }
            PadEvent::Trigger { side, value, .. } => {
                let button = &mut self.buttons[6 + index(side)];
                *button = value > if *button { 0.65 } else { 0.75 };
                self.triggers[index(side)] = value.clamp(0.0, 1.0);
            }
            PadEvent::Stick { side, x, y, .. } => {
                *match side {
                    PadSide::Left => &mut self.left_stick,
                    PadSide::Right => &mut self.right_stick,
                } = Vec2::new(x, -y);
            }
            PadEvent::Connected(_) | PadEvent::Disconnected(_) => *self = Self::default(),
        }
        *self != before
    }

    /// Fresh physical presses in standard order, useful for join and remapping.
    pub fn pressed_since(&self, previous: &Self) -> impl Iterator<Item = PadControl> {
        BUTTONS
            .into_iter()
            .enumerate()
            .filter_map(move |(i, button)| {
                (self.buttons[i] && !previous.buttons[i]).then_some(button)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client_core::{DataPath, FrameTime};

    #[test]
    fn a_pad_that_leaves_or_is_replaced_does_not_press_what_another_one_holds() {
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
        let [jump, cast] = ["jump", "cast"].map(|name| input.action(name));
        let holds = |button: usize| {
            let mut pad = PadSnapshot::default();
            pad.buttons[button] = true;
            Some(pad)
        };
        let (idle, south, east) = (Some(PadSnapshot::default()), holds(0), holds(1));
        // The slot of the selected pad is empty, or another pad is in it.
        for slot in [None, idle] {
            let mut pads = SnapshotPads::default();
            let mut poll =
                |input: &mut Input, replaced: [bool; 2], slots: [Option<PadSnapshot>; 2]| {
                    pads.poll_replaced(&replaced, &slots, input);
                    input.sample(FrameTime::default());
                    [jump, cast].map(|action| {
                        let edges = input.state().get(action).edges;
                        (edges.pressed, edges.released)
                    })
                };
            poll(&mut input, [false; 2], [idle; 2]);
            assert_eq!(
                poll(&mut input, [false; 2], [south, idle]),
                [(1, 0), (0, 0)]
            );
            assert_eq!(
                poll(&mut input, [false; 2], [south, east]),
                [(0, 1), (1, 0)]
            );
            assert_eq!(
                poll(&mut input, [false, true], [south, slot]),
                [(0, 0), (0, 1)]
            );
            assert_eq!(poll(&mut input, [false; 2], [idle, slot]), [(0, 0); 2]);
            assert_eq!(
                poll(&mut input, [false; 2], [south, slot]),
                [(1, 0), (0, 0)]
            );
            poll(&mut input, [true; 2], [None; 2]);
        }
    }

    #[test]
    fn a_pad_in_the_slot_of_an_unselected_one_presses_what_it_holds() {
        let mut input = Input::default();
        let mut pads = SnapshotPads::default();
        let (idle, mut south) = (Some(PadSnapshot::default()), PadSnapshot::default());
        south.buttons[0] = true;
        pads.poll_replaced(&[true; 2], &[Some(south), idle], &mut input);
        let mut east = PadSnapshot::default();
        east.buttons[1] = true;
        pads.poll_replaced(&[false; 2], &[Some(south), Some(east)], &mut input);
        assert_eq!(pads.pad, Some(1));
        pads.poll_replaced(&[false; 2], &[Some(south), Some(east)], &mut input);
        assert_eq!(pads.pad, Some(1));
        pads.poll_replaced(&[true, false], &[Some(south), Some(east)], &mut input);
        assert_eq!(pads.pad, Some(0), "its first press is lost");
    }
}
