//! Action-map parsing, binding conflicts and analog response settings.

use super::{
    ActionId, ActionKind, ContextId, DeviceClass, GamepadActionSet, Vec2, gamepad::PadControl,
};
use amper_client_core::{DataPath, Error, IdMap};
use arrayvec::ArrayVec;
use serde::{Deserialize, Serialize, de::value::StrDeserializer};
use std::fmt;
use winit::{event::MouseButton, keyboard::KeyCode};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
/// A device and control expression assigned to an action slot.
pub struct Binding {
    /// Device class used to interpret the control name.
    pub device: DeviceClass,
    /// Physical winit key, mouse button, or standardized gamepad control name.
    /// Scalar controls accept :+x, :-x, :+y or :-y to choose an axis direction.
    /// Keys and mouse buttons accept leading Shift, Control, Alt or Super modifiers held on
    /// either side, as in `Shift+Tab` or `Control+Shift+KeyW:-y`. A press goes to the
    /// one binding of that control with the most held modifiers and stays with it until the
    /// control or one of those modifiers is released. Of two bindings with equally many
    /// (`Shift+KeyQ` and `Control+KeyQ` with both held), the action earlier in the file
    /// takes the press.
    pub control: String,
}

const SHIFT: u8 = 1;
const CONTROL: u8 = 2;
const ALT: u8 = 4;
const SUPER: u8 = 8;

fn modifier_bit(name: &str) -> Option<u8> {
    Some(match name {
        "Shift" => SHIFT,
        "Control" => CONTROL,
        "Alt" => ALT,
        "Super" => SUPER,
        _ => return None,
    })
}

/// One bit per physical modifier key: left keys in the low nibble, right keys in the high.
fn modifier_key(key: ControlKey) -> Option<u8> {
    let ControlKey::Key(code) = key else {
        return None;
    };
    Some(match code {
        KeyCode::ShiftLeft => SHIFT,
        KeyCode::ControlLeft => CONTROL,
        KeyCode::AltLeft => ALT,
        KeyCode::SuperLeft => SUPER,
        KeyCode::ShiftRight => SHIFT << 4,
        KeyCode::ControlRight => CONTROL << 4,
        KeyCode::AltRight => ALT << 4,
        KeyCode::SuperRight => SUPER << 4,
        _ => return None,
    })
}

#[derive(Debug, Eq, PartialEq)]
/// Reason a binding or settings change could not be applied.
pub enum Conflict {
    /// The action is absent from the current map.
    UnknownAction,
    /// The requested position is invalid for this binding list.
    InvalidSlot,
    /// The expression is unsupported or incompatible with the action.
    InvalidBinding(
        /// Rejected control expression.
        String,
    ),
    /// A binding in the same context already claims this control.
    AlreadyBound(
        /// Action holding the conflicting binding.
        ActionId,
    ),
    /// At least one analog zone violates `0 <= inner < outer <= 1`.
    InvalidDeadZones,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Conflict {}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Serializable player overrides relative to the loaded action map.
pub struct BindingSettings {
    /// Overrides keyed by action name. An empty binding list unbinds that action.
    pub bindings: IdMap<String, Vec<Binding>>,
    /// Replacement analog zones, or `None` to use the map defaults.
    pub deadzones: Option<DeadZones>,
}

/// What a control that is already held does when this action takes it over: when a
/// context switch or a rebind gives the control to this action. Set per action with the
/// `handoff` field of the action data or with `Input::set_handoff`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Handoff {
    /// The control does nothing for this action until it is released and pressed again,
    /// so a key still down from the previous screen never fires a discrete action.
    #[default]
    Release,
    /// The held value drives the action at once, without a press edge: for continuous
    /// actions such as movement, where what counts is the state held now. If the hold
    /// ends before a consumer (the frame or the tick latch) has seen it, that consumer
    /// sees no edge at all.
    Carry,
}

