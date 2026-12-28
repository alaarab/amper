use super::{PadControl, PadEvent, PadId, PadSide, PadSnapshot, events::PadMapper};
use crate::{
    Input,
    controllers::{Family, Seats},
};
use gilrs::{
    Axis, Button, EventType, Filter, GamepadId, Gilrs, GilrsBuilder,
    ev::filter::axis_dpad_to_button,
    ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks},
};
use std::{collections::BTreeMap, time::Duration};

/// Opens the system's pads. Keeps gilrs' SDL mapping and D-pad conversion, and leaves the raw
/// stick and trigger values to our data-driven deadzones, as for browser pads.
fn open() -> Result<Gilrs, String> {
    GilrsBuilder::new()
        .add_included_mappings(false)
        .add_mappings(crate::controllers::DATABASE)
        .with_default_filters(false)
        .set_update_state(false)
        .build()
        .map_err(|error| error.to_string())
}

/// The next event of any pad that a binding can use.
fn next_event(backend: &mut Gilrs) -> Option<PadEvent> {
    while let Some(event) = backend
        .next_event()
        .filter_ev(&axis_dpad_to_button, backend)
    {
        backend.update(&event);
        if let Some(event) = translate(backend, event.id, event.event) {
            return Some(event);
        }
    }
    None
}

pub(crate) struct Gamepads {
    backend: Gilrs,
    mapper: PadMapper,
    effect: Option<Effect>,
}

impl Gamepads {
    pub(crate) fn new() -> Option<Self> {
        let backend = open().ok()?;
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
        while let Some(event) = next_event(&mut self.backend) {
            let backend = &self.backend;
            let connected = || backend.gamepads().map(|(id, _)| pad_id(id));
            if self.mapper.apply(event, connected, input) {
                self.stop_rumble();
            }
        }
    }

    pub(crate) fn rumble(&mut self, strong: u16, weak: u16, duration: Duration) -> bool {
        self.mapper.pad.is_some_and(|pad| {
            rumble(
                &mut self.backend,
                &mut self.effect,
                pad,
                [strong, weak],
                duration,
            )
        })
    }

    fn stop_rumble(&mut self) {
        stop(&mut self.effect);
    }
}

fn translate(backend: &Gilrs, id: GamepadId, event: EventType) -> Option<PadEvent> {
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
            let gamepad = backend.gamepad(id);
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

/// Replaces the pad's running `effect`. The motors are strong, then weak.
fn rumble(
    backend: &mut Gilrs,
    effect: &mut Option<Effect>,
    pad: PadId,
    [strong, weak]: [u16; 2],
    duration: Duration,
) -> bool {
    let Some((pad, _)) = backend.gamepads().find(|(id, _)| pad_id(*id) == pad) else {
        return false;
    };
    if !backend.gamepad(pad).is_ff_supported() {
        return false;
    }
    stop(effect);
    if duration.is_zero() || (strong == 0 && weak == 0) {
        return true;
    }
    let millis = duration.as_millis().clamp(1, u128::from(u32::MAX - 1000)) as u32;
    let time = Ticks::from_ms(millis);
    let scheduling = Replay {
        play_for: time,
        ..Replay::default()
    };
    let next = EffectBuilder::new()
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
        .finish(backend);
    if let Ok(next) = next
        && next.play().is_ok()
    {
        *effect = Some(next);
        return true;
    }
    false
}

fn stop(effect: &mut Option<Effect>) {
    if let Some(effect) = effect.take() {
        let _ = effect.stop();
    }
}

/// Every connected native pad on its own, for local players with a [`Seats`] table.
/// It reads the same devices with the same mappings as single-player input.
pub struct NativePads {
    backend: Gilrs,
    frames: BTreeMap<PadId, PadSnapshot>,
    changes: Changes,
    effects: BTreeMap<PadId, Option<Effect>>,
}

impl NativePads {
    /// Opens the system's pads.
    ///
    /// # Errors
    /// Reports a system without gamepad support.
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            backend: open()?,
            frames: BTreeMap::new(),
            changes: Changes::default(),
            effects: BTreeMap::new(),
        })
    }

    /// Reads what happened since the last call. Call once per frame, also while unfocused.
    /// The result has one snapshot for each connected pad.
    pub fn poll(&mut self) -> &BTreeMap<PadId, PadSnapshot> {
        self.changes.edges.clear();
        while let Some(event) = next_event(&mut self.backend) {
            if let PadEvent::Disconnected(pad) = event {
                self.effects.remove(&pad);
            }
            self.changes.apply(&mut self.frames, event);
        }
        // Pads that were there before the first poll report no connection.
        for (id, _) in self.backend.gamepads() {
            self.frames.entry(pad_id(id)).or_default();
        }
        let backend = &self.backend;
        self.frames
            .retain(|pad, _| backend.gamepads().any(|(id, _)| pad_id(id) == *pad));
        &self.frames
    }

    /// Each change since the last poll in order, for join and capture presses shorter than a
    /// frame. [`Self::route`] drains them.
    pub fn transitions(&self) -> &[(PadId, PadSnapshot)] {
        &self.changes.edges
    }

    /// Gives every seated player the changes of their pad and then its held state.
    pub fn route(&mut self, seats: &mut Seats, players: &mut [Input]) {
        self.changes.route(seats, players, &self.frames);
    }

    /// Prompt labels for a connected pad.
    pub fn family(&self, id: PadId) -> Option<Family> {
        family(&self.backend, id)
    }

    /// Runs the strong and weak motors of one pad. Zero magnitudes or time stop them.
    /// `false` means the pad is gone or cannot rumble.
    pub fn rumble(&mut self, id: PadId, [strong, weak]: [u16; 2], duration: Duration) -> bool {
        if !self.frames.contains_key(&id) {
            return false;
        }
        let effect = self.effects.entry(id).or_default();
        rumble(&mut self.backend, effect, id, [strong, weak], duration)
    }
}

