//! Browser Gamepad API polling with connection identities independent of reused slots.

use super::{Input, PadSnapshot, SnapshotPads, Vec2};
use wasm_bindgen::JsCast;
use web_sys::{Gamepad, GamepadButton, GamepadMappingType, Navigator};

use crate::PadId;
use std::{cell::RefCell, rc::Rc};
use wasm_bindgen::closure::Closure;
use web_sys::GamepadEvent;

/// Browser controller reader that tracks disconnections between polls.
pub struct Gamepads {
    invalid: Rc<RefCell<Vec<u32>>>,
    listener: Closure<dyn FnMut(GamepadEvent)>,
    next: u32,
    identities: Vec<Option<(PadId, String)>>,
    navigator: Navigator,
    pads: SnapshotPads,
    /// The identities at the last poll of `pads`, by slot.
    polled: Vec<Option<PadId>>,
    snapshots: Vec<Option<PadSnapshot>>,
}

impl Gamepads {
    /// Registers a disconnect listener, yielding `None` if the window or listener is unavailable.
    pub fn new() -> Option<Self> {
        let invalid = Rc::new(RefCell::new(Vec::new()));
        let queue = invalid.clone();
        let listener = Closure::wrap(Box::new(move |event: GamepadEvent| {
            if let Some(pad) = event.gamepad() {
                queue.borrow_mut().push(pad.index());
            }
        }) as Box<dyn FnMut(GamepadEvent)>);
        web_sys::window()?
            .add_event_listener_with_callback(
                "gamepaddisconnected",
                listener.as_ref().unchecked_ref(),
            )
            .ok()?;
        Some(Self {
            invalid,
            listener,
            next: 0,
            identities: Vec::new(),
            navigator: web_sys::window()?.navigator(),
            pads: SnapshotPads::default(),
            polled: Vec::new(),
            snapshots: Vec::new(),
        })
    }

    pub(crate) fn poll(&mut self, input: &mut Input) {
        self.refresh();
        let now = |i: usize| self.identity(i);
        let replaced: Vec<bool> = (0..self.snapshots.len())
            .map(|i| self.polled.get(i).copied().flatten() != now(i))
            .collect();
        self.polled = (0..self.snapshots.len()).map(now).collect();
        self.pads.poll_replaced(&replaced, &self.snapshots, input);
    }

    fn identity(&self, i: usize) -> Option<PadId> {
        Some(self.identities.get(i)?.as_ref()?.0)
    }
    fn index(&self, id: PadId) -> Option<u32> {
        let i = self
            .identities
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|(current, _)| *current == id))?
            as u32;
        (!self.invalid.borrow().contains(&i)).then_some(i)
    }
    /// Infers prompt layout from the device name, or yields `None` for an unavailable pad.
    pub fn family(&self, id: crate::PadId) -> Option<crate::controllers::Family> {
        let pad = self
            .navigator
            .get_gamepads()
            .ok()?
            .get(self.index(id)?)
            .dyn_into::<Gamepad>()
            .ok()?;
        Some(crate::controllers::Family::detect(None, &pad.id()))
    }

    /// Polls standard controller snapshots by connection ID, yielding an empty map if access fails.
    pub fn frames(&mut self) -> std::collections::BTreeMap<crate::PadId, PadSnapshot> {
        self.refresh();
        self.snapshots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((self.identity(i)?, (*s)?)))
            .collect()
    }

    fn refresh(&mut self) {
        // Browsers expose standard-mapped snapshots after a user gesture.
        let Ok(pads) = self.navigator.get_gamepads() else {
            self.identities.clear();
            self.snapshots.clear();
            return;
        };
        self.snapshots.clear();
        self.identities.resize(pads.length() as usize, None);
        for i in self.invalid.borrow_mut().drain(..) {
            if let Some(slot) = self.identities.get_mut(i as usize) {
                *slot = None
            }
        }
        self.snapshots.extend((0..pads.length()).map(|index| {
            let slot = &mut self.identities[index as usize];
            let Some(pad) = pads
                .get(index)
                .dyn_into::<Gamepad>()
                .ok()
                .filter(|pad| pad.connected() && pad.mapping() == GamepadMappingType::Standard)
            else {
                *slot = None;
                return None;
            };
            let name = pad.id();
            if slot.as_ref().is_none_or(|(_, old)| old != &name) {
                *slot = Some((PadId(self.next), name));
                self.next = self.next.wrapping_add(1);
            }
            let buttons = pad.buttons();
            let button = |index: u32| buttons.get(index).dyn_into::<GamepadButton>().ok();
            let axes = pad.axes();
            let axis = |index| {
                axes.get(index)
                    .as_f64()
                    .unwrap_or_default()
                    .clamp(-1.0, 1.0) as f32
            };
            Some(PadSnapshot {
                buttons: std::array::from_fn(|i| button(i as u32).is_some_and(|b| b.pressed())),
                triggers: [6, 7]
                    .map(|i| button(i).map_or(0.0, |b| b.value().clamp(0.0, 1.0) as f32)),
                left_stick: Vec2::new(axis(0), axis(1)),
                right_stick: Vec2::new(axis(2), axis(3)),
            })
        }));
    }
}

impl Gamepads {
    /// Returns the browser's completion promise. Unsupported actuators return None.
    /// Trigger requests fall back to body vibration on dual-rumble devices.
    pub fn rumble(
        &self,
        id: crate::PadId,
        body: [u16; 2],
        triggers: [u16; 2],
        time: std::time::Duration,
    ) -> Option<js_sys::Promise> {
        use js_sys::{Array, Function, Object, Reflect};
        let pad = self.navigator.get_gamepads().ok()?.get(self.index(id)?);
        let motor = Reflect::get(&pad, &"vibrationActuator".into()).ok()?;
        let play = Reflect::get(&motor, &"playEffect".into())
            .ok()?
            .dyn_into::<Function>()
            .ok()?;
        let effects = Reflect::get(&motor, &"effects".into()).ok()?;
        let trigger = triggers != [0, 0]
            && Array::is_array(&effects)
            && Array::from(&effects).includes(&"trigger-rumble".into(), 0);
        let kind = if trigger {
            "trigger-rumble"
        } else {
            "dual-rumble"
        };
        let body = if trigger {
            body
        } else {
            [body[0].max(triggers[0]), body[1].max(triggers[1])]
        };
        let params = Object::new();
        Reflect::set(
            &params,
            &"duration".into(),
            &(time.as_secs_f64() * 1000.).into(),
        )
        .ok()?;
        for (name, value) in [
            ("strongMagnitude", body[0]),
            ("weakMagnitude", body[1]),
            ("leftTrigger", triggers[0]),
            ("rightTrigger", triggers[1]),
        ] {
            Reflect::set(&params, &name.into(), &(f64::from(value) / 65535.).into()).ok()?;
        }
        play.call2(&motor, &kind.into(), &params)
            .ok()?
            .dyn_into()
            .ok()
    }
}

impl Input {
    /// Family of the active standard browser pad for physical button prompts.
    pub fn controller_family(&self) -> Option<crate::controllers::Family> {
        let pads = self.gamepads.as_ref()?;
        pads.family(pads.identity(pads.pads.pad?)?)
    }
}

impl Drop for Gamepads {
    fn drop(&mut self) {
        if let Some(window) = web_sys::window() {
            let _ = window.remove_event_listener_with_callback(
                "gamepaddisconnected",
                self.listener.as_ref().unchecked_ref(),
            );
        }
    }
}
