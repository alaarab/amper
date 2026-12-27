//! Data-driven actions, bindings and frame-to-tick input latching.
//!
//! A game supplies an action map in JSON (an action name, its contexts, and keyboard, mouse,
//! gamepad or platform bindings). [`Input`] turns window and gamepad events into named action
//! values, and [`TickLatch`] carries press and release edges to the next simulation tick
//! exactly once. Action ids are stable for the lifetime of the map, so a game resolves names
//! once at startup and compares ids afterwards.
//!
//! # Main types
//!
//! - [`Input`]: the action map, cursor state and per-frame sampling.
//! - [`ActionId`] and [`ContextId`]: resolved action and context names.
//! - [`ActionState`] and [`ActionValue`]: held, axis and accumulated edges.
//! - [`TickLatch`] and [`TickEdges`]: consume edges once per simulation tick.
//! - [`Binding`] and [`BindingSettings`]: a key, button, axis or pad control.
//! - [`DeadZone`] and [`DeadZones`]: stick and trigger dead zones.
//! - [`CursorState`], [`CursorImages`] and [`CursorPresenter`]: hardware cursor and reticle.
//! - [`GamepadActionSet`]: actions supplied by a platform controller backend.
//! - [`DeviceClass`]: whether the last input came from keyboard/mouse, a gamepad or touch.
//! - [`TouchPoint`], [`Gesture`] and [`TouchControls`]: multi-touch fingers, gestures and
//!   on-screen buttons, sticks and drag pads.
//!
//! # Touch
//!
//! Every finger is tracked by its touch ID in physical and logical pixels, with its start
//! position and frame time, readable through [`Input::touches`], [`Input::touches_started`]
//! and [`Input::touches_ended`]. Each frame [`Input::gestures`] reports taps, long presses,
//! drags and pinches, recognized against thresholds in logical pixels and frame time. A
//! game can build on-screen controls with [`TouchControls`] and map them onto its existing
//! actions. By default the first finger no control captured also drives the mouse cursor
//! and left button, so a game that only reads the mouse keeps working on a phone; turn
//! that off with [`Input::set_touch_mouse_emulation`].
//!
//! # Features
//!
//! Enable `sdl2` for native multiplayer polling, gyro and trigger motors.
//!
//! # Platform notes
//!
//! Native builds poll gamepads through `gilrs`; the browser uses the Gamepad API. Steam Input
//! can supply actions and glyphs through `amper_platform` when its `steam` feature is on. Focus
//! loss, a suspended page or an open platform overlay neutralises gameplay input.
//!
//! # Example
//!
//! Driving an action from a test without a window:
//!
//! ```
//! use amper_client_core::glam::Vec2;
//! use amper_input::{ActionId, Input};
//!
//! let mut input = Input::with_capacity(8);
//! let jump = ActionId(0);
//! input.set_action(jump, true, Vec2::ZERO);
//! assert!(input.state().held(jump));
//! ```
#![allow(clippy::disallowed_methods)]

mod bindings;
pub mod controllers;
mod cursor;
mod gamepad;
pub mod gestures;
mod touch;

pub use bindings::{
    Binding, BindingSettings, BindingWarning, Conflict, DeadZone, DeadZones, Handoff,
};
pub use cursor::{CursorImages, CursorPresenter, CursorReticle, CursorState};
pub use gamepad::{
    ActionKind, GamepadActionFrame, GamepadActionSet, GamepadGlyph, PadControl, PadEvent, PadId,
    PadSide, PadSnapshot, PlatformGlyph,
};
pub use touch::{
    ControlAnchor, ControlArea, ControlShape, DRAG_SLOP, Gesture, LONG_PRESS_SECONDS, ScreenEdge,
    TAP_MAX_SECONDS, TAP_SLOP, TouchControlId, TouchControlState, TouchControls, TouchPoint,
};
/// The window library's touch phase, as [TouchPoint] and [Input::queue_touch] use it.
pub use winit::event::TouchPhase;
/// The window library's key types, so a game names a key without depending on winit:
/// `KeyCode` for [Input::queue_key], and with `NamedKey`, `Key` and `PhysicalKey` for the
/// UI's `KeyStroke`.
pub use winit::keyboard;

use amper_client_core::{DataPath, Error, FrameTime, glam::Vec2};
use bindings::{ActionMap, ControlKey};
use serde::{Deserialize, Serialize};
use winit::{
    event::{ElementState, MouseScrollDelta, WindowEvent},
    keyboard::{Key, KeyCode, NamedKey, NativeKeyCode, PhysicalKey},
};

const MAX_ACTIONS: usize = 256;

/// One primary touch transition or mouse button event, in arrival order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerEvent {
    /// Cursor position in physical pixels. Cancellation clears the cursor.
    pub position: Option<Vec2>,
    /// The contact at this transition, including its ID and phase, for touch input.
    pub touch: Option<TouchPoint>,
    /// The action that changed and whether it went down. A move or an
    /// unbound button has no action.
    pub button: Option<(ActionId, bool)>,
}

/// A resolved action name. Ids are dense and stable while the map is loaded.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ActionId(
    /// Zero-based action slot, or `u32::MAX` for a failed name lookup.
    pub u32,
);

/// A resolved context name, such as gameplay or a menu. Contexts select which bindings apply.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextId(
    /// Zero-based context slot in the loaded map.
    pub u32,
);

/// The device that produced the latest action value. A game uses it to switch prompts and aim
/// behaviour between a mouse, a stick and a finger.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeviceClass {
    #[default]
    /// Physical keys, mouse buttons and pointer activity.
    KeyboardMouse,
    /// Controller buttons, sticks and triggers.
    Gamepad,
    /// A touch on the window, emulating the pointer or captured by an on-screen control.
    Touch,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
