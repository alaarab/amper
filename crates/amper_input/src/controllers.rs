//! Standard controller snapshots and exclusive local player assignments.
use crate::{Input, PadControl, PadId, PadSnapshot};
use std::collections::BTreeMap;

/// SDL_GameControllerDB, zlib licence. See gamecontrollerdb.LICENSE.
pub const DATABASE: &str = include_str!("../gamecontrollerdb.txt");

/// Validate a local SDL update before handing it to a driver. Returns the bad line (one based).
pub fn validate_mappings(text: &str) -> Result<usize, usize> {
    let mut count = 0;
    for (i, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(',');
        let guid = fields.next().unwrap_or_default();
        if line.contains('\0')
            || !(guid == "xinput"
                || guid.len() == 32 && guid.bytes().all(|b| b.is_ascii_hexdigit()))
            || fields.next().is_none_or(|n| n.trim().is_empty())
        {
            return Err(i + 1);
        }
        let mut controls = 0;
        for field in fields.filter(|f| !f.is_empty()) {
            let (key, value) = field.split_once(':').ok_or(i + 1)?;
            if key.is_empty() || value.is_empty() {
                return Err(i + 1);
            }
            if matches!(
                key,
                "platform" | "crc" | "hint" | "type" | "sdk>=" | "sdk<="
            ) {
                continue;
            }
            let target = key.strip_prefix(['+', '-']).unwrap_or(key);
            if !matches!(
                target,
                "a" | "b"
                    | "x"
                    | "y"
                    | "back"
                    | "guide"
                    | "start"
                    | "leftstick"
                    | "rightstick"
                    | "leftshoulder"
                    | "rightshoulder"
                    | "dpup"
                    | "dpdown"
                    | "dpleft"
                    | "dpright"
                    | "leftx"
                    | "lefty"
                    | "rightx"
                    | "righty"
                    | "lefttrigger"
                    | "righttrigger"
                    | "touchpad"
                    | "paddle1"
                    | "paddle2"
                    | "paddle3"
                    | "paddle4"
                    | "misc1"
                    | "misc2"
                    | "misc3"
                    | "misc4"
                    | "misc5"
                    | "misc6"
            ) {
                return Err(i + 1);
            }
            let number =
                |s: &str| s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u16>().is_ok();
            let valid = if let Some(b) = value.strip_prefix('b') {
                number(b)
            } else if let Some(h) = value.strip_prefix('h') {
                h.split_once('.')
                    .is_some_and(|(a, m)| number(a) && matches!(m, "1" | "2" | "4" | "8"))
            } else {
                value
                    .strip_prefix(['+', '-'])
                    .unwrap_or(value)
                    .strip_prefix('a')
                    .is_some_and(|a| number(a.strip_suffix('~').unwrap_or(a)))
            };
            if !valid {
                return Err(i + 1);
            }
            controls += 1;
        }
        if controls == 0 {
            return Err(i + 1);
        }
        count += 1;
    }
    Ok(count)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Controller layout used to choose labels for physical controls.
pub enum Family {
    /// Xbox face labels with A at the bottom.
    Xbox,
    /// PlayStation symbols with cross at the bottom.
    PlayStation,
    /// Nintendo layout with B at the bottom.
    Switch,
    /// Directional labels for unrecognized controllers.
    Generic,
}
impl Family {
    /// Chooses a layout by vendor ID, falling back to name matching and then generic labels.
    pub fn detect(vendor: Option<u16>, name: &str) -> Self {
        let n = name.to_ascii_lowercase();
        match vendor {
            Some(0x054c) => Self::PlayStation,
            Some(0x057e) => Self::Switch,
            Some(0x045e) => Self::Xbox,
            _ if ["dualsense", "dualshock", "playstation", "054c"]
                .iter()
                .any(|s| n.contains(s)) =>
            {
                Self::PlayStation
            }
            _ if ["switch", "joy-con", "nintendo", "057e"]
                .iter()
                .any(|s| n.contains(s)) =>
            {
                Self::Switch
            }
            _ if ["xbox", "xinput", "045e"].iter().any(|s| n.contains(s)) => Self::Xbox,
            _ if n == "wireless controller" => Self::PlayStation,
            _ => Self::Generic,
        }
    }
    /// Label for a physical position. Draw in a circular button or use as alt text.
    pub fn glyph(self, c: PadControl) -> &'static str {
        use PadControl::*;
        let row = match c {
            South => ["A", "×", "B", "↓"],
            East => ["B", "○", "A", "→"],
            West => ["X", "□", "Y", "←"],
            North => ["Y", "△", "X", "↑"],
            LeftTrigger => ["LB", "L1", "L", "L"],
            RightTrigger => ["RB", "R1", "R", "R"],
            LeftTrigger2 | LeftTriggerAxis => ["LT", "L2", "ZL", "LT"],
            RightTrigger2 | RightTriggerAxis => ["RT", "R2", "ZR", "RT"],
            Start => ["Menu", "Options", "+", "Start"],
            Select => ["View", "Share", "−", "Select"],
            LeftThumb => ["LS", "L3", "LS", "L3"],
            RightThumb => ["RS", "R3", "RS", "R3"],
            DPadUp => return "D ↑",
            DPadDown => return "D ↓",
            DPadLeft => return "D ←",
            DPadRight => return "D →",
            LeftStick => return "L stick",
            RightStick => return "R stick",
            Mode => return "Home",
            C => return "C",
            Z => return "Z",
        };
        row[self as usize]
    }
}

