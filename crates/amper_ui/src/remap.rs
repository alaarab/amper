//! A modal controls screen. Keep one Profiles value in the game's settings store.
use crate::{Kind, ScreenId, Ui};
use amper_client_core::{DataPath, Error};
use amper_input::{
    ActionId, Binding, BindingSettings, BindingWarning, Conflict, DeviceClass, Input, PadControl,
    keyboard::KeyCode,
};
use amper_input::{PadSnapshot, controllers::Family};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Default, Serialize, Deserialize)]
pub struct Profiles(BTreeMap<u32, BindingSettings>);
impl Profiles {
    pub fn save(&mut self, player: u32, input: &Input) -> Result<(), Error> {
        input.save_settings(|s| {
            self.0.insert(player, s.clone());
            Ok(())
        })
    }
    pub fn restore(&self, player: u32, input: &mut Input) -> Result<Vec<BindingWarning>, Error> {
        input.reset_defaults();
        input.load_settings(|| Ok(self.0.get(&player).cloned()))
    }
}

pub struct Remap {
    player: u32,
    actions: Vec<(ActionId, String)>,
    index: usize,
    slot: u8,
    listening: bool,
    status: String,
    pub family: Option<Family>,
    before: Option<BindingSettings>,
    saved_before: Option<Option<BindingSettings>>,
    direction: usize,
}
impl Remap {
    /// Names are display labels. Supply at least one action.
    pub fn new(player: u32, actions: Vec<(ActionId, String)>) -> Option<Self> {
        (!actions.is_empty()).then_some(Self {
            player,
            actions,
            index: 0,
            slot: 0,
            listening: false,
            status: String::new(),
            family: None,
            before: None,
            saved_before: None,
            direction: 0,
        })
    }
    pub fn load(&mut self, ui: &mut Ui, input: &Input) -> Result<ScreenId, Error> {
        self.saved_before = None;
        input.save_settings(|s| {
            self.before = Some(s.clone());
            Ok(())
        })?;
        self.refresh(ui, input);
        ui.load_screen(&DataPath::from_bytes(
            "remap.json",
            include_bytes!("remap.json").as_slice(),
            0,
        ))
    }
    pub fn refresh(&self, ui: &mut Ui, input: &Input) {
        let (id, label) = &self.actions[self.index];
        let current = input.bindings(*id).and_then(|s| s.get(self.slot as usize));
        let prompt = current.map_or_else(
            || "Add a binding".to_string(),
            |b| {
                let (name, suffix) = b.control.split_once(':').unwrap_or((&b.control, ""));
                let family = self
                    .family
                    .or_else(|| input.controller_family())
                    .unwrap_or(Family::Generic);
                let key = if b.device == DeviceClass::Gamepad {
                    PadControl::deserialize(serde::de::value::StrDeserializer::<
                        serde::de::value::Error,
                    >::new(name))
                    .map_or(name, |p| family.glyph(p))
                } else {
                    name.strip_prefix("Key").unwrap_or(name)
                };
                format!("{key}  {suffix}")
            },
        );
        let status = if !self.status.is_empty() {
            &self.status
        } else if self.listening {
            "Press or move a control. Back cancels."
        } else {
            &prompt
        };
        for (name, value) in [
            (
                "controls.heading",
                format!(
                    "Player {}   /   Controls   {} of {}",
                    self.player,
                    self.index + 1,
                    self.actions.len()
                ),
            ),
            (
                "controls.action",
                format!(
                    "{label}   ·   Slot {}   {}",
                    usize::from(self.slot) + 1,
                    ["", "+X", "−X", "+Y", "−Y"][self.direction]
                ),
            ),
            ("controls.status", status.to_owned()),
        ] {
            let slot = ui.model().declare(name, Kind::Text);
            ui.model().set_text(slot, &value);
        }
    }
    pub fn listening(&self) -> bool {
        self.listening
    }
    /// Feed Ui::action_name. True asks the caller to persist profiles and pop the screen.
    pub fn activate(
        &mut self,
        name: &str,
        input: &mut Input,
        profiles: &mut Profiles,
    ) -> Result<bool, Error> {
        let id = self.actions[self.index].0;
        let len = input.bindings(id).map_or(0, <[Binding]>::len);
        self.status.clear();
        if self.listening {
            if matches!(name, "controls.back" | "controls.change") {
                self.listening = false
            }
            return Ok(false);
        }
        if !matches!(name, "controls.change" | "controls.direction") {
            self.direction = 0;
        }
        match name {
            "controls.direction" => {
                let count = match input.action_kind(id) {
                    Some(amper_input::ActionKind::Axis2) => 5,
                    Some(amper_input::ActionKind::Axis1) => 3,
                    _ => {
                        self.status = "Button actions have no axis.".into();
                        1
                    }
                };
                self.direction = (self.direction + 1) % count;
            }
            "controls.back" => {
                if let Some(saved) = self.saved_before.take() {
                    if let Some(profile) = saved {
                        profiles.0.insert(self.player, profile);
                    } else {
                        profiles.0.remove(&self.player);
                    }
                }
                if let Some(previous) = self.before.clone() {
                    input.load_settings(|| Ok(Some(previous)))?;
                }
                return Ok(true);
            }
            "controls.change" => self.listening = true,
            "controls.previous" => {
                self.index = (self.index + self.actions.len() - 1) % self.actions.len();
                self.slot = 0
            }
            "controls.next" => {
                self.index = (self.index + 1) % self.actions.len();
                self.slot = 0
            }
            "controls.slot" => {
                self.slot = if usize::from(self.slot) < len {
                    self.slot.saturating_add(1)
                } else {
                    0
                }
            }
            "controls.clear" if usize::from(self.slot) < len => {
                if let Err(e) = input.unbind(id, self.slot) {
                    self.status = e.to_string()
                }
            }
            "controls.reset" => {
                input.reset_defaults();
                self.slot = 0
            }
            "controls.done" => {
                self.saved_before
                    .get_or_insert_with(|| profiles.0.get(&self.player).cloned());
                profiles.save(self.player, input)?;
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }
    pub fn key(&mut self, key: KeyCode, input: &mut Input) {
        if key == KeyCode::Escape {
            self.listening = false;
            self.status.clear();
            return;
        }
        self.capture(
            Binding {
                device: DeviceClass::KeyboardMouse,
                control: format!("{key:?}"),
            },
            input,
        );
    }
    /// Feed one assigned controller. A crossing, not a held axis, starts capture.
    pub fn snapshot(&mut self, now: &PadSnapshot, previous: &PadSnapshot, input: &mut Input) {
        if !self.listening {
            return;
        }
        for (a, b, control) in [
            (
                now.left_stick.length(),
                previous.left_stick.length(),
                PadControl::LeftStick,
            ),
            (
                now.right_stick.length(),
                previous.right_stick.length(),
                PadControl::RightStick,
            ),
            (
                now.triggers[0],
                previous.triggers[0],
                PadControl::LeftTriggerAxis,
            ),
            (
                now.triggers[1],
                previous.triggers[1],
                PadControl::RightTriggerAxis,
            ),
        ] {
            if a >= 0.5 && b < 0.5 {
                self.pad(control, input);
                return;
            }
        }
        let digital = matches!(
            input.action_kind(self.actions[self.index].0),
            Some(amper_input::ActionKind::Button)
        );
        if let Some(button) = now.pressed_since(previous).find(|button| {
            digital || !matches!(button, PadControl::LeftTrigger2 | PadControl::RightTrigger2)
        }) {
            self.pad(button, input)
        }
    }
    pub fn cancel_capture(&mut self) {
        self.listening = false;
        self.status.clear();
        self.direction = 0;
    }
    pub fn pad(&mut self, button: PadControl, input: &mut Input) {
        let digital = matches!(
            input.action_kind(self.actions[self.index].0),
            Some(amper_input::ActionKind::Button)
        );
        let button = match button {
            PadControl::LeftTrigger2 if !digital => PadControl::LeftTriggerAxis,
            PadControl::RightTrigger2 if !digital => PadControl::RightTriggerAxis,
            PadControl::LeftTriggerAxis if digital => PadControl::LeftTrigger2,
            PadControl::RightTriggerAxis if digital => PadControl::RightTrigger2,
            other => other,
        };
        self.capture(
            Binding {
                device: DeviceClass::Gamepad,
                control: format!("{button:?}"),
            },
            input,
        );
    }
    /// Forward only fresh presses after activation. Also accepts mouse and chord bindings.
    pub fn capture(&mut self, mut binding: Binding, input: &mut Input) {
        if !self.listening {
            return;
        }
        let id = self.actions[self.index].0;
        let scalar = !matches!(binding.control.as_str(), "LeftStick" | "RightStick");
        if scalar && self.direction != 0 && !binding.control.contains(':') {
            binding
                .control
                .push_str(["", ":+x", ":-x", ":+y", ":-y"][self.direction]);
        }
        if scalar
            && !binding.control.contains(':')
            && let Some(old) = input.bindings(id).and_then(|v| v.get(self.slot as usize))
            && let Some((_, suffix)) = old.control.split_once(':')
        {
            binding.control.push(':');
            binding.control.push_str(suffix);
        }
        match input.rebind(id, self.slot, binding) {
            Ok(()) => {
                self.listening = false;
                self.direction = 0;
                self.status.clear()
            }
            Err(Conflict::AlreadyBound(other)) => {
                let label = self
                    .actions
                    .iter()
                    .find(|(a, _)| *a == other)
                    .map_or("another action", |(_, label)| label);
                self.status = format!("Used by {label}. Try another input.");
            }
            Err(_) => self.status = "Invalid binding. Try another input.".into(),
        }
    }
}

#[test]
fn modal_round_trip() {
    let mut input = Input::default();
    input.load_actions(&DataPath::from_bytes("keys.json",br#"{"contexts":{"play":{"actions":{"jump":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Space"}]},"run":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyR"}]}}}}}"#.as_slice(),0)).unwrap();
    let id = input.action("jump");
    let mut panel = Remap::new(
        1,
        vec![(id, "Jump".into()), (input.action("run"), "Run".into())],
    )
    .unwrap();
    let mut profiles = Profiles::default();
    let mut ui = Ui::default();
    let screen = panel.load(&mut ui, &input).unwrap();
    ui.push(screen);
    ui.layout([1280, 720]);
    for name in [
        "panel", "heading", "action", "status", "change", "next", "slot", "clear", "reset", "done",
    ] {
        let rect = ui.node_rect(ui.node(screen, name).unwrap()).unwrap();
        assert!(rect.size.x > 0.);
    }
    panel
        .activate("controls.change", &mut input, &mut profiles)
        .unwrap();
    panel.key(KeyCode::KeyR, &mut input);
    assert!(panel.listening() && panel.status.contains("Run"));
    panel.key(KeyCode::KeyJ, &mut input);
    assert!(
        panel
            .activate("controls.done", &mut input, &mut profiles)
            .unwrap()
    );
    let saved: Profiles = serde_json::from_slice(&serde_json::to_vec(&profiles).unwrap()).unwrap();
    saved.restore(2, &mut input).unwrap();
    assert_eq!(input.bindings(id).unwrap()[0].control, "Space");
    saved.restore(1, &mut input).unwrap();
    assert_eq!(input.bindings(id).unwrap()[0].control, "KeyJ");
    panel.load(&mut Ui::default(), &input).unwrap();
    panel
        .activate("controls.reset", &mut input, &mut profiles)
        .unwrap();
    panel
        .activate("controls.done", &mut input, &mut profiles)
        .unwrap();
    // Simulate failed external storage followed by Discard.
    panel
        .activate("controls.back", &mut input, &mut profiles)
        .unwrap();
    assert_eq!(input.bindings(id).unwrap()[0].control, "KeyJ");
    profiles.restore(1, &mut input).unwrap();
    assert_eq!(input.bindings(id).unwrap()[0].control, "KeyJ");
}

#[test]
fn browser_trigger_threshold() {
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "trigger.json",
            br#"{"contexts":{"play":{"actions":{"speed":{"kind":"axis1","bindings":[]}}}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    let id = input.action("speed");
    let mut panel = Remap::new(1, vec![(id, "Speed".into())]).unwrap();
    panel
        .activate("controls.change", &mut input, &mut Profiles::default())
        .unwrap();
    let mut early = PadSnapshot::default();
    early.buttons[7] = true;
    early.triggers[1] = 0.25;
    panel.snapshot(&early, &PadSnapshot::default(), &mut input);
    assert!(panel.listening());
    let mut late = early;
    late.triggers[1] = 0.75;
    panel.snapshot(&late, &early, &mut input);
    assert_eq!(input.bindings(id).unwrap()[0].control, "RightTriggerAxis");
}