/// Counts press and release events separately so a quick tap can survive one sample.
pub struct ActionEdges {
    /// Presses reported to this consumer, excluding inherited holds and cancelled presses.
    pub pressed: u32,
    /// Releases reported to this consumer, excluding inherited holds that ended before observation.
    pub released: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
/// One action's current level and transitions over the sampling interval.
pub struct ActionValue {
    /// Whether the action is down at the end of the interval.
    pub held: bool,
    /// Presses and releases accumulated during the interval.
    pub edges: ActionEdges,
    /// Action vector, with positive x right and positive y down for directional input.
    pub axis: Vec2,
}

impl ActionValue {
    fn update(&mut self, held: bool, axis: Vec2) -> ActionEdges {
        let pressed = u32::from(held && !self.held);
        let released = u32::from(!held && self.held);
        self.held = held;
        self.axis = axis;
        self.edges.pressed += pressed;
        self.edges.released += released;
        ActionEdges { pressed, released }
    }
}

/// Action values plus the selected-controller generation.
#[derive(Clone)]
pub struct ActionState([ActionValue; MAX_ACTIONS], u32);

impl Default for ActionState {
    fn default() -> Self {
        Self([ActionValue::default(); MAX_ACTIONS], 0)
    }
}

impl ActionState {
    /// Copies the sampled value, using a neutral value for an out-of-range ID.
    pub fn get(&self, action: ActionId) -> ActionValue {
        self.0.get(action.0 as usize).copied().unwrap_or_default()
    }
    /// Whether the action is down, even if it began in an earlier sample.
    pub fn held(&self, action: ActionId) -> bool {
        self.get(action).held
    }
    /// Number of presses in this sample, including taps already released.
    pub fn pressed(&self, action: ActionId) -> u32 {
        self.get(action).edges.pressed
    }
    /// Number of releases in this sample, including those followed by another press.
    pub fn released(&self, action: ActionId) -> u32 {
        self.get(action).edges.released
    }
    /// Current action vector, or zero for an out-of-range ID.
    pub fn axis(&self, action: ActionId) -> Vec2 {
        self.get(action).axis
    }
    /// Changes whenever the selected controller changes: another pad, or a platform source
    /// taking over or letting go. A game compares it with the previous frame's or tick's
    /// value to cancel what the old controller armed; a same-poll handoff otherwise looks
    /// like an ordinary release and press.
    pub fn controller_generation(&self) -> u32 {
        self.1
    }
}

#[derive(Clone, Default)]
/// Action snapshot delivered by one [`TickLatch::consume`] call.
pub struct TickEdges(ActionState);

impl TickEdges {
    /// Transitions delivered to this tick for one action, or zero counts for an invalid ID.
    pub fn get(&self, action: ActionId) -> ActionEdges {
        self.0.get(action).edges
    }