#[derive(Default)]
struct Changes {
    edges: Vec<(PadId, PadSnapshot)>,
    disconnected: Vec<PadId>,
}

impl Changes {
    fn apply(&mut self, frames: &mut BTreeMap<PadId, PadSnapshot>, event: PadEvent) {
        let pad = event.pad();
        if let PadEvent::Disconnected(_) = event {
            frames.remove(&pad);
            self.edges.retain(|(id, _)| *id != pad);
            // Polling can continue in a menu without routing. One disconnect
            // already releases the old seat even if the same ID returns repeatedly.
            if !self.disconnected.contains(&pad) {
                self.disconnected.push(pad);
            }
        } else if frames.entry(pad).or_default().apply(event) {
            self.edges.push((pad, frames[&pad]));
        }
    }

    fn route(
        &mut self,
        seats: &mut Seats,
        players: &mut [Input],
        frames: &BTreeMap<PadId, PadSnapshot>,
    ) {
        // The backend can reuse a disconnected ID before this poll finishes.
        for pad in self.disconnected.drain(..) {
            seats.disconnect(players, pad);
        }
        for (pad, frame) in self.edges.drain(..) {
            seats.route_transition(players, pad, frame);
        }
        seats.route(players, frames);
    }
}

fn family(backend: &Gilrs, id: PadId) -> Option<Family> {
    let (_, pad) = backend.gamepads().find(|(pad, _)| pad_id(*pad) == id)?;
    Some(Family::detect(pad.vendor_id(), pad.name()))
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
    pub fn controller_family(&self) -> Option<Family> {
        let pads = self.gamepads.as_ref()?;
        family(&pads.backend, pads.mapper.pad?)
    }
}

#[test]
fn reconnects_between_routes_do_not_accumulate_disconnects() {
    let mut changes = Changes::default();
    let mut frames = BTreeMap::new();
    let mut seats = Seats::default();
    let mut players = [Input::default()];
    let pad = PadId(7);
    changes.apply(&mut frames, PadEvent::Connected(pad));
    seats.assign(0, Some(pad));
    changes.route(&mut seats, &mut players, &frames);

    // A menu can poll controllers for a long time before routing players again.
    for _ in 0..1000 {
        changes.apply(&mut frames, PadEvent::Disconnected(pad));
        changes.apply(&mut frames, PadEvent::Connected(pad));
    }
    assert_eq!(changes.disconnected.len(), 1);
    changes.route(&mut seats, &mut players, &frames);
    assert_eq!(seats.pad(0), None);
}

#[test]
fn reconnect_in_one_poll_releases_the_old_seat() {
    use amper_client_core::{DataPath, FrameTime};
    let mut players = [Input::default()];
    let actions = br#"{"contexts":{"play":{"actions":{
        "jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]}
    }}}}"#;
    players[0]
        .load_actions(&DataPath::from_bytes("pad.json", actions.as_slice(), 0))
        .unwrap();
    let jump = players[0].action("jump");
    let mut changes = Changes::default();
    let mut frames = BTreeMap::new();
    let mut seats = Seats::default();
    let pad = PadId(7);
    let button = |pressed| PadEvent::Button {
        pad,
        control: PadControl::South,
        pressed,
    };
    seats.assign(0, Some(pad));
    changes.apply(&mut frames, button(true));
    changes.route(&mut seats, &mut players, &frames);
    players[0].sample(FrameTime::default());
    assert!(players[0].state().held(jump));

    for event in [
        button(false),
        button(true),
        PadEvent::Disconnected(pad),
        PadEvent::Connected(pad),
        button(true),
    ] {
        changes.apply(&mut frames, event);
    }
    assert_eq!(changes.edges, [(pad, frames[&pad])]);
    changes.route(&mut seats, &mut players, &frames);
    players[0].sample(FrameTime::default());
    assert_eq!(seats.pad(0), None);
    let state = players[0].state();
    assert!(!state.held(jump));
    assert_eq!((state.pressed(jump), state.released(jump)), (0, 1));
}
