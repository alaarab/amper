use super::{PadControl, PadEvent, PadId, PadSide, events::PadMapper};
use crate::Input;
use gilrs::{
    Axis, Button, EventType, Filter, GamepadId, Gilrs, GilrsBuilder,
    ev::filter::axis_dpad_to_button,
    ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks},
};
use std::time::Duration;

pub(crate) struct Gamepads {
    backend: Gilrs,
    mapper: PadMapper,
    effect: Option<Effect>,
}

impl Gamepads {
    pub(crate) fn new() -> Option<Self> {
        // Keep gilrs' SDL mapping and D-pad conversion. Apply our data-driven deadzones
        // uniformly to the raw stick and trigger values from native and browser pads.
        let backend = GilrsBuilder::new()
            .add_included_mappings(false)
            .add_mappings(crate::controllers::DATABASE)
            .with_default_filters(false)
            .set_update_state(false)
            .build()
            .ok()?;
        let mut mapper = PadMapper::default();
        mapper.pad = backend.gamepads().next().map(|(id, _)| pad_id(id));
        Some(Self {
            backend,
            mapper,
            effect: None,
        })
    }

    pub(crate) fn poll(&mut self, input: &mut Input) {
        if !input.accepting_input() {
            self.stop_rumble();
        }
        while let Some(event) = self
            .backend
            .next_event()
            .filter_ev(&axis_dpad_to_button, &mut self.backend)
        {
            self.backend.update(&event);
            let Some(event) = self.translate(event.id, event.event) else {
                continue;
            };
            let backend = &self.backend;
            let connected = || backend.gamepads().map(|(id, _)| pad_id(id));
            if self.mapper.apply(event, connected, input) {
                self.stop_rumble();
            }
        }
    }

    fn translate(&self, id: GamepadId, event: EventType) -> Option<PadEvent> {
        let pad = pad_id(id);
        Some(match event {
            EventType::Connected => PadEvent::Connected(pad),
            EventType::Disconnected => PadEvent::Disconnected(pad),
            EventType::ButtonPressed(button, _) | EventType::ButtonReleased(button, _) => {
                PadEvent::Button {
                    pad,
                    control: map_button(button)?,
                    pressed: matches!(event, EventType::ButtonPressed(..)),
                }
            }
            EventType::ButtonChanged(button, value, _) => PadEvent::TriggerPressure {
                pad,
                side: match map_button(button)? {
                    PadControl::LeftTrigger2 => PadSide::Left,
                    PadControl::RightTrigger2 => PadSide::Right,
                    _ => return None,
                },
                value,
            },
            EventType::AxisChanged(axis, value, _) => {
                let gamepad = self.backend.gamepad(id);
                let stick = |side, x, y| PadEvent::Stick {
                    pad,
                    side,
                    x: gamepad.value(x),
                    y: gamepad.value(y),
                };
                // Gilrs' Z axes report [-1, 1]. SDL-mapped trigger buttons report [0, 1].
                let trigger = |side| PadEvent::Trigger {
                    pad,
                    side,
                    value: (value + 1.0) * 0.5,
                };
                match axis {
                    Axis::LeftStickX | Axis::LeftStickY => {
                        stick(PadSide::Left, Axis::LeftStickX, Axis::LeftStickY)
                    }
                    Axis::RightStickX | Axis::RightStickY => {
                        stick(PadSide::Right, Axis::RightStickX, Axis::RightStickY)
                    }
                    Axis::LeftZ if gamepad.button_code(Button::LeftTrigger2).is_none() => {
                        trigger(PadSide::Left)
                    }
                    Axis::RightZ if gamepad.button_code(Button::RightTrigger2).is_none() => {
                        trigger(PadSide::Right)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }

    pub(crate) fn rumble(&mut self, strong: u16, weak: u16, duration: Duration) -> bool {
        let Some((pad, _)) = self
            .backend
            .gamepads()
            .find(|(id, _)| Some(pad_id(*id)) == self.mapper.pad)
        else {
            return false;
        };
        if !self.backend.gamepad(pad).is_ff_supported() {
            return false;
        }
        self.stop_rumble();
        if duration.is_zero() || (strong == 0 && weak == 0) {
            return true;
        }
        let millis = duration.as_millis().clamp(1, u128::from(u32::MAX - 1000)) as u32;
        let time = Ticks::from_ms(millis);
        let scheduling = Replay {
            play_for: time,
            ..Replay::default()
        };
        let effect = EffectBuilder::new()
            .add_effect(BaseEffect {
                kind: BaseEffectType::Strong { magnitude: strong },
                scheduling,
                ..BaseEffect::default()
            })
            .add_effect(BaseEffect {
                kind: BaseEffectType::Weak { magnitude: weak },
                scheduling,
                ..BaseEffect::default()
            })
            .gamepads(&[pad])
            .repeat(Repeat::For(time))
            .finish(&mut self.backend);
        if let Ok(effect) = effect
            && effect.play().is_ok()
        {
            self.effect = Some(effect);
            return true;
        }
        false
    }

    fn stop_rumble(&mut self) {
        if let Some(effect) = self.effect.take() {
            let _ = effect.stop();
        }
    }
}

fn pad_id(id: GamepadId) -> PadId {
    PadId(usize::from(id) as u32)
}

fn map_button(button: Button) -> Option<PadControl> {
    Some(match button {
        Button::South => PadControl::South,
        Button::East => PadControl::East,
        Button::West => PadControl::West,
        Button::North => PadControl::North,
        Button::LeftTrigger => PadControl::LeftTrigger,
        Button::RightTrigger => PadControl::RightTrigger,
        Button::LeftTrigger2 => PadControl::LeftTrigger2,
        Button::RightTrigger2 => PadControl::RightTrigger2,
        Button::Select => PadControl::Select,
        Button::Start => PadControl::Start,
        Button::LeftThumb => PadControl::LeftThumb,
        Button::RightThumb => PadControl::RightThumb,
        Button::DPadUp => PadControl::DPadUp,
        Button::DPadDown => PadControl::DPadDown,
        Button::DPadLeft => PadControl::DPadLeft,
        Button::DPadRight => PadControl::DPadRight,
        Button::Mode => PadControl::Mode,
        Button::C => PadControl::C,
        Button::Z => PadControl::Z,
        Button::Unknown => return None,
    })
}

impl Input {
    /// Family of the active gilrs controller for physical button prompts.
    pub fn controller_family(&self) -> Option<crate::controllers::Family> {
        let pads = self.gamepads.as_ref()?;
        let active = pads.mapper.pad?;
        let (_, pad) = pads
            .backend
            .gamepads()
            .find(|(id, _)| pad_id(*id) == active)?;
        Some(crate::controllers::Family::detect(
            pad.vendor_id(),
            pad.name(),
        ))
    }
}