    /// Snapshot of the held and axis values and all edges since the previous tick.
    pub fn state(&self) -> &ActionState {
        &self.0
    }
}

/// Edges accumulated between simulation ticks. [`TickLatch::consume`] hands them out exactly
/// once; held values and axes survive the consume.
pub struct TickLatch {
    captured: bool,
    pending: ActionState,
    /// Holds a handoff carried in that no tick has published yet.
    carried: [bool; MAX_ACTIONS],
}

impl Default for TickLatch {
    fn default() -> Self {
        Self {
            captured: false,
            pending: ActionState::default(),
            carried: [false; MAX_ACTIONS],
        }
    }
}

impl TickLatch {
    /// Consume exactly once per predicted tick. Held values survive consumption.
    pub fn consume(&mut self) -> TickEdges {
        let tick = TickEdges(self.pending.clone());
        for value in &mut self.pending.0 {
            value.edges = ActionEdges::default();
        }
        self.carried.fill(false);
        if self.captured {
            TickEdges::default()
        } else {
            tick
        }
    }
}

/// The client input state: the loaded action map, current values, cursor, wheel, devices and
/// focus. The shell queues window events; the game samples actions and consumes a
/// [`TickLatch`] once per simulation tick.
pub struct Input {
    map: ActionMap,
    actions_capacity: usize,
    state: ActionState,
    latch: TickLatch,
    frame_edges: [ActionEdges; MAX_ACTIONS],
    /// Holds a handoff carried in that no frame has published yet.
    frame_carried: [bool; MAX_ACTIONS],
    cursor: CursorState,
    /// Where the window last saw the mouse, also while input is not accepted.
    mouse: Option<Vec2>,
    wheel_pending: f32,
    wheel: f32,
    device: DeviceClass,
    focused: bool,
    suspended: bool,
    in_match: bool,
    /// The input clock's last sampled time, in seconds, which dates touch starts.
    now: f64,
    /// Physical pixels per logical pixel, for touch positions and control areas.
    scale: f32,
    /// The finger that drives the cursor and the primary button until it lifts.
    pointer: Option<u64>,
    pointer_events: Vec<PointerEvent>,
    pending_pointer_events: Vec<PointerEvent>,
    /// Whether an uncaptured first finger emulates the mouse.
    mouse_emulation: bool,
    /// Every finger down, in the order they went down.
    touches: Vec<touch::TouchPoint>,
    /// Fingers that went down on the previous frame, for the game to read.
    started: Vec<touch::TouchPoint>,
    /// Fingers that lifted on the previous frame, for the game to read.
    ended: Vec<touch::TouchPoint>,
    /// Fingers that went down since the previous frame.
    pending_started: Vec<touch::TouchPoint>,
    /// Fingers that lifted since the previous frame.
    pending_ended: Vec<touch::TouchPoint>,
    /// Gestures recognized on the previous frame.
    gestures: Vec<touch::Gesture>,
    /// The pair of fingers the current pinch is measured between.
    pinch: Option<touch::Pinch>,
    /// The value each action's on-screen controls publish.
    touch_axis: [Vec2; MAX_ACTIONS],
    /// Held on an on-screen control while the action's context was off, so it waits as its
    /// [Handoff] says.
    touch_parked: [bool; MAX_ACTIONS],
    /// The on-screen controls, when the game set any.
    controls: Option<touch::TouchControls>,
    gamepads: Option<gamepad::Gamepads>,
    intercept_buttons: bool,
    intercepted: bool,
    blocked_buttons: Vec<(PadId, PadControl)>,
    gamepads_initialized: bool,
    replayed_pads: gamepad::ReplayedPads,
    replayed_snapshots: gamepad::SnapshotPads,
    external_gamepads: bool,
    platform_gamepad: bool,
    platform_controller: Option<u64>,
    platform_actions: GamepadActionFrame,
    next_platform_actions: GamepadActionFrame,
    platform_context_changed: bool,
    platform_held: [bool; MAX_ACTIONS],
    /// The axis of each action a script holds through `set_action`.
    scripted: [Option<Vec2>; MAX_ACTIONS],
    /// The host reports no release of a key let go while Command is down.
    command_hides_releases: bool,
}

/// Whether this is a browser on a Mac: those send no `keyup` of other keys while Command is down.
/// Elsewhere every release arrives, and a tap on the Windows key must not end a held key.
#[cfg(target_arch = "wasm32")]
fn mac_browser() -> bool {
    web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .is_some_and(|agent| mac_user_agent(&agent))
}

#[cfg(any(target_arch = "wasm32", test))]
fn mac_user_agent(agent: &str) -> bool {
    // Desktop-mode iPad keyup is unconfirmed. A stuck key is worse than pressing again.
    agent.contains("Macintosh")
}

#[cfg(not(target_arch = "wasm32"))]
fn mac_browser() -> bool {
    false
}

impl Default for Input {
    fn default() -> Self {
        Self::with_capacity(128)
    }
}

impl Input {
    /// Creates focused input with an empty map and an action limit capped at the engine maximum.
    pub fn with_capacity(actions: usize) -> Self {
        Self {
            map: ActionMap::default(),
            actions_capacity: actions.min(MAX_ACTIONS),
            state: ActionState::default(),
            latch: TickLatch::default(),
            frame_edges: [ActionEdges::default(); MAX_ACTIONS],
            frame_carried: [false; MAX_ACTIONS],
            cursor: CursorState::default(),
            mouse: None,
            wheel_pending: 0.0,
            wheel: 0.0,
            device: DeviceClass::default(),
            focused: true,
            suspended: false,
            in_match: true,
            now: 0.0,
            scale: 1.0,
            pointer: None,
            pointer_events: Vec::new(),
            pending_pointer_events: Vec::new(),
            mouse_emulation: true,
            touches: Vec::new(),
            started: Vec::new(),
            ended: Vec::new(),
            pending_started: Vec::new(),
            pending_ended: Vec::new(),
            gestures: Vec::new(),
            pinch: None,
            touch_axis: [Vec2::ZERO; MAX_ACTIONS],
            touch_parked: [false; MAX_ACTIONS],
            controls: None,
            gamepads: None,
            intercept_buttons: false,
            intercepted: false,
            blocked_buttons: Vec::new(),
            gamepads_initialized: false,
            replayed_pads: gamepad::ReplayedPads::default(),
            replayed_snapshots: gamepad::SnapshotPads::default(),
            external_gamepads: false,
            platform_gamepad: false,
            platform_controller: None,
            platform_actions: GamepadActionFrame::default(),
            next_platform_actions: GamepadActionFrame::default(),
            platform_context_changed: false,
            platform_held: [false; MAX_ACTIONS],
            scripted: [None; MAX_ACTIONS],
            command_hides_releases: mac_browser(),
        }
    }

    /// Replaces the action map and clears sampled and pending action state on success.
    ///
    /// # Errors
    /// An unreadable, invalid or oversized map leaves the current map installed.
    pub fn load_actions(&mut self, path: &DataPath) -> Result<(), Error> {
        self.map = ActionMap::load(path, self.actions_capacity)?;
        self.touch_axis.fill(Vec2::ZERO);
        self.touch_parked.fill(false);
        self.platform_actions.clear();
        self.platform_context_changed |= self.platform_gamepad;
        self.platform_held.fill(false);
        self.scripted.fill(None);
        self.state = ActionState::default();
        self.latch = TickLatch::default();
        self.pointer_events.clear();
        self.pending_pointer_events.clear();
        self.frame_edges.fill(ActionEdges::default());
        self.frame_carried.fill(false);
        Ok(())
    }

    /// Resolves a name in the loaded map, using `ActionId(u32::MAX)` for an unknown action.
    pub fn action(&self, name: &str) -> ActionId {
        self.map.action(name)
    }

    /// Resolves a context name for [`Self::set_context`], or yields `None` if absent.
    pub fn context(&self, name: &str) -> Option<ContextId> {
        self.map.context(name)
    }

    /// For overlapping bindings, the highest-priority enabled context wins, and a context
    /// that binds a control with any modifiers claims it with all of them.
    /// Equal priorities use file order. Unclaimed controls fall through.
    /// A held control that changes owner stays inactive until released, unless its new
    /// owner's [Handoff] is `Carry`: then the hold drives that action at once, without a
    /// press edge.
    pub fn set_context(&mut self, context: ContextId, active: bool) {
        let previous = if self.platform_gamepad {
            self.active_gamepad_context()
        } else {
            None
        };
        if self.map.set_context(context, active) {
            if self.platform_gamepad && previous != self.active_gamepad_context() {
                self.platform_actions.clear();
                self.platform_context_changed = true;
            }
            self.resolve_handoff();
        }
    }

    /// Current bindings in slot order, or `None` for an unknown action.
    pub fn bindings(&self, action: ActionId) -> Option<&[Binding]> {
        self.map.bindings(action)
    }

    /// The action's [Handoff], or `None` for an unknown action.
    pub fn handoff(&self, action: ActionId) -> Option<Handoff> {
        self.map.handoff(action.0 as usize)
    }

    /// Set what a control already held does when this action takes it over, in place of
    /// the action data's `handoff`. It applies from the next change of owner on; a control
    /// already waiting for release keeps waiting.
    pub fn set_handoff(&mut self, action: ActionId, handoff: Handoff) -> Result<(), Conflict> {
        self.map.set_handoff(action, handoff)
    }