#[derive(Debug, Eq, PartialEq)]
/// A binding skipped while applying saved settings.
pub struct BindingWarning {
    /// Name of the action the binding was intended for.
    pub action: String,
    /// Control assignment that could not be restored.
    pub binding: Binding,
    /// Reason this assignment was skipped.
    pub conflict: Conflict,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
/// Radial response curve that scales magnitudes linearly between two thresholds.
pub struct DeadZone {
    /// Magnitudes at or below this nonnegative threshold produce zero.
    pub inner: f32,
    /// Magnitude producing full output, greater than inner and at most 1.
    pub outer: f32,
}

impl DeadZone {
    fn valid(self) -> bool {
        (0.0..self.outer).contains(&self.inner) && self.outer <= 1.0
    }

    pub(super) fn apply(self, value: Vec2) -> Vec2 {
        let length = value.length();
        if length <= self.inner {
            return Vec2::ZERO;
        }
        value / length * ((length - self.inner) / (self.outer - self.inner)).min(1.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Independent response curves for both sticks and a shared curve for triggers.
pub struct DeadZones {
    /// Radial thresholds for left stick movement.
    pub left_stick: DeadZone,
    /// Radial thresholds for right stick movement.
    pub right_stick: DeadZone,
    /// Travel thresholds applied to each analog trigger.
    pub triggers: DeadZone,
}

impl Default for DeadZones {
    fn default() -> Self {
        let stick = DeadZone {
            inner: 0.15,
            outer: 0.95,
        };
        Self {
            left_stick: stick,
            right_stick: stick,
            triggers: DeadZone {
                inner: 0.05,
                outer: 1.0,
            },
        }
    }
}

impl DeadZones {
    fn validate(self) -> Result<(), Conflict> {
        if [self.left_stick, self.right_stick, self.triggers]
            .into_iter()
            .all(DeadZone::valid)
        {
            Ok(())
        } else {
            Err(Conflict::InvalidDeadZones)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ControlKey {
    Key(KeyCode),
    Mouse(MouseButton),
    Pad(PadControl),
}

impl ControlKey {
    pub(super) fn device(self) -> DeviceClass {
        match self {
            Self::Pad(_) => DeviceClass::Gamepad,
            Self::Key(_) | Self::Mouse(_) => DeviceClass::KeyboardMouse,
        }
    }

    fn deadzone(self, deadzones: DeadZones) -> Option<DeadZone> {
        match self {
            Self::Pad(PadControl::LeftStick) => Some(deadzones.left_stick),
            Self::Pad(PadControl::RightStick) => Some(deadzones.right_stick),
            Self::Pad(PadControl::LeftTriggerAxis | PadControl::RightTriggerAxis) => {
                Some(deadzones.triggers)
            }
            _ => None,
        }
    }
}

/// A physical control plus the modifier bits that must be held with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Chord {
    key: ControlKey,
    modifiers: u8,
}

impl Chord {
    // Author-supplied defaults may deliberately bind both trigger signals.
    // Interactive changes should never create such a pair by accident.
    fn physical(mut self) -> Self {
        use PadControl::*;
        self.key = match self.key {
            ControlKey::Pad(LeftTriggerAxis) => ControlKey::Pad(LeftTrigger2),
            ControlKey::Pad(RightTriggerAxis) => ControlKey::Pad(RightTrigger2),
            other => other,
        };
        self
    }
}

#[derive(Clone, Copy)]
struct Source {
    chord: Chord,
    direction: Option<Vec2>,
}

impl Source {
    fn parse(binding: &Binding, kind: ActionKind) -> Result<Self, Conflict> {
        let invalid = || Conflict::InvalidBinding(binding.control.clone());
        let (name, suffix) = binding
            .control
            .split_once(':')
            .unwrap_or((&binding.control, "+x"));
        let (prefix, name) = match name.rsplit_once('+') {
            Some((prefix, name)) => (Some(prefix), name),
            None => (None, name),
        };
        let mut modifiers = 0;
        for modifier in prefix.into_iter().flat_map(|prefix| prefix.split('+')) {
            let bit = modifier_bit(modifier)
                .filter(|bit| modifiers & bit == 0)
                .ok_or_else(invalid)?;
            modifiers |= bit;
        }
        let direction = match suffix {
            "+x" => Vec2::X,
            "-x" => Vec2::NEG_X,
            "+y" if kind == ActionKind::Axis2 => Vec2::Y,
            "-y" if kind == ActionKind::Axis2 => Vec2::NEG_Y,
            _ => return Err(invalid()),
        };
        let key = match binding.device {
            DeviceClass::Gamepad => ControlKey::Pad(
                PadControl::deserialize(StrDeserializer::<serde::de::value::Error>::new(name))
                    .map_err(|_| invalid())?,
            ),
            DeviceClass::KeyboardMouse => match name {
                "MouseLeft" => ControlKey::Mouse(MouseButton::Left),
                "MouseRight" => ControlKey::Mouse(MouseButton::Right),
                "MouseMiddle" => ControlKey::Mouse(MouseButton::Middle),
                "MouseBack" => ControlKey::Mouse(MouseButton::Back),
                "MouseForward" => ControlKey::Mouse(MouseButton::Forward),
                _ => {
                    if let Some(number) = name.strip_prefix("MouseOther") {
                        ControlKey::Mouse(MouseButton::Other(
                            number.parse().map_err(|_| invalid())?,
                        ))
                    } else {
                        ControlKey::Key(
                            KeyCode::deserialize(StrDeserializer::<serde::de::value::Error>::new(
                                name,
                            ))
                            .map_err(|_| invalid())?,
                        )
                    }
                }
            },
            // A touch is reported to games as its own device class, but it drives actions
            // through on-screen controls, not through a control binding.
            DeviceClass::Touch => return Err(invalid()),
        };
        let direction = if matches!(
            key,
            ControlKey::Pad(PadControl::LeftStick | PadControl::RightStick)
        ) {
            if binding.control.contains(':') || kind == ActionKind::Axis1 {
                return Err(invalid());
            }
            None
        } else {
            Some(direction)
        };
        if modifiers != 0 && key.device() == DeviceClass::Gamepad {
            return Err(invalid());
        }
        Ok(Self {
            chord: Chord { key, modifiers },
            direction,
        })
    }
}

#[derive(Deserialize)]
struct Data {
    #[serde(default)]
    deadzones: DeadZones,
    contexts: IdMap<String, ContextData>,
}

#[derive(Deserialize)]
struct ContextData {
    #[serde(default)]
    priority: i32,
    #[serde(default = "initially_active")]
    active: bool,
    actions: IdMap<String, ActionData>,
}

fn initially_active() -> bool {
    true
}

#[derive(Deserialize)]
struct ActionData {
    kind: ActionKind,
    #[serde(default)]
    bindings: Vec<Binding>,
    #[serde(default)]
    handoff: Handoff,
}

struct Context {
    active: bool,
    priority: i32,
}

struct Action {
    context: usize,
    kind: ActionKind,
    handoff: Handoff,
    defaults: Vec<Binding>,
    bindings: Vec<Binding>,
    routes: Vec<Route>,
}

struct Route {
    control: usize,
    direction: Option<Vec2>,
}

#[derive(Clone, Copy)]
struct Control {
    chord: Chord,
    raw: Vec2,
    owner: Option<usize>,
    binding: usize,
    awaiting_release: bool,
}

impl Control {
    // A chord can be shared across contexts. Use its slot in the owning action,
    // since another context may have registered the same chord earlier.
    fn rank(&self) -> impl Ord + use<> {
        (
            self.chord.modifiers.count_ones(),
            std::cmp::Reverse((self.owner, self.binding)),
        )
    }
}

/// What feeding one control changed.
pub(super) struct Fed {
    /// New activity, which selects the last device.
    pub(super) active: bool,
    /// Owners whose values may have changed: one per modifier set of the fed control.
    pub(super) owners: ArrayVec<usize, 16>,
    /// A modifier release ended chords that any action may own.
    pub(super) all: bool,
}

#[derive(Default)]
pub(super) struct ActionMap {
    contexts: IdMap<String, Context>,
    actions: IdMap<String, Action>,
    controls: Vec<Control>,
    /// Held physical modifier keys, one bit per side.
    modifier_keys: u8,
    deadzones: DeadZones,
    default_deadzones: DeadZones,
}

impl ActionMap {
    pub(super) fn load(path: &DataPath, capacity: usize) -> Result<Self, Error> {
        let data: Data = path.json()?;
        data.deadzones.validate().map_err(|e| path.error(e))?;
        let mut map = Self {
            deadzones: data.deadzones,
            default_deadzones: data.deadzones,
            ..Self::default()
        };
        for (name, context) in data.contexts {
            if name.is_empty() || context.actions.is_empty() {
                return Err(path.error("input contexts need a name and actions"));
            }
            let index = map.contexts.len();
            map.contexts.insert(
                name,
                Context {
                    active: context.active,
                    priority: context.priority,
                },
            );
            for (name, action) in context.actions {
                if name.is_empty()
                    || map.actions.len() == capacity
                    || map.actions.contains_key(&name)
                {
                    return Err(path.error(format!("invalid or duplicate input action {name}")));
                }
                map.actions.insert(
                    name,
                    Action {
                        context: index,
                        kind: action.kind,
                        handoff: action.handoff,
                        defaults: action.bindings,
                        bindings: Vec::new(),
                        routes: Vec::new(),
                    },
                );
            }
        }
        map.replace_bindings(map.defaults())
            .map_err(|e| path.error(e))?;
        Ok(map)
    }

    pub(super) fn len(&self) -> usize {
        self.actions.len()
    }

    pub(super) fn action(&self, name: &str) -> ActionId {
        ActionId(
            self.actions
                .get_index_of(name)
                .map_or(u32::MAX, |i| i as u32),
        )
    }

    pub(super) fn context(&self, name: &str) -> Option<ContextId> {
        self.contexts
            .get_index_of(name)
            .map(|i| ContextId(i as u32))
    }

    pub(super) fn active_gamepad_set(&self) -> Option<GamepadActionSet<'_>> {
        let (index, (name, _)) = self
            .contexts
            .iter()
            .enumerate()
            .filter(|(_, (_, context))| context.active)
            .max_by_key(|(index, (_, context))| (context.priority, std::cmp::Reverse(*index)))?;
        Some(GamepadActionSet {
            map: self,
            index,
            name,
        })
    }

    pub(super) fn actions_in_context(
        &self,
        context: usize,
    ) -> impl Iterator<Item = (ActionId, &str, ActionKind)> {
        self.actions
            .iter()
            .enumerate()
            .filter(move |(_, (_, action))| action.context == context)
            .map(|(index, (name, action))| (ActionId(index as u32), name.as_str(), action.kind))
    }

    pub(super) fn set_context(&mut self, context: ContextId, active: bool) -> bool {
        let Some((_, context)) = self.contexts.get_index_mut(context.0 as usize) else {
            return false;
        };
        if context.active == active {
            return false;
        }
        context.active = active;
        self.route_controls();
        true
    }

    /// Whether the action's context is enabled.
    pub(super) fn action_active(&self, index: usize) -> bool {
        self.actions
            .get_index(index)
            .and_then(|(_, action)| self.contexts.get_index(action.context))
            .is_some_and(|(_, context)| context.active)
    }

    pub(super) fn handoff(&self, index: usize) -> Option<Handoff> {
        self.actions
            .get_index(index)
            .map(|(_, action)| action.handoff)
    }

    pub(super) fn set_handoff(
        &mut self,
        action: ActionId,
        handoff: Handoff,
    ) -> Result<(), Conflict> {
        let (_, action) = self
            .actions
            .get_index_mut(action.0 as usize)
            .ok_or(Conflict::UnknownAction)?;
        action.handoff = handoff;
        Ok(())
    }

    pub(super) fn kind(&self, id: ActionId) -> Option<ActionKind> {
        Some(self.actions.get_index(id.0 as usize)?.1.kind)
    }

    pub(super) fn bindings(&self, action: ActionId) -> Option<&[Binding]> {
        self.actions
            .get_index(action.0 as usize)
            .map(|(_, a)| a.bindings.as_slice())
    }

    pub(super) fn has_gamepad_bindings(&self) -> bool {
        self.controls
            .iter()
            .any(|c| c.chord.key.device() == DeviceClass::Gamepad)
    }

    /// Store a control's raw value without allocating.
    pub(super) fn feed(&mut self, key: ControlKey, raw: Vec2) -> Fed {
        let mut fed = Fed {
            active: false,
            owners: ArrayVec::new(),
            all: false,
        };
        if let Some(side) = modifier_key(key) {
            let before = self.modifiers();
            self.modifier_keys = if raw == Vec2::ZERO {
                self.modifier_keys & !side
            } else {
                self.modifier_keys | side
            };
            // Releasing a modifier ends the chords that need it; their keys wait for release.
            let released = before & !self.modifiers();
            for control in &mut self.controls {
                if control.chord.modifiers & released != 0
                    && control.raw != Vec2::ZERO
                    && !control.awaiting_release
                {
                    control.awaiting_release = true;
                    fed.all = true;
                }
            }
        }
        let deadzone = key.deadzone(self.deadzones);
        let value = |raw| deadzone.map_or(raw, |zone: DeadZone| zone.apply(raw));
        let mut previous = None;
        for control in self.controls.iter_mut().filter(|c| c.chord.key == key) {
            previous = Some(std::mem::replace(&mut control.raw, raw));
        }
        let Some(previous) = previous else {
            fed.active = value(raw) != Vec2::ZERO;
            return fed;
        };
        let held = self.modifiers();
        let satisfied = |c: &Control| c.owner.is_some() && c.chord.modifiers & !held == 0;
        if value(raw) == Vec2::ZERO {
            for control in self.controls.iter_mut().filter(|c| c.chord.key == key) {
                control.awaiting_release = false;
            }
        } else if value(previous) == Vec2::ZERO {
            // The satisfied chord with the most modifiers wins. Ties go to the
            // first action, then the first binding in that action.
            let winner = self
                .controls
                .iter()
                .filter(|c| c.chord.key == key && satisfied(c))
                .map(Control::rank)
                .max();
            for control in self.controls.iter_mut().filter(|c| c.chord.key == key) {
                if !satisfied(control) || Some(control.rank()) != winner {
                    control.awaiting_release = true;
                }
            }
        }
        fed.active = match deadzone {
            Some(zone) => {
                let value = zone.apply(raw);
                let previous = zone.apply(previous);
                value != Vec2::ZERO
                    && (previous == Vec2::ZERO || value.distance_squared(previous) > 0.0001)
            }
            None => raw != Vec2::ZERO && raw != previous,
        };
        if raw != previous {
            // Controls are unique per chord, so one key has at most 16.
            fed.owners.extend(
                self.controls
                    .iter()
                    .filter(|c| c.chord.key == key && !c.awaiting_release)
                    .filter_map(|c| c.owner),
            );
        }
        fed
    }

    pub(super) fn clear_controls(&mut self, device: Option<DeviceClass>) {
        if device.is_none_or(|d| d == DeviceClass::KeyboardMouse) {
            self.modifier_keys = 0;
        }
        for c in &mut self.controls {
            if device.is_none_or(|d| d == c.chord.key.device()) {
                c.raw = Vec2::ZERO;
                c.awaiting_release = false;
            }
        }
    }

    /// Release every keyboard key and modifier, leaving mouse buttons and pads held. A
    /// mouse chord that needed a held modifier ends and waits for its button's release.
    /// Returns false when no key was down.
    pub(super) fn clear_keys(&mut self) -> bool {
        let changed = std::mem::take(&mut self.modifier_keys) != 0;
        for control in &mut self.controls {
            if !matches!(control.chord.key, ControlKey::Key(_))
                && control.chord.modifiers != 0
                && control.raw != Vec2::ZERO
            {
                control.awaiting_release = true;
            }
        }
        self.release_keys(|_| true) || changed
    }

    pub(super) fn super_held(&self) -> bool {
        self.modifiers() & SUPER != 0
    }

    /// Release every keyboard key except the modifiers. Returns false when none was down.
    pub(super) fn clear_plain_keys(&mut self) -> bool {
        self.release_keys(|key| modifier_key(key).is_none())
    }

    fn release_keys(&mut self, which: impl Fn(ControlKey) -> bool) -> bool {
        let mut changed = false;
        for control in &mut self.controls {
            if matches!(control.chord.key, ControlKey::Key(_)) && which(control.chord.key) {
                changed |= control.raw != Vec2::ZERO || control.awaiting_release;
                control.raw = Vec2::ZERO;
                control.awaiting_release = false;
            }
        }
        changed
    }

    /// Held modifier bits, either side.
    fn modifiers(&self) -> u8 {
        (self.modifier_keys | self.modifier_keys >> 4) & 0xf
    }

    pub(super) fn axis(&self, index: usize, platform: Vec2) -> Vec2 {
        let (_, action) = self.actions.get_index(index).expect("valid action index");
        let bound = action.routes.iter().filter_map(|route| {
            let control = &self.controls[route.control];
            if control.owner != Some(index) || control.awaiting_release {
                return None;
            }
            let value = control
                .chord
                .key
                .deadzone(self.deadzones)
                .map_or(control.raw, |zone| zone.apply(control.raw));
            Some(
                route
                    .direction
                    .map_or(value, |direction| direction * value.x),
            )
        });
        match action.kind {
            ActionKind::Button => {
                Vec2::X
                    * f32::from(
                        platform != Vec2::ZERO || bound.into_iter().any(|v| v != Vec2::ZERO),
                    )
            }
            ActionKind::Axis1 => {
                Vec2::X * (bound.map(|v| v.x).sum::<f32>() + platform.x).clamp(-1.0, 1.0)
            }
            ActionKind::Axis2 => {
                (bound.sum::<Vec2>() + platform.clamp_length_max(1.0)).clamp_length_max(1.0)
            }
        }
    }

    pub(super) fn rebind(
        &mut self,
        action: ActionId,
        slot: usize,
        binding: Binding,
    ) -> Result<(), Conflict> {
        let index = action.0 as usize;
        let (_, action) = self
            .actions
            .get_index(index)
            .ok_or(Conflict::UnknownAction)?;
        if slot > action.bindings.len() {
            return Err(Conflict::InvalidSlot);
        }
        let chord = Source::parse(&binding, action.kind)?.chord;
        for (other, other_action) in self.actions.values().enumerate() {
            if other_action.context == action.context
                && other_action
                    .routes
                    .iter()
                    .enumerate()
                    .any(|(other_slot, route)| {
                        (index != other || slot != other_slot)
                            && self.controls[route.control].chord.physical() == chord.physical()
                    })
            {
                return Err(Conflict::AlreadyBound(ActionId(other as u32)));
            }
        }
        let mut bindings = self.current_bindings();
        let slots = &mut bindings[index];
        if slot == slots.len() {
            slots.push(binding);
        } else {
            slots[slot] = binding;
        }
        self.replace_bindings(bindings)
    }

    pub(super) fn unbind(&mut self, action: ActionId, slot: usize) -> Result<(), Conflict> {
        let mut bindings = self.current_bindings();
        let slots = bindings
            .get_mut(action.0 as usize)
            .ok_or(Conflict::UnknownAction)?;
        if slot >= slots.len() {
            return Err(Conflict::InvalidSlot);
        }
        slots.remove(slot);
        self.replace_bindings(bindings)
    }

    pub(super) fn settings(&self) -> BindingSettings {
        BindingSettings {
            bindings: self
                .actions
                .iter()
                .filter(|(_, a)| a.bindings != a.defaults)
                .map(|(name, a)| (name.clone(), a.bindings.clone()))
                .collect(),
            deadzones: (self.deadzones != self.default_deadzones).then_some(self.deadzones),
        }
    }

    pub(super) fn load_settings(
        &mut self,
        mut settings: BindingSettings,
    ) -> Result<Vec<BindingWarning>, Conflict> {
        let deadzones = settings.deadzones.unwrap_or(self.default_deadzones);
        deadzones.validate()?;
        let mut warnings = Vec::new();
        let mut candidates = Vec::new();
        // A device class the player left empty must stay empty.
        let mut missing = vec![Vec::new(); self.actions.len()];
        for (index, (name, action)) in self.actions.iter().enumerate() {
            let saved = settings.bindings.shift_remove(name);
            if let Some(saved) = &saved {
                missing[index].extend(saved.iter().map(|binding| binding.device));
            }
            let defaults: Vec<_> = action
                .defaults
                .iter()
                .map(|binding| {
                    Source::parse(binding, action.kind)
                        .expect("validated default")
                        .chord
                })
                .collect();
            for (slot, binding) in saved
                .unwrap_or_else(|| action.defaults.clone())
                .into_iter()
                .enumerate()
            {
                match Source::parse(&binding, action.kind) {
                    Ok(source) => {
                        candidates.push((
                            !defaults.contains(&source.chord),
                            index,
                            slot,
                            source.chord,
                            binding,
                        ));
                    }
                    Err(conflict) => warnings.push(BindingWarning {
                        action: name.clone(),
                        binding,
                        conflict,
                    }),
                }
            }
        }
        // Reserve surviving defaults first. A saved swap can still move controls whose
        // default owner explicitly gave them up. File order breaks ties between saved bindings.
        candidates.sort_unstable_by_key(|&(custom, index, slot, ..)| (custom, index, slot));
        let mut seen = Vec::new();
        let mut bindings = vec![Vec::new(); self.actions.len()];
        for (custom, index, slot, key, binding) in candidates {
            let (name, action) = self.actions.get_index(index).expect("valid action index");
            if let Some(&(_, _, other)) =
                seen.iter()
                    .find(|&&(context, control, _): &&(_, Chord, _)| {
                        context == action.context
                            && (control == key || custom && key.physical() == control.physical())
                    })
            {
                warnings.push(BindingWarning {
                    action: name.clone(),
                    binding,
                    conflict: Conflict::AlreadyBound(other),
                });
            } else {
                seen.push((action.context, key, ActionId(index as u32)));
                missing[index].retain(|&device| device != binding.device);
                bindings[index].push((slot, binding));
            }
        }
        // Restore free defaults only for classes that lost every saved binding.
        for (index, action) in self.actions.values().enumerate() {
            for (slot, binding) in action.defaults.iter().enumerate() {
                if !missing[index].contains(&binding.device) {
                    continue;
                }
                let key = Source::parse(binding, action.kind)
                    .expect("validated default")
                    .chord;
                let taken = seen
                    .iter()
                    .any(|&(context, control, owner): &(_, Chord, _)| {
                        context == action.context
                            && (control == key
                                || owner != ActionId(index as u32)
                                    && control.physical() == key.physical())
                    });
                if !taken {
                    seen.push((action.context, key, ActionId(index as u32)));
                    bindings[index].push((slot, binding.clone()));
                }
            }
        }
        let configs = bindings
            .into_iter()
            .map(|mut slots| {
                slots.sort_unstable_by_key(|(slot, _)| *slot);
                slots.into_iter().map(|(_, binding)| binding).collect()
            })
            .collect();
        self.replace_bindings(configs)?;
        self.deadzones = deadzones;
        Ok(warnings)
    }

    pub(super) fn reset_defaults(&mut self) {
        self.replace_bindings(self.defaults())
            .expect("validated defaults");
        self.deadzones = self.default_deadzones;
    }

    pub(super) fn deadzones(&self) -> DeadZones {
        self.deadzones
    }

    pub(super) fn set_deadzones(&mut self, deadzones: DeadZones) -> Result<(), Conflict> {
        deadzones.validate()?;
        self.deadzones = deadzones;
        Ok(())
    }

    fn defaults(&self) -> Vec<Vec<Binding>> {
        self.actions.values().map(|a| a.defaults.clone()).collect()
    }

    fn current_bindings(&self) -> Vec<Vec<Binding>> {
        self.actions.values().map(|a| a.bindings.clone()).collect()
    }

    fn replace_bindings(&mut self, configs: Vec<Vec<Binding>>) -> Result<(), Conflict> {
        let mut seen = Vec::new();
        let mut controls: Vec<Control> = Vec::new();
        let mut action_routes = Vec::with_capacity(configs.len());
        for (index, (action, bindings)) in self.actions.values().zip(&configs).enumerate() {
            let mut routes = Vec::with_capacity(bindings.len());
            for binding in bindings {
                let source = Source::parse(binding, action.kind)?;
                if let Some((_, _, other)) = seen.iter().find(|&&(context, chord, _)| {
                    context == action.context && chord == source.chord
                }) {
                    return Err(Conflict::AlreadyBound(ActionId(*other)));
                }
                seen.push((action.context, source.chord, index as u32));
                let control = controls
                    .iter()
                    .position(|c| c.chord == source.chord)
                    .unwrap_or_else(|| {
                        // A new chord of a held key starts held, so its key waits for release.
                        let raw = self
                            .controls
                            .iter()
                            .find(|c| c.chord.key == source.chord.key)
                            .map_or(Vec2::ZERO, |c| c.raw);
                        let control = self
                            .controls
                            .iter()
                            .find(|c| c.chord == source.chord)
                            .copied()
                            .unwrap_or(Control {
                                chord: source.chord,
                                raw,
                                owner: None,
                                binding: 0,
                                awaiting_release: false,
                            });
                        let id = controls.len();
                        controls.push(control);
                        id
                    });
                routes.push(Route {
                    control,
                    direction: source.direction,
                });
            }
            action_routes.push(routes);
        }

        for ((action, bindings), routes) in
            self.actions.values_mut().zip(configs).zip(action_routes)
        {
            action.bindings = bindings;
            action.routes = routes;
        }
        self.controls = controls;
        self.route_controls();
        Ok(())
    }

    fn route_controls(&mut self) {
        let mut owners = vec![None; self.controls.len()];
        let rank = |context| {
            let (_, cfg) = self.contexts.get_index(context).expect("valid context");
            (cfg.priority, std::cmp::Reverse(context))
        };
        for (index, action) in self.actions.values().enumerate() {
            let (_, context) = self
                .contexts
                .get_index(action.context)
                .expect("valid context");
            if !context.active {
                continue;
            }
            for (slot, route) in action.routes.iter().enumerate() {
                let owner = &mut owners[route.control];
                if owner.is_none_or(|(_, other)| rank(action.context) > rank(other)) {
                    *owner = Some((index, action.context));
                    self.controls[route.control].binding = slot;
                }
            }
        }
        // The highest-priority context binding a key claims it with every modifier set.
        let claims: Vec<_> = self
            .controls
            .iter()
            .map(|control| {
                self.controls
                    .iter()
                    .zip(&owners)
                    .filter(|(other, _)| other.chord.key == control.chord.key)
                    .filter_map(|(_, owner)| owner.map(|(_, context)| rank(context)))
                    .max()
            })
            .collect();
        let mut handed = Vec::new();
        for (index, ((control, owner), claim)) in
            self.controls.iter_mut().zip(owners).zip(claims).enumerate()
        {
            let owner = owner
                .filter(|&(_, context)| Some(rank(context)) == claim)
                .map(|(index, _)| index);
            if owner != control.owner {
                // The release gate: a held control waits for release under its new owner.
                let raw = control.raw;
                control.awaiting_release = control
                    .chord
                    .key
                    .deadzone(self.deadzones)
                    .map_or(raw, |zone| zone.apply(raw))
                    != Vec2::ZERO;
                control.owner = owner;
                if control.awaiting_release {
                    handed.push(index);
                }
            }
        }
        self.carry_holds(&handed);
    }

    /// Lift the release gate from held controls whose new owner carries holds
    /// ([Handoff::Carry]), for the chord a press of the key would go to now: one whose
    /// modifiers are held and that outranks the key's other handed-over chords, as in
    /// `feed`, and only while no chord of the key kept both its owner and the hold.
    fn carry_holds(&mut self, handed: &[usize]) {
        let held = self.modifiers();
        let satisfied = |c: &Control| c.owner.is_some() && c.chord.modifiers & !held == 0;
        for &index in handed {
            let control = &self.controls[index];
            let carries = control
                .owner
                .and_then(|owner| self.actions.get_index(owner))
                .is_some_and(|(_, action)| action.handoff == Handoff::Carry);
            if !carries || !satisfied(control) {
                continue;
            }
            let key = control.chord.key;
            let driven = self
                .controls
                .iter()
                .any(|c| c.chord.key == key && c.owner.is_some() && !c.awaiting_release);
            let winner = handed
                .iter()
                .map(|&other| &self.controls[other])
                .filter(|c| c.chord.key == key && satisfied(c))
                .map(Control::rank)
                .max();
            if !driven && winner == Some(control.rank()) {
                self.controls[index].awaiting_release = false;
            }
        }
    }
}
