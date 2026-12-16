//! Main-thread SDL controller discovery, mapping and input sampling.

use super::*;
use crate::Vec2;
use sdl2::{
    controller::{Axis, Button, GameController},
    sensor::SensorType::Gyroscope,
};
use std::time::Duration;

#[derive(Default, Debug)]
/// Counts of SDL mapping records processed by one update.
pub struct MappingReport {
    /// New mappings installed by SDL.
    pub added: usize,
    /// Existing mappings replaced by SDL.
    pub updated: usize,
    /// Records skipped because they target another platform.
    pub skipped: usize,
}

/// Standalone main-thread driver. Owns SDL's event pump.
pub struct Controllers {
    pads: BTreeMap<PadId, GameController>,
    edges: Vec<(PadId, PadSnapshot)>,
    frames: BTreeMap<PadId, PadSnapshot>,
    api: sdl2::GameControllerSubsystem,
    events: sdl2::EventPump,
}
impl Controllers {
    /// Initializes SDL, loads bundled mappings and polls connected controllers.
    ///
    /// # Errors
    /// Reports SDL, event pump or mapping initialization failures.
    pub fn new() -> Result<Self, String> {
        let sdl = sdl2::init()?;
        let api = sdl.game_controller()?;
        let events = sdl.event_pump()?;
        let mut this = Self {
            pads: BTreeMap::new(),
            edges: Vec::new(),
            frames: BTreeMap::new(),
            api,
            events,
        };
        this.update_mappings(DATABASE)?;

        this.poll();
        Ok(this)
    }
    /// Validates mapping text, installs matching platform entries and rescans devices.
    ///
    /// # Errors
    /// Reports the offending line. SDL failures may leave earlier entries installed.
    pub fn update_mappings(&mut self, text: &str) -> Result<MappingReport, String> {
        use sdl2::controller::MappingStatus;
        validate_mappings(text).map_err(|i| format!("Invalid SDL mapping on line {i}"))?;
        let mut report = MappingReport::default();
        for (i, line) in text.lines().enumerate() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if let Some(os) = line.split(',').find_map(|v| v.strip_prefix("platform:"))
                && !os.eq_ignore_ascii_case(sdl2::get_platform())
            {
                report.skipped += 1;
                continue;
            }
            match self
                .api
                .add_mapping(line)
                .map_err(|e| format!("Mapping line {} failed: {e}", i + 1))?
            {
                MappingStatus::Added => report.added += 1,
                MappingStatus::Updated => report.updated += 1,
            }
        }
        self.scan();
        Ok(report)
    }
    fn scan(&mut self) {
        for i in 0..self.api.num_joysticks().unwrap_or_default() {
            if let Ok(pad) = self.api.open(i) {
                let id = PadId(pad.instance_id());
                self.pads.entry(id).or_insert_with(|| {
                    if pad.has_sensor(Gyroscope) {
                        let _ = pad.sensor_set_enabled(Gyroscope, true);
                    }
                    pad
                });
            }
        }
    }
    /// Drains the entire SDL event pump, discarding unrelated events, and refreshes snapshots by pad ID.
    pub fn poll(&mut self) -> &BTreeMap<PadId, PadSnapshot> {
        use sdl2::event::Event::*;
        self.edges.clear();
        let mut scan = false;
        for e in self.events.poll_iter() {
            match e {
                ControllerDeviceAdded { .. } => scan = true,
                ControllerButtonDown { which, button, .. }
                | ControllerButtonUp { which, button, .. } => {
                    if let Some(&(i, _)) = BUTTONS.iter().find(|(_, b)| *b == button) {
                        let frame = self.frames.entry(PadId(which)).or_default();
                        frame.buttons[i] = matches!(e, ControllerButtonDown { .. });
                        self.edges.push((PadId(which), *frame));
                    }
                }
                ControllerAxisMotion {
                    which,
                    axis: axis @ (Axis::TriggerLeft | Axis::TriggerRight),
                    value,
                    ..
                } => {
                    let i = usize::from(axis == Axis::TriggerRight);
                    let frame = self.frames.entry(PadId(which)).or_default();
                    frame.triggers[i] = f32::from(value.max(0)) / 32767.;
                    frame.buttons[i + 6] = frame.triggers[i] >= 0.5;
                    self.edges.push((PadId(which), *frame));
                }
                ControllerAxisMotion {
                    which, axis, value, ..
                } => {
                    let frame = self.frames.entry(PadId(which)).or_default();
                    let v = (f32::from(value) / 32767.).max(-1.);
                    match axis {
                        Axis::LeftX => frame.left_stick.x = v,
                        Axis::LeftY => frame.left_stick.y = v,
                        Axis::RightX => frame.right_stick.x = v,
                        Axis::RightY => frame.right_stick.y = v,
                        _ => continue,
                    }
                    self.edges.push((PadId(which), *frame));
                }
                _ => {}
            }
        }
        if scan {
            self.scan()
        }
        // poll_iter pumps devices. A second update here would enqueue the next frame’s events.
        self.pads.retain(|_, p| p.attached());
        self.frames.retain(|id, _| self.pads.contains_key(id));
        for (&id, p) in &self.pads {
            use Axis::*;

            let axis = |a| (f32::from(p.axis(a)) / 32767.).max(-1.);
            let triggers = [axis(TriggerLeft).max(0.), axis(TriggerRight).max(0.)];
            let mut buttons = [false; 17];
            for (idx, b) in BUTTONS {
                buttons[idx] = p.button(b);
            }
            buttons[6] = triggers[0] >= 0.5;
            buttons[7] = triggers[1] >= 0.5;
            self.frames.insert(
                id,
                PadSnapshot {
                    buttons,
                    triggers,
                    left_stick: Vec2::new(axis(LeftX), axis(LeftY)),
                    right_stick: Vec2::new(axis(RightX), axis(RightY)),
                },
            );
        }
        &self.frames
    }
    /// Inspect intermediate samples for join and remap before route drains them.
    pub fn transitions(&self) -> &[(PadId, PadSnapshot)] {
        &self.edges
    }

    /// Deliver every button transition since the last poll, then reconcile held state.
    pub fn route(&mut self, seats: &mut Seats, players: &mut [Input]) {
        for (pad, frame) in self.edges.drain(..) {
            seats.route_transition(players, pad, frame);
        }
        seats.route(players, &self.frames);
    }
    /// Borrows the open SDL controller, or `None` for an unknown ID.
    pub fn device(&self, id: PadId) -> Option<&GameController> {
        self.pads.get(&id)
    }
    /// Chooses prompt labels from an open controller's vendor and name, or `None` if absent.
    pub fn family(&self, id: PadId) -> Option<Family> {
        self.pads
            .get(&id)
            .map(|p| Family::detect(p.vendor_id(), &p.name()))
    }
    /// Angular velocity in radians per second. None for unsupported or disconnected pads.
    pub fn gyro(&self, id: PadId) -> Option<[f32; 3]> {
        let mut v = [0.; 3];
        let pad = self.pads.get(&id)?;
        if !pad.sensor_enabled(Gyroscope) {
            return None;
        }
        pad.sensor_get_data(Gyroscope, &mut v).ok()?;
        Some(v)
    }
    /// Returns separate success flags for body and trigger motors. Zero stops a motor.
    pub fn rumble(
        &mut self,
        id: PadId,
        body: [u16; 2],
        triggers: [u16; 2],
        time: Duration,
    ) -> [bool; 2] {
        let Some(p) = self.pads.get_mut(&id) else {
            return [false; 2];
        };
        let ms = time.as_millis().min(u32::MAX.into()) as u32;
        [
            p.has_rumble() && p.set_rumble(body[0], body[1], ms).is_ok(),
            p.has_rumble_triggers() && p.set_rumble_triggers(triggers[0], triggers[1], ms).is_ok(),
        ]
    }
}
#[test]
fn offline_startup() {
    let mut driver = Controllers::new().unwrap();
    assert_eq!(driver.gyro(PadId(u32::MAX)), None);
    assert_eq!(
        driver.rumble(PadId(u32::MAX), [1; 2], [2; 2], Duration::ZERO),
        [false; 2]
    );
}