    /// Replace a slot or append when the slot equals the current binding count. A held
    /// control that the new bindings give to another action follows that action's
    /// [Handoff], as on a context switch.
    pub fn rebind(&mut self, action: ActionId, slot: u8, binding: Binding) -> Result<(), Conflict> {
        self.map.rebind(action, usize::from(slot), binding)?;
        self.resolve_handoff();
        Ok(())
    }

    /// Removes a zero-based binding slot, shifting later slots down.
    ///
    /// # Errors
    /// Reports an unknown action or a slot outside its binding list.
    pub fn unbind(&mut self, action: ActionId, slot: u8) -> Result<(), Conflict> {
        self.map.unbind(action, usize::from(slot))?;
        self.resolve_handoff();
        Ok(())
    }

    /// Restores the loaded map's bindings and dead zones and resolves held controls again.
    pub fn reset_defaults(&mut self) {
        self.map.reset_defaults();
        self.resolve_handoff();
    }

    /// Read overrides via the caller's settings store and report each rejected binding.
    /// A conflicting default wins, and ties between overrides use action file order.
    /// If an action loses all its saved bindings for a device class, it gets back the free
    /// defaults for that class. A class the player left empty stays empty.
    pub fn load_settings(
        &mut self,
        load: impl FnOnce() -> Result<Option<BindingSettings>, Error>,
    ) -> Result<Vec<BindingWarning>, Error> {
        let Some(settings) = load()? else {
            return Ok(Vec::new());
        };
        let warnings = self.map.load_settings(settings)?;
        self.resolve_handoff();
        Ok(warnings)
    }

    /// Save overrides via the caller's settings store.
    pub fn save_settings(
        &self,
        save: impl FnOnce(&BindingSettings) -> Result<(), Error>,
    ) -> Result<(), Error> {
        save(&self.map.settings())
    }

    /// Current gamepad stick and trigger thresholds after any settings overrides.
    pub fn deadzones(&self) -> DeadZones {
        self.map.deadzones()
    }

    /// Replaces all gamepad stick and trigger thresholds and reevaluates actions.
    ///
    /// # Errors
    /// Rejects the set unless each zone satisfies `0 <= inner < outer <= 1`.
    pub fn set_deadzones(&mut self, deadzones: DeadZones) -> Result<(), Conflict> {
        self.map.set_deadzones(deadzones)?;
        self.resolve_actions();
        Ok(())
    }

    /// After sampling, give the overlay this frame and drain gameplay edges.
    /// Retain physical holds for continuous pointer drags across samples.
    pub fn capture_actions(&mut self) -> ActionState {
        self.latch.consume();
        self.latch.captured = true;
        self.cursor.ground = None;
        self.pointer_events.clear();
        self.started.clear();
        self.ended.clear();
        self.gestures.clear();
        self.wheel = 0.;
        std::mem::take(&mut self.state)
    }

    /// Borrows the frame snapshot without consuming pending simulation edges.
    pub fn state(&self) -> &ActionState {
        &self.state
    }

    /// Device class selected for prompts based on activity and controller availability.
    /// Mouse-emulated touches count as keyboard and mouse input.
    pub fn last_device(&self) -> DeviceClass {
        self.device
    }

    /// Look up the platform origin, or the first standardized gamepad binding.
    pub fn gamepad_glyph(&self, action: ActionId) -> Option<GamepadGlyph<'_>> {
        if self.platform_gamepad {
            return self.platform_actions.glyph(action);
        }
        let binding = self
            .bindings(action)?
            .iter()
            .find(|b| b.device == DeviceClass::Gamepad)?;
        let control = binding.control.as_str();
        Some(GamepadGlyph::Generic(
            control.split_once(':').map_or(control, |(name, _)| name),
        ))
    }

    /// Accesses the pending simulation snapshot to consume once per tick.
    pub fn tick_latch(&mut self) -> &mut TickLatch {
        &mut self.latch
    }

    /// Publish the frame state after collecting window events and polling gamepads.
    pub fn sample(&mut self, time: FrameTime) {
        self.latch.captured = false;
        self.now = time.now;
        std::mem::swap(&mut self.pointer_events, &mut self.pending_pointer_events);
        self.pending_pointer_events.clear();
        self.sample_touches();
        self.wheel = std::mem::take(&mut self.wheel_pending);
        self.state = self.latch.pending.clone();
        for (value, edges) in self.state.0.iter_mut().zip(&mut self.frame_edges) {
            value.edges = std::mem::take(edges);
        }
        self.frame_carried.fill(false);
    }

    /// For scripted clients, apply an action after sampling the frame. A hold lasts until
    /// the script releases it, like a held key: it survives bindings being resolved again
    /// (another context switching, a rebind), and ends when its own context turns off or
    /// input stops being accepted.
    pub fn set_action(&mut self, action: ActionId, held: bool, axis: Vec2) {
        let index = action.0 as usize;
        if let Some(value) = self.state.0.get_mut(index) {
            self.scripted[index] = held.then_some(axis);
            let pending = &mut self.latch.pending.0[index];
            if pending.update(held, axis).released > 0
                && std::mem::take(&mut self.latch.carried[index])
            {
                // The tick never published the carried hold this ends.
                pending.edges.released -= 1;
            }
            value.update(held, axis);
        }
    }

    /// Primary touch transitions and mouse buttons from the last sample.
    /// Use these for controls that need each edge at its original position.
    pub fn pointer_events(&self) -> &[PointerEvent] {
        &self.pointer_events
    }

    /// Physical window pixels, or `None` when the cursor is unavailable or actions are captured.
    pub fn cursor_pixels(&self) -> Option<Vec2> {
        if self.latch.captured {
            None
        } else {
            self.cursor.pixels
        }
    }