#[derive(Default)]
/// Exclusive assignments from local player indices to physical controllers.
pub struct Seats {
    assigned: BTreeMap<usize, PadId>,
    last: BTreeMap<usize, PadId>,
}
impl Seats {
    /// Moving a pad vacates its old seat. Player indices address the slice passed to route.
    pub fn assign(&mut self, player: usize, pad: Option<PadId>) {
        self.assigned.remove(&player);
        if let Some(id) = pad {
            self.assigned.retain(|_, p| *p != id);
            self.assigned.insert(player, id);
        }
    }
    /// Controller assigned to a player, or `None` for a vacant seat.
    pub fn pad(&self, player: usize) -> Option<PadId> {
        self.assigned.get(&player).copied()
    }
    /// Call every frame, including frames with no devices. Unplug frees the seat.
    pub fn route(&mut self, players: &mut [Input], frames: &BTreeMap<PadId, PadSnapshot>) {
        self.assigned.retain(|_, id| frames.contains_key(id));
        for (i, input) in players.iter_mut().enumerate() {
            input.set_external_gamepads(true);
            let id = self.pad(i);
            if self.last.get(&i).copied() != id {
                input.replay_pad_snapshots(&[]);
            }
            input.replay_pad_snapshots(&[id.and_then(|id| frames.get(&id).copied())]);
        }
        if self.last != self.assigned {
            self.last.clone_from(&self.assigned);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn disconnect(&mut self, players: &mut [Input], pad: PadId) {
        let Some((&i, _)) = self.last.iter().find(|(_, id)| **id == pad) else {
            return;
        };
        self.last.remove(&i);
        if self.pad(i) == Some(pad) {
            self.assign(i, None);
        }
        if let Some(input) = players.get_mut(i) {
            input.replay_pad_snapshots(&[]);
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn route_transition(
        &mut self,
        players: &mut [Input],
        pad: PadId,
        frame: PadSnapshot,
    ) {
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

#[cfg(all(feature = "sdl2", not(target_arch = "wasm32")))]
mod sdl;
#[cfg(target_arch = "wasm32")]
pub use crate::gamepad::BrowserPads;
#[cfg(not(target_arch = "wasm32"))]
pub use crate::gamepad::NativePads;
#[cfg(all(feature = "sdl2", not(target_arch = "wasm32")))]
pub use sdl::{Controllers, MappingReport};

#[test]
fn mappings() {
    assert!(validate_mappings(DATABASE).unwrap() > 2000);
    assert_eq!(
        validate_mappings("# update\nxinput,Pad,leftx:+a2~,dpup:h0.1,a:b1,"),
        Ok(1)
    );
    assert_eq!(validate_mappings("xinput,Pad,a:bz"), Err(1));
    assert_eq!(validate_mappings("bad,Pad,a:b2"), Err(1));
}
#[test]
fn handoff() {
    let mut seats = Seats::default();
    let pad = PadId(7);
    seats.assign(0, Some(pad));
    seats.assign(1, Some(pad));
    assert_eq!(seats.pad(0), None);
    assert_eq!(seats.pad(1), Some(pad));
    seats.route(&mut [], &BTreeMap::new());
    assert_eq!(seats.pad(1), None);
}

#[test]
fn routing_releases_the_previous_player() {
    use amper_client_core::{DataPath, FrameTime};
    let mut players = [Input::default(), Input::default()];
    for player in &mut players {
        player.load_actions(&DataPath::from_bytes("pad.json",br#"{"contexts":{"play":{"actions":{"jump":{"kind":"button","bindings":[{"device":"gamepad","control":"South"}]}}}}}"#.as_slice(),0)).unwrap();
    }
    let action = players[0].action("jump");
    let pad = PadId(31);
    let mut down = PadSnapshot::default();
    down.buttons[0] = true;
    let mut seats = Seats::default();
    for (seat, held) in [
        (Some(0), [true, false]),
        (Some(1), [false, true]),
        (None, [false, false]),
    ] {
        let mut frames = BTreeMap::new();
        if let Some(i) = seat {
            frames.insert(pad, down);
            seats.assign(i, Some(pad));
        }
        seats.route(&mut players, &frames);
        for (p, want) in players.iter_mut().zip(held) {
            p.sample(FrameTime::default());
            assert_eq!(p.state().held(action), want);
        }
    }
    assert_eq!(players[1].state().released(action), 1);
}