const BUTTONS: [(usize, Button); 15] = {
    use Button::*;
    [
        (0, A),
        (1, B),
        (2, X),
        (3, Y),
        (4, LeftShoulder),
        (5, RightShoulder),
        (8, Back),
        (9, Start),
        (10, LeftStick),
        (11, RightStick),
        (12, DPadUp),
        (13, DPadDown),
        (14, DPadLeft),
        (15, DPadRight),
        (16, Guide),
    ]
};

#[test]
fn tap_between_polls() {
    use amper_client_core::{DataPath, FrameTime};
    let mut input = Input::default();
    input.load_actions(&DataPath::from_bytes("tap.json",br#"{"contexts":{"play":{"actions":{"jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]}}}}}"#.as_slice(),0)).unwrap();
    let id = input.action("jump");
    let mut seats = Seats::default();
    let pad = PadId(4);
    seats.assign(0, Some(pad));
    let mut pressed = PadSnapshot::default();
    pressed.buttons[0] = true;
    let mut players = [input];
    let mut frames = BTreeMap::new();
    frames.insert(pad, PadSnapshot::default());
    seats.route(&mut players, &frames);
    for snapshot in [pressed, PadSnapshot::default()] {
        seats.route_transition(&mut players, pad, snapshot);
    }
    seats.route(&mut players, &frames);
    players[0].sample(FrameTime::default());
    assert_eq!(players[0].state().pressed(id), 1);
    assert_eq!(players[0].state().released(id), 1);
}

impl Seats {
    fn route_transition(&mut self, players: &mut [Input], pad: PadId, frame: PadSnapshot) {
        if let Some((&i, _)) = self.assigned.iter().find(|(_, id)| **id == pad)
            && let Some(input) = players.get_mut(i)
        {
            input.set_external_gamepads(true);
            // Events queued before a seat change belong to neither new assignment.
            if self.last.get(&i) != Some(&pad) {
                return;
            }
            input.replay_pad_snapshots(&[Some(frame)]);
        }
    }
}