    /// Vertical wheel travel in physical pixels over the sampled frame. Positive moves
    /// content toward its end, as `UiInput::Scroll` expects.
    pub fn wheel_pixels(&self) -> f32 {
        self.wheel
    }

    /// Feed a mouse wheel or touchpad scroll, for window adapters and scripted input.
    /// Ignored while input is not accepted.
    pub fn queue_wheel(&mut self, delta: MouseScrollDelta) {
        // One wheel line, in physical pixels: about three text rows at 1080p.
        const LINE_PIXELS: f32 = 48.0;
        if !self.accepting_input() {
            return;
        }
        // winit's positive y reveals content above; UI scroll offsets grow toward the end.
        self.wheel_pending -= match delta {
            MouseScrollDelta::LineDelta(_, lines) => lines * LINE_PIXELS,
            MouseScrollDelta::PixelDelta(pixels) => pixels.y as f32,
        };
    }

    /// Ground-plane position supplied by the game, if it has a cursor projection.
    pub fn cursor_ground(&self) -> Option<Vec2> {
        self.cursor.ground
    }

    /// Feed a cursor move in physical window pixels, for window adapters and scripted input.
    /// While input is not accepted the place is only remembered, for when it is again.
    pub fn queue_cursor(&mut self, pixels: Vec2) {
        self.mouse = Some(pixels);
        if self.accepting_input() && self.cursor.pixels != Some(pixels) {
            self.cursor.pixels = Some(pixels);
            self.device = DeviceClass::KeyboardMouse;
        }
    }

    /// Place the cursor in physical window pixels, for scripted clients and tests.
    pub fn set_cursor_pixels(&mut self, pixels: Option<Vec2>) {
        self.mouse = pixels;
        self.cursor.pixels = pixels;
    }

    /// Set the result of projecting the cursor through the previous frame's camera.
    pub fn set_cursor_ground(&mut self, cursor: Option<Vec2>) {
        self.cursor.ground = cursor;
    }

    /// Selects the cursor image role for the next presentation.
    pub fn set_cursor_reticle(&mut self, reticle: CursorReticle) {
        self.cursor.reticle = reticle;
    }

    /// Tell the cursor whether a match is being played. The "lock cursor in match"
    /// setting confines the cursor only then, so menus leave it free in a window. A phone
    /// draws a still menu less often only outside a match. True until the game says otherwise.
    pub fn set_in_match(&mut self, in_match: bool) {
        self.in_match = in_match;
    }

    /// Whether a match is being played, as the game last said with [`Self::set_in_match`].
    pub fn in_match(&self) -> bool {
        self.in_match
    }

    /// Compute hardware cursor visibility and confinement for this window: confined in
    /// fullscreen and, with `lock_in_match`, during a match (see `set_in_match`).
    pub fn cursor_state(&self, fullscreen: bool, lock_in_match: bool) -> CursorState {
        CursorState {
            pixels: self.cursor_pixels(),
            visible: self.latch.captured
                || !self.accepting_input()
                || self.device == DeviceClass::KeyboardMouse,
            confined: self.accepting_input()
                && (fullscreen || (!self.latch.captured && lock_in_match && self.in_match)),
            ..self.cursor
        }
    }

    /// Call before sampling with the current platform overlay state. Suspend input and
    /// release held controls while the overlay is open, retaining pending tick edges.
    pub fn set_gameplay_suspended(&mut self, suspended: bool) {
        let was_accepting = self.accepting_input();
        self.suspended = suspended;
        self.accepting_changed(was_accepting);
    }

    /// Updates window focus and releases controls when input stops being accepted.
    pub fn set_focused(&mut self, focused: bool) {
        let was_accepting = self.accepting_input();
        self.focused = focused;
        self.accepting_changed(was_accepting);
    }

    fn accepting_changed(&mut self, before: bool) {
        match (before, self.accepting_input()) {
            (true, false) => self.release_controls(),
            // Windows and Wayland report no move for a mouse that rested, and the next click
            // needs its place.
            (false, true) => self.cursor.pixels = self.mouse,
            _ => {}
        }
    }

