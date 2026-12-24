//! Connection changes and individual pad events for native polling and replay.

use super::{Input, PadControl, Vec2, select_pad};
use std::collections::BTreeSet;

/// Identifies a physical pad. When the selected pad disconnects, the lowest connected id
/// takes over.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PadId(
    /// Backend identifier for this pad connection.
    pub u32,
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
/// Which member of a stick or trigger pair produced an event.
pub enum PadSide {
    /// Left stick or trigger.
    Left,
    /// Right stick or trigger.
    Right,
}

/// One physical gamepad event, as the native backend translates it from gilrs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PadEvent {
    /// A pad became available for selection.
    Connected(
        /// Newly connected pad.
        PadId,
    ),
    /// A pad left the available set.
    Disconnected(
        /// Pad whose connection ended.
        PadId,
    ),
    /// A digital button, including trigger buttons. Stick and trigger-axis controls are
    /// ignored here.
    Button {
        /// Controller reporting the change.
        pad: PadId,
        /// Digital control that changed state.
        control: PadControl,
        /// True for a press and false for a release.
        pressed: bool,
    },
    /// Trigger travel from 0 to 1 on a pad that also reports trigger button presses.
    /// Drives only the analog trigger control.
    TriggerPressure {
        /// Controller reporting independent pressure.
        pad: PadId,
        /// Trigger being squeezed or released.
        side: PadSide,
        /// Travel from 0 (released) to 1 (fully pressed).
        value: f32,
    },
    /// Trigger travel from 0 to 1 on a pad that reports triggers only as axes. Also
    /// presses the trigger button above 0.75 and releases it below 0.65.
    Trigger {
        /// Controller reporting axis-only trigger input.
        pad: PadId,
        /// Trigger whose button state is inferred.
        side: PadSide,
        /// Travel from 0 (released) to 1 (fully pressed).
        value: f32,
    },
    /// Stick position with x right and y up, as pads report it.
    Stick {
        /// Controller reporting stick movement.
        pad: PadId,
        /// Stick whose position changed.
        side: PadSide,
        /// Horizontal deflection from −1 (left) to 1 (right).
        x: f32,
        /// Vertical deflection from −1 (down) to 1 (up).
        y: f32,
    },
}

impl PadEvent {
    pub(super) fn pad(self) -> PadId {
        match self {
            Self::Connected(pad)
            | Self::Disconnected(pad)
            | Self::Button { pad, .. }
            | Self::TriggerPressure { pad, .. }
            | Self::Trigger { pad, .. }
            | Self::Stick { pad, .. } => pad,
        }
    }
}

/// Pad selection and control mapping for event-driven pads.
#[derive(Default)]
pub(crate) struct PadMapper {
    /// The selected pad.
    pub(crate) pad: Option<PadId>,
    trigger_buttons: [bool; 2],
}

impl PadMapper {
    /// Apply one event, given the backend's connected pads in id order. Returns true when
    /// the event changed the selected pad.
    pub(crate) fn apply<Pads: Iterator<Item = PadId>>(
        &mut self,
        event: PadEvent,
        mut connected: impl FnMut() -> Pads,
        input: &mut Input,
    ) -> bool {
        // A release belongs to its originating pad even after focus or selection changed.
        let pad = event.pad();
        match event {
            PadEvent::Disconnected(_) => input.blocked_buttons.retain(|(id, _)| *id != pad),
            PadEvent::Button {
                control,
                pressed: false,
                ..
            } => input.blocked_buttons.retain(|b| *b != (pad, control)),
            PadEvent::Trigger { side, value, .. } if value <= 0.65 => {
                let control = match side {
                    PadSide::Left => PadControl::LeftTrigger2,
                    PadSide::Right => PadControl::RightTrigger2,
                };
                input.blocked_buttons.retain(|b| *b != (pad, control));
            }
            _ => (),
        }
        let next = match event {
            PadEvent::Button { control, .. } if control.is_analog() => return false,
            PadEvent::Connected(pad) if self.pad.is_none() => Some(pad),
            PadEvent::Disconnected(pad) if self.pad == Some(pad) => connected().next(),
            PadEvent::Button {
                pad, pressed: true, ..
            } if input.accepting_input() && connected().any(|p| p == pad) => Some(pad),
            _ => self.pad,
        };
        let switched = select_pad(&mut self.pad, next, input);
        if switched {
            self.trigger_buttons = [false; 2];
        }
        if !input.accepting_input() {
            // The action map dropped its holds, so a trigger released meanwhile must
            // press again when it next passes the press threshold.
            self.trigger_buttons = [false; 2];
            return switched;
        }
        if self.pad != Some(event.pad()) {
            return switched;
        }
        match event {
            PadEvent::Button {
                control, pressed, ..
            } => control.feed(input, pad, if pressed { Vec2::X } else { Vec2::ZERO }),
            PadEvent::TriggerPressure { side, value, .. } => {
                side.trigger_axis()
                    .feed(input, pad, Vec2::X * value.clamp(0.0, 1.0));
            }
            PadEvent::Trigger { side, value, .. } => self.axis_trigger(pad, side, value, input),
            PadEvent::Stick { side, x, y, .. } => {
                let stick = match side {
                    PadSide::Left => PadControl::LeftStick,
                    PadSide::Right => PadControl::RightStick,
                };
                stick.feed(input, pad, Vec2::new(x, -y));
            }
            PadEvent::Connected(_) | PadEvent::Disconnected(_) => {}
        }
        switched
    }

    fn axis_trigger(&mut self, pad: PadId, side: PadSide, value: f32, input: &mut Input) {
        let (index, button) = match side {
            PadSide::Left => (0, PadControl::LeftTrigger2),
            PadSide::Right => (1, PadControl::RightTrigger2),
        };
        side.trigger_axis().feed(input, pad, Vec2::X * value);
        let was_held = self.trigger_buttons[index];
        let held = value > if was_held { 0.65 } else { 0.75 };
        if was_held != held {
            self.trigger_buttons[index] = held;
            button.feed(input, pad, if held { Vec2::X } else { Vec2::ZERO });
        }
    }
}

/// Replayed pads, connected as their events report.
#[derive(Default)]
pub(crate) struct ReplayedPads {
    mapper: PadMapper,
    connected: BTreeSet<PadId>,
}

impl ReplayedPads {
    pub(crate) fn apply(&mut self, event: PadEvent, input: &mut Input) {
        match event {
            PadEvent::Connected(pad) => {
                self.connected.insert(pad);
            }
            PadEvent::Disconnected(pad) => {
                self.connected.remove(&pad);
            }
            _ => {}
        }
        let connected = &self.connected;
        self.mapper
            .apply(event, || connected.iter().copied(), input);
    }
}

impl PadSide {
    fn trigger_axis(self) -> PadControl {
        match self {
            Self::Left => PadControl::LeftTriggerAxis,
            Self::Right => PadControl::RightTriggerAxis,
        }
    }
}