    /// Feeds window input, focus and scale changes for sampling, ignoring key repeats and unrelated events.
    pub fn queue_window_event(&mut self, event: &WindowEvent) {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                self.queue_cursor(Vec2::new(position.x as f32, position.y as f32));
            }
            WindowEvent::CursorLeft { .. } => self.set_cursor_pixels(None),
            WindowEvent::Resized(_) => self.mouse = None,
            WindowEvent::MouseWheel { delta, .. } => self.queue_wheel(*delta),
            WindowEvent::Focused(focused) => self.set_focused(*focused),
            WindowEvent::KeyboardInput { event, .. } => self.queue_keyboard_input(
                event.physical_key,
                &event.logical_key,
                event.state,
                event.repeat,
            ),
            WindowEvent::MouseInput { state, button, .. } => {
                self.feed_button(*button, state.is_pressed(), None);
            }
            WindowEvent::Touch(touch) => self.queue_touch(
                touch.id,
                touch.phase,
                Vec2::new(touch.location.x as f32, touch.location.y as f32),
            ),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.set_scale_factor(*scale_factor as f32);
            }
            _ => {}
        }
    }

    fn queue_keyboard_input(
        &mut self,
        physical: PhysicalKey,
        logical: &Key,
        state: ElementState,
        repeat: bool,
    ) {
        if repeat {
            return;
        }
        let key = match physical {
            PhysicalKey::Code(key) => key,
            // Only the system Back button stands in for Escape.
            PhysicalKey::Unidentified(NativeKeyCode::Android(4))
                if *logical == Key::Named(NamedKey::BrowserBack) =>
            {
                KeyCode::Escape
            }
            PhysicalKey::Unidentified(_) => return,
        };
        self.queue_key(key, state.is_pressed());
    }

    /// Feed a physical keyboard transition, for window adapters and scripted input.
    /// In a browser on a Mac, releasing the last held Command key releases ordinary keys too.
    /// The browser does not say which of them were let go while Command was down.
    pub fn queue_key(&mut self, key: KeyCode, held: bool) {
        let releasing_command = self.command_hides_releases
            && !held
            && matches!(key, KeyCode::SuperLeft | KeyCode::SuperRight)
            && self.map.super_held();
        self.feed_digital(ControlKey::Key(key), held);
        if releasing_command && !self.map.super_held() && self.map.clear_plain_keys() {
            self.resolve_actions();
        }
    }

    /// Release every held keyboard key, as when a text field takes the keyboard: the
    /// key-up of a key held at that moment may never arrive (in a browser it goes to the
    /// text input). Actions the keys held are released, or cancelled if the hold was not
    /// published yet, and a key stays released until it is pressed again. Mouse buttons
    /// and gamepads keep their holds.
    pub fn release_keyboard(&mut self) {
        if !self.map.clear_keys() {
            return;
        }
        for action in 0..self.map.len() {
            if self.scripted[action].is_some() {
                continue;
            }
            let axis = self.action_axis(action);
            if axis == Vec2::ZERO {
                self.cancel_pending(action);
            } else {
                self.update_pending(action, axis, false);
            }
        }
    }

    /// Initialize gamepad discovery during startup after loading action bindings.
    pub fn prepare_gamepads(&mut self) {
        if self.external_gamepads {
            return;
        }
        if !self.platform_gamepad && !self.gamepads_initialized && self.map.has_gamepad_bindings() {
            self.gamepads = gamepad::Gamepads::new();
            self.gamepads_initialized = true;
        }
    }

    /// Consume controller buttons during a modal presentation, through release.
    /// Returns whether a button was consumed since the preceding call.
    pub fn intercept_gamepad_buttons(&mut self, enabled: bool) -> bool {
        self.intercept_buttons = enabled;
        std::mem::take(&mut self.intercepted)
    }

    /// Poll the selected gamepad. Call before sampling, after dispatching window events.
    pub fn poll_gamepads(&mut self, focused: bool) {
        self.poll_gamepads_with(focused, |_, _| false);
    }

    /// Poll a platform action source once, with physical gamepads as the fallback.
    /// The source returns true when it owns this frame's controller input.
    pub fn poll_gamepads_with(
        &mut self,
        focused: bool,
        poll: impl FnOnce(Option<GamepadActionSet<'_>>, &mut GamepadActionFrame) -> bool,
    ) {
        self.set_focused(focused);
        if self.external_gamepads {
            return;
        }
        let set = self.map.active_gamepad_set();
        let next = &mut self.next_platform_actions;
        next.clear();
        let without_set = set.is_none();
        let claimed = poll(set, next) && !without_set;
        if claimed {
            if !self.platform_gamepad {
                self.gamepads = None;
                self.gamepads_initialized = false;
                self.replayed_pads = gamepad::ReplayedPads::default();
                self.replayed_snapshots = gamepad::SnapshotPads::default();
                self.map.clear_controls(Some(DeviceClass::Gamepad));
            }
            let controller = self.next_platform_actions.controller;
            if !self.platform_gamepad || self.platform_controller != controller {
                self.controller_changed();
            }
            if self.platform_controller.is_some() && self.platform_controller != controller {
                self.platform_actions.clear();
                self.platform_held.fill(false);
                self.platform_context_changed = false;
                self.resolve_actions();
            }
            self.platform_controller = controller;
            // The first snapshot of a newly active action set, whose held values carry
            // into actions with `Handoff::Carry`.
            let mut handoff = false;
            if self.accepting_input() {
                handoff = std::mem::take(&mut self.platform_context_changed);
                let map = &self.map;
                let digital =
                    |index: usize| map.kind(ActionId(index as u32)) == Some(ActionKind::Button);
                if self.intercept_buttons
                    && (0..MAX_ACTIONS).any(|i| {
                        digital(i)
                            && !self.platform_held[i]
                            && self.next_platform_actions.axis(i) != Vec2::ZERO
                            && self.platform_actions.axis(i) == Vec2::ZERO
                    })
                {
                    self.intercepted = true;
                }
                self.next_platform_actions.suppress_held(
                    &mut self.platform_held,
                    handoff || self.intercept_buttons,
                    |action| {
                        !(self.intercept_buttons && digital(action))
                            && (!handoff || map.handoff(action) == Some(Handoff::Carry))
                    },
                );
                if self
                    .next_platform_actions
                    .new_activity(&self.platform_actions)
                {
                    self.device = DeviceClass::Gamepad;
                }
            } else {
                self.next_platform_actions.neutralize();
            }
            self.platform_gamepad = true;
            std::mem::swap(&mut self.platform_actions, &mut self.next_platform_actions);
            if handoff {
                self.resolve_handoff();
            } else {
                self.resolve_actions();
            }
            return;
        }
        if std::mem::take(&mut self.platform_gamepad) {
            self.controller_changed();
            self.platform_actions.clear();
            // Without an active set, what this controller holds is still held when the next one begins.
            self.platform_context_changed = without_set;
            if !without_set {
                self.platform_controller = None;
            }
            self.platform_held.fill(false);
            self.release_gamepad();
        }
        self.prepare_gamepads();
        if let Some(mut gamepads) = self.gamepads.take() {
            gamepads.poll(self);
            self.gamepads = Some(gamepads);
        }
    }

    /// Drive the native gamepad mapping with recorded events, the replay and test entry
    /// point for native pads. Pad selection, focus and suspension apply as for live native
    /// pads. Ignored while a platform action source owns controller input.
    pub fn replay_pad_events(&mut self, events: &[PadEvent]) {
        if self.platform_gamepad {
            return;
        }
        let mut pads = std::mem::take(&mut self.replayed_pads);
        for &event in events {
            pads.apply(event, self);
        }
        self.replayed_pads = pads;
    }

    /// Drive the browser gamepad mapping with one recorded poll, the replay and test entry
    /// point for web pads. Slot `i` holds the pad at browser index `i`, or `None`. Pad
    /// selection, focus and suspension apply as for live browser pads. Ignored while a
    /// platform action source owns controller input.
    pub fn replay_pad_snapshots(&mut self, pads: &[Option<PadSnapshot>]) {
        if self.platform_gamepad {
            return;
        }
        let mut replayed = std::mem::take(&mut self.replayed_snapshots);
        replayed.poll(pads, self);
        self.replayed_snapshots = replayed;
    }

    #[cfg(not(target_arch = "wasm32"))]
    /// Requests strong and weak motor levels from 0 to 65,535 for the given duration, or stops
    /// rumble for zero duration or two zero levels. Returns `false` if input is blocked, rumble is
    /// unavailable or the effect fails to start.
    pub fn rumble_gamepad(
        &mut self,
        strong: u16,
        weak: u16,
        duration: std::time::Duration,
    ) -> bool {
        self.accepting_input()
            && self
                .gamepads
                .as_mut()
                .is_some_and(|gamepads| gamepads.rumble(strong, weak, duration))
    }

    fn active_gamepad_context(&self) -> Option<usize> {
        self.map.active_gamepad_set().map(|set| set.index)
    }

    fn accepting_input(&self) -> bool {
        self.focused && !self.suspended
    }

    fn feed_digital(&mut self, control: ControlKey, held: bool) {
        self.feed(control, if held { Vec2::X } else { Vec2::ZERO });
    }

    fn feed_button(
        &mut self,
        button: winit::event::MouseButton,
        held: bool,
        touch: Option<TouchPoint>,
    ) {
        if !self.accepting_input() {
            return;
        }
        let action = self.feed(
            ControlKey::Mouse(button),
            if held { Vec2::X } else { Vec2::ZERO },
        );
        self.pending_pointer_events.push(PointerEvent {
            position: self.cursor.pixels,
            touch,
            button: action.map(|id| (id, held)),
        });
    }

    // A button can change at most one action, the winning chord's owner.
    fn feed(&mut self, control: ControlKey, value: Vec2) -> Option<ActionId> {
        if !self.accepting_input() {
            return None;
        }
        let mut changed = None;
        let fed = self.map.feed(control, value);
        if fed.active {
            self.device = control.device();
        }
        if fed.all {
            self.resolve_actions();
        } else {
            for action in fed.owners {
                let before = self.frame_edges[action];
                self.resolve_action(action, false);
                if self.frame_edges[action] != before {
                    changed = Some(ActionId(action as u32));
                }
            }
        }
        changed
    }

    fn controller_changed(&mut self) {
        self.latch.pending.1 = self.latch.pending.1.wrapping_add(1);
    }

    fn release_gamepad(&mut self) {
        self.map.clear_controls(Some(DeviceClass::Gamepad));
        self.resolve_actions();
        if self.device == DeviceClass::Gamepad {
            self.device = DeviceClass::KeyboardMouse;
        }
    }

    fn release_controls(&mut self) {
        self.pointer = None;
        self.cursor.pixels = None;
        self.wheel_pending = 0.0;
        self.cursor.ground = None;
        self.touches.clear();
        self.pointer_events.clear();
        self.started.clear();
        self.ended.clear();
        self.pending_pointer_events.clear();
        self.pending_started.clear();
        self.pending_ended.clear();
        self.gestures.clear();
        self.pinch = None;
        self.touch_axis.fill(Vec2::ZERO);
        self.touch_parked.fill(false);
        if let Some(controls) = self.controls.as_mut() {
            controls.reset();
        }
        self.map.clear_controls(None);
        self.platform_actions.clear();
        self.scripted.fill(None);
        for action in 0..MAX_ACTIONS {
            self.cancel_pending(action);
        }
    }

    /// Releases a held action when input stops. A hold that the frame or the tick has not
    /// published yet is cancelled for that consumer: its press edge is dropped and no
    /// release is synthesized, so a press just before blur never pairs with that release.
    fn cancel_pending(&mut self, action: usize) {
        fn drop_or_release(edges: &mut ActionEdges) {
            // While held, the newest edge is the press that started the hold.
            if edges.pressed > 0 {
                edges.pressed -= 1;
            } else {
                edges.released += 1;
            }
        }
        let value = &mut self.latch.pending.0[action];
        let held = std::mem::take(&mut value.held);
        value.axis = Vec2::ZERO;
        if held {
            // A carried hold has no press edge; unpublished, it ends with no edge either.
            if !std::mem::take(&mut self.latch.carried[action]) {
                drop_or_release(&mut value.edges);
            }
            if !std::mem::take(&mut self.frame_carried[action]) {
                drop_or_release(&mut self.frame_edges[action]);
            }
        }
    }

    fn resolve_actions(&mut self) {
        for action in 0..self.map.len() {
            self.resolve_action(action, false);
        }
    }

    /// Resolve every action after controls changed owner (a context switch, new bindings,
    /// a new platform action set). Nothing was pressed meanwhile, so a hold that appears
    /// now on an action with `Handoff::Carry` was handed over and starts without a press
    /// edge.
    fn resolve_handoff(&mut self) {
        for action in 0..self.map.len() {
            if self.touch_axis[action] != Vec2::ZERO && !self.map.action_active(action) {
                self.touch_axis[action] = Vec2::ZERO;
                self.touch_parked[action] = true;
            }
            self.resolve_action(action, true);
        }
    }

    fn action_axis(&self, action: usize) -> Vec2 {
        let platform = self.platform_actions.axis(action);
        let touch = if self.map.action_active(action) {
            self.touch_axis[action]
        } else {
            Vec2::ZERO
        };
        let extra = if touch == Vec2::ZERO {
            platform
        } else {
            (platform + touch).clamp_length_max(1.0)
        };
        self.map.axis(action, extra)
    }

    fn resolve_action(&mut self, action: usize, carry: bool) {
        if self.scripted[action].is_some() {
            if self.map.action_active(action) {
                return;
            }
            // Its context turned off: the hold ends as a held key's would.
            self.scripted[action] = None;
        }
        let carry = carry && self.map.handoff(action) == Some(Handoff::Carry);
        self.update_pending(action, self.action_axis(action), carry);
    }

    /// Move the action to `axis`. With `carry`, a hold that starts here was handed over
    /// already held: it gets no press edge, and if it ends before a consumer publishes
    /// it, that consumer gets no release edge either.
    fn update_pending(&mut self, action: usize, axis: Vec2, carry: bool) {
        let held = axis != Vec2::ZERO;
        let value = &mut self.latch.pending.0[action];
        if carry && held && !value.held {
            value.held = true;
            value.axis = axis;
            self.latch.carried[action] = true;
            self.frame_carried[action] = true;
            return;
        }
        let mut edges = value.update(held, axis);
        if edges.released > 0 {
            if std::mem::take(&mut self.latch.carried[action]) {
                value.edges.released -= 1;
            }
            if std::mem::take(&mut self.frame_carried[action]) {
                edges.released -= 1;
            }
        }
        self.frame_edges[action].pressed += edges.pressed;
        self.frame_edges[action].released += edges.released;
    }
}

impl Input {
    /// Expected value type for a remapping widget.
    pub fn action_kind(&self, id: ActionId) -> Option<ActionKind> {
        self.map.kind(id)
    }
}

impl Input {
    /// Give an external router sole ownership. Automatic platform and physical
    /// polling still updates focus but no longer consumes controller events.
    pub fn set_external_gamepads(&mut self, enabled: bool) {
        if self.external_gamepads == enabled {
            return;
        }
        self.external_gamepads = enabled;
        // The new source can reuse pad IDs without ever observing the old releases.
        self.blocked_buttons.clear();
        self.gamepads = None;
        self.gamepads_initialized = false;
        self.platform_gamepad = false;
        self.platform_actions.clear();
        self.next_platform_actions.clear();
        self.platform_controller = None;
        self.platform_context_changed = false;
        self.platform_held.fill(false);
        self.replayed_pads = gamepad::ReplayedPads::default();
        self.replayed_snapshots = gamepad::SnapshotPads::default();
        self.release_gamepad();
        self.controller_changed();
    }
}

#[test]
fn letting_go_of_command_in_a_mac_browser_releases_the_other_keys() {
    for (agent, mac) in [("(Macintosh)", true), ("(X11)", false)] {
        let mut input = Input {
            command_hides_releases: mac_user_agent(agent),
            ..Input::default()
        };
        input
            .load_actions(&DataPath::from_bytes(
                "command.json",
                br#"{"contexts":{"play":{"actions":{
                    "walk":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"KeyW"}
                    ]},
                    "sprint":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"ShiftLeft"}
                    ]},
                    "fire":{"kind":"button","bindings":[
                        {"device":"keyboard_mouse","control":"MouseLeft"}
                    ]}
                }}}}"#
                    .as_slice(),
                0,
            ))
            .unwrap();
        let [walk, sprint, fire] = ["walk", "sprint", "fire"].map(|name| input.action(name));
        for key in [KeyCode::ShiftLeft, KeyCode::KeyW] {
            input.queue_key(key, true);
        }
        input.feed_button(winit::event::MouseButton::Left, true, None);
        input.sample(FrameTime::default());
        input.queue_key(KeyCode::SuperLeft, true);
        input.sample(FrameTime::default());
        assert!(input.state().held(walk));
        // W goes up here, and a browser on a Mac does not say so.
        input.queue_key(KeyCode::SuperLeft, false);
        input.sample(FrameTime::default());
        assert_eq!(input.state().held(walk), !mac);
        assert_eq!(input.state().released(walk), u32::from(mac));
        assert!(input.state().held(sprint) && input.state().held(fire));
        if mac {
            input.queue_key(KeyCode::KeyW, true);
            input.sample(FrameTime::default());
            assert_eq!(input.state().pressed(walk), 1);

            input.queue_key(KeyCode::SuperLeft, true);
            input.queue_key(KeyCode::SuperRight, true);
            input.queue_key(KeyCode::SuperLeft, false);
            input.sample(FrameTime::default());
            assert!(input.state().held(walk));
            assert_eq!(input.state().released(walk), 0);
            input.queue_key(KeyCode::SuperRight, false);
            input.sample(FrameTime::default());
            assert_eq!(input.state().released(walk), 1);
        }
    }
}

#[test]
fn androids_back_acts_as_escape() {
    use ElementState::{Pressed, Released};
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "back.json",
            br#"{"contexts":{"menu":{"actions":{
                "close":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"Escape"}
                ]},
                "back":{"kind":"button","bindings":[
                    {"device":"keyboard_mouse","control":"BrowserBack"}
                ]}
            }}}}"#
                .as_slice(),
            0,
        ))
        .unwrap();
    let close = input.action("close");
    let back = Key::Named(NamedKey::BrowserBack);
    let android = PhysicalKey::Unidentified(NativeKeyCode::Android(4));
    let linux = PhysicalKey::Unidentified(NativeKeyCode::Xkb(158));

    // A window key event has private fields, so feed its parts.
    input.queue_keyboard_input(linux, &back, Pressed, false);
    input.queue_keyboard_input(android, &Key::Named(NamedKey::GoHome), Pressed, false);
    input.queue_keyboard_input(android, &back, Pressed, true);
    input.queue_keyboard_input(
        PhysicalKey::Code(KeyCode::BrowserBack),
        &back,
        Pressed,
        false,
    );
    input.sample(FrameTime::default());
    assert_eq!(input.state().pressed(close), 0);
    assert_eq!(input.state().pressed(input.action("back")), 1);

    input.queue_keyboard_input(android, &back, Pressed, false);
    input.sample(FrameTime::default());
    assert_eq!(input.state().pressed(close), 1);
    input.queue_keyboard_input(android, &back, Released, false);
    input.sample(FrameTime::default());
    assert_eq!(input.state().released(close), 1);
}
