//! Multi-touch points, per-frame gestures and on-screen controls.
//!
//! [`TouchPoint`] tracks every finger the window reports, in physical and logical pixels,
//! with its start position and time and the control that captured it. [`Gesture`] turns
//! consecutive frames of touches into taps, drags, long presses and pinches, and
//! [`TouchControls`] maps buttons, sticks and drag pads on the screen onto ordinary input
//! actions, so a game reads them the way it reads keys and gamepads.
//!
//! Gestures are computed when [`Input::sample`] publishes a frame, from the touches queued
//! since the previous frame and that frame's [`amper_client_core::FrameTime`]. They are
//! therefore deterministic for the same events and frame times, and a long press or a tap
//! is reported on the first frame that sees it.

use super::{ActionId, DeadZone, DeviceClass, Handoff, Input, MAX_ACTIONS, Vec2};
use winit::event::{MouseButton, TouchPhase};

/// Movement, in logical pixels, that keeps a touch still enough to tap or long press.
pub const TAP_SLOP: f32 = 10.0;

/// Longest touch, in seconds, that still counts as a tap: a slower press is not one.
pub const TAP_MAX_SECONDS: f64 = 0.35;

/// Movement, in logical pixels, past which a touch is a drag rather than a tap or long
/// press.
pub const DRAG_SLOP: f32 = 10.0;

/// How long, in seconds, a still touch must be held for a long press.
pub const LONG_PRESS_SECONDS: f64 = 0.5;

/// A small distance that keeps a pinch's starting span from dividing by almost zero.
const MIN_PINCH_SPAN: f32 = 8.0;

/// One finger the window reports, in physical and logical window pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchPoint {
    /// The window's touch id, stable from [`TouchPhase::Started`] to its release.
    pub id: u64,
    /// The current position in physical window pixels.
    pub position: Vec2,
    /// The current position in logical pixels: `position` divided by the scale factor.
    pub logical: Vec2,
    /// Where the finger went down, in physical window pixels.
    pub start: Vec2,
    /// Where the finger went down, in logical pixels.
    pub start_logical: Vec2,
    /// The input clock, in seconds, when the finger went down.
    pub start_time: f64,
    /// The last event for this finger: `Started` until it moves, `Moved` while it is
    /// down, and `Ended` or `Cancelled` in [`Input::touches_ended`].
    pub phase: TouchPhase,
    /// The on-screen control tracking this finger, if one captured it.
    pub control: Option<TouchControlId>,
    /// Whether the finger has moved past [`DRAG_SLOP`]: such a finger is a drag, not a tap.
    pub dragged: bool,
    /// Whether this finger's long press has already been reported.
    pub long_pressed: bool,
}

impl TouchPoint {
    /// How far the finger has travelled from where it went down, in logical pixels.
    pub fn delta(&self) -> Vec2 {
        self.logical - self.start_logical
    }
}

/// A gesture recognized on the frame it is reported. Positions and distances are in
/// logical pixels, with the origin at the screen's top-left corner and y growing down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    /// A finger went down and up within [`TAP_MAX_SECONDS`] without passing [`TAP_SLOP`].
    /// Reported once, on the frame its release is seen.
    Tap {
        /// Touch contact ID of the finger that lifted.
        id: u64,
        /// Where the finger lifted.
        position: Vec2,
    },
    /// A finger stayed within [`TAP_SLOP`] for [`LONG_PRESS_SECONDS`]. Reported once.
    LongPress {
        /// Touch contact ID of the held finger.
        id: u64,
        /// Finger location in logical pixels.
        position: Vec2,
    },
    /// A finger past [`DRAG_SLOP`] from where it went down. Reported every frame while it
    /// stays down and on the frame it lifts, so a game can follow its current position.
    Drag {
        /// Touch contact ID of the dragging finger.
        id: u64,
        /// Where the finger went down.
        start: Vec2,
        /// Where it is now.
        current: Vec2,
        /// `current - start`.
        delta: Vec2,
    },
    /// Reports the scale and midpoint each frame while both fingers are tracked.
    Pinch {
        /// Current span divided by starting span, each measured with an eight-logical-pixel minimum.
        /// A scale factor change rescales the stored starting span without reapplying that minimum.
        scale: f32,
        /// Midpoint in logical pixels.
        centre: Vec2,
    },
}

/// A control in a [`TouchControls`] set.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct TouchControlId(
    /// Numeric identifier within the control set.
    pub u32,
);

/// A screen edge a control can be anchored to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ScreenEdge {
    /// Measure inward to the right from the left edge.
    Left,
    /// Measure inward to the left from the right edge.
    Right,
    /// Measure downward from the top.
    Top,
    /// Measure upward from the bottom.
    Bottom,
}

/// Where a control's centre sits, in logical pixels. Anchored controls follow the screen
/// size set with [`TouchControls::set_screen`], such as a stick at the bottom-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlAnchor {
    /// A fixed point, in logical pixels from the screen's top-left corner.
    Point(
        /// Control centre in logical pixels from the top left.
        Vec2,
    ),
    /// A point measured from a screen edge: `margin` logical pixels inward from the edge,
    /// and `along` logical pixels from its start corner (the top for a side edge, the left
    /// for a top or bottom one).
    Edge {
        /// Screen boundary used as the reference.
        edge: ScreenEdge,
        /// Inward offset in logical pixels.
        margin: f32,
        /// Logical pixels down a side or rightward along the top or bottom.
        along: f32,
    },
}

impl ControlAnchor {
    /// The anchor's point for a screen of `screen` logical pixels.
    pub fn point(self, screen: Vec2) -> Vec2 {
        match self {
            Self::Point(point) => point,
            Self::Edge {
                edge,
                margin,
                along,
            } => match edge {
                ScreenEdge::Left => Vec2::new(margin, along),
                ScreenEdge::Right => Vec2::new(screen.x - margin, along),
                ScreenEdge::Top => Vec2::new(along, margin),
                ScreenEdge::Bottom => Vec2::new(along, screen.y - margin),
            },
        }
    }
}

/// The shape of a control's touch area, centred on its anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ControlShape {
    /// A rectangle, with its size in logical pixels.
    Rect(
        /// Full width and height in logical pixels.
        Vec2,
    ),
    /// A circle, with its radius in logical pixels.
    Circle(
        /// Distance from centre to rim in logical pixels.
        f32,
    ),
}

/// Where a control can be touched: a shape centred on an anchor, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlArea {
    /// Hit-test geometry around the centre.
    pub shape: ControlShape,
    /// Placement of the centre relative to the screen.
    pub anchor: ControlAnchor,
}

impl ControlArea {
    /// A rectangle of `size` logical pixels centred on `centre`.
    pub fn rect(centre: Vec2, size: Vec2) -> Self {
        Self {
            shape: ControlShape::Rect(Vec2::new(size.x.max(0.0), size.y.max(0.0))),
            anchor: ControlAnchor::Point(centre),
        }
    }

    /// A circle of `radius` logical pixels centred on `centre`.
    pub fn circle(centre: Vec2, radius: f32) -> Self {
        Self {
            shape: ControlShape::Circle(radius.max(0.0)),
            anchor: ControlAnchor::Point(centre),
        }
    }

    /// A rectangle of `size` logical pixels centred on an anchored point.
    pub fn rect_at(anchor: ControlAnchor, size: Vec2) -> Self {
        Self {
            shape: ControlShape::Rect(Vec2::new(size.x.max(0.0), size.y.max(0.0))),
            anchor,
        }
    }

    /// A circle of `radius` logical pixels centred on an anchored point.
    pub fn circle_at(anchor: ControlAnchor, radius: f32) -> Self {
        Self {
            shape: ControlShape::Circle(radius.max(0.0)),
            anchor,
        }
    }

    /// The control's centre for a screen of `screen` logical pixels.
    pub fn centre(&self, screen: Vec2) -> Vec2 {
        self.anchor.point(screen)
    }

    /// Whether `point` logical pixels from the top-left corner touches the control.
    fn contains(&self, screen: Vec2, point: Vec2) -> bool {
        let centre = self.centre(screen);
        match self.shape {
            ControlShape::Rect(size) => {
                let offset = (point - centre).abs();
                offset.x <= size.x * 0.5 && offset.y <= size.y * 0.5
            }
            ControlShape::Circle(radius) => point.distance_squared(centre) <= radius * radius,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// Pressed while a finger is on it, until the finger lifts.
    Button,
    /// A virtual stick: its value is the finger's offset from the centre, in units of
    /// `radius`, with `dead_zone` applied.
    Stick { radius: f32, dead_zone: DeadZone },
    /// A drag pad: its value is the finger's raw travel since it went down, in logical
    /// pixels; its action value is that travel in units of `radius`, clamped to 1.
    DragPad { radius: f32 },
}

#[derive(Clone, Debug)]
struct Control {
    id: TouchControlId,
    action: ActionId,
    area: ControlArea,
    kind: Kind,
    /// The finger this control captured, until it lifts.
    touch: Option<u64>,
    /// Where the capturing finger went down, in logical pixels.
    origin: Vec2,
    /// The finger's travel from the centre (stick) or origin (drag pad), logical pixels.
    value: Vec2,
    /// The value published to the action this frame.
    axis: Vec2,
}

/// The value of one control on the current frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TouchControlState {
    /// The finger the control captured, if any.
    pub touch: Option<u64>,
    /// Whether the control is being pressed or deflected past its dead zone.
    pub active: bool,
    /// The finger's travel from the stick's centre or the drag pad's origin, in logical
    /// pixels. Zero for a button.
    pub value: Vec2,
    /// The value the control published to its action, on the action's scale of -1 to 1.
    /// A button publishes one unit of x while held.
    pub axis: Vec2,
}

/// On-screen controls mapped onto [actions](ActionId): buttons, virtual sticks and drag
/// pads in logical pixels.
///
/// A finger that goes down inside a control's area is captured by it until it lifts; a
/// control keeps its first finger, and a finger no control captured falls through to the
/// touch list, gestures and (by default) the emulated mouse pointer. Control values are
/// published through the action system, so a game reads a button like a key and a stick
/// like a gamepad stick; a control only drives an action whose context is active, and
/// while that context is off it captures no new finger.
///
/// When control areas overlap, the one added first captures. A captured finger reports no
/// [gesture](Gesture), so a stick drag does not also pan a camera. Control areas and values
/// are in logical pixels: set the screen size with
/// [`set_screen`](Self::set_screen) for [anchored](ControlAnchor::Edge) controls, and the
/// scale factor on [`Input`] for touch positions.
#[derive(Clone, Debug)]
pub struct TouchControls {
    controls: Vec<Control>,
    screen: Vec2,
}

impl Default for TouchControls {
    fn default() -> Self {
        Self::new()
    }
}

impl TouchControls {
    /// Starts with no controls and a zero-sized screen until [`Self::set_screen`] is called.
    pub fn new() -> Self {
        Self {
            controls: Vec::new(),
            screen: Vec2::ZERO,
        }
    }

    /// The screen size anchored controls are placed against, in logical pixels.
    pub fn screen(&self) -> Vec2 {
        self.screen
    }

    /// Set the screen size, in logical pixels, that anchored controls are placed against.
    /// Call it on resize; it takes effect on the next [`Input::sample`].
    pub fn set_screen(&mut self, logical: Vec2) {
        self.screen = Vec2::new(logical.x.max(0.0), logical.y.max(0.0));
    }

    /// Add a button that presses `action` while a finger is on it.
    pub fn button(&mut self, action: ActionId, area: ControlArea) -> TouchControlId {
        self.push(action, area, Kind::Button)
    }

    /// Add a virtual stick whose offset from `centre`, in units of `radius`, drives
    /// `action`'s two axes through `dead_zone`.
    pub fn stick(
        &mut self,
        action: ActionId,
        area: ControlArea,
        radius: f32,
        dead_zone: DeadZone,
    ) -> TouchControlId {
        let dead_zone = DeadZone {
            inner: dead_zone.inner.max(0.0),
            outer: dead_zone.outer.max(dead_zone.inner + f32::EPSILON),
        };
        self.push(
            action,
            area,
            Kind::Stick {
                radius: radius.max(f32::EPSILON),
                dead_zone,
            },
        )
    }

    /// Add a drag pad: the finger's raw travel since it went down is in
    /// [`TouchControlState::value`], and `radius` logical pixels of travel maps onto one
    /// unit of `action`'s axes, clamped there.
    pub fn drag_pad(&mut self, action: ActionId, area: ControlArea, radius: f32) -> TouchControlId {
        self.push(
            action,
            area,
            Kind::DragPad {
                radius: radius.max(f32::EPSILON),
            },
        )
    }

    fn push(&mut self, action: ActionId, area: ControlArea, kind: Kind) -> TouchControlId {
        let id = TouchControlId(self.controls.len() as u32);
        self.controls.push(Control {
            id,
            action,
            area,
            kind,
            touch: None,
            origin: Vec2::ZERO,
            value: Vec2::ZERO,
            axis: Vec2::ZERO,
        });
        id
    }

    /// The number of controls.
    pub fn len(&self) -> usize {
        self.controls.len()
    }

    /// Whether the set contains no controls, regardless of active touches.
    pub fn is_empty(&self) -> bool {
        self.controls.is_empty()
    }

    /// A control's current value, or `None` for an unknown id.
    pub fn state(&self, id: TouchControlId) -> Option<TouchControlState> {
        let control = self.controls.get(id.0 as usize)?;
        Some(TouchControlState {
            touch: control.touch,
            active: control.axis != Vec2::ZERO,
            value: control.value,
            axis: control.axis,
        })
    }

    /// Give the finger `id`, which went down at `logical`, to the first free control whose
    /// area contains it and whose action is `usable`. Returns the control that captured it.
    pub(super) fn capture(
        &mut self,
        id: u64,
        logical: Vec2,
        usable: impl Fn(ActionId) -> bool,
    ) -> Option<TouchControlId> {
        let index = self.controls.iter().position(|control| {
            control.touch.is_none()
                && control.area.contains(self.screen, logical)
                && usable(control.action)
        })?;
        let control = &mut self.controls[index];
        control.touch = Some(id);
        control.origin = logical;
        control.value = match control.kind {
            Kind::Button | Kind::DragPad { .. } => Vec2::ZERO,
            Kind::Stick { .. } => logical - control.area.centre(self.screen),
        };
        let control_id = control.id;
        self.refresh(index);
        Some(control_id)
    }

    /// Let go of the finger `id`, if a control captured it.
    pub(super) fn release(&mut self, id: u64) {
        if let Some(index) = self
            .controls
            .iter()
            .position(|control| control.touch == Some(id))
        {
            let control = &mut self.controls[index];
            control.touch = None;
            control.value = Vec2::ZERO;
            control.axis = Vec2::ZERO;
        }
    }

    /// Follow the captured fingers in `points` to their current positions.
    pub(super) fn update(&mut self, points: &[TouchPoint]) {
        for index in 0..self.controls.len() {
            let Some(id) = self.controls[index].touch else {
                continue;
            };
            if let Some(point) = points.iter().find(|point| point.id == id) {
                let origin = self.controls[index].origin;
                let centre = self.controls[index].area.centre(self.screen);
                self.controls[index].value = match self.controls[index].kind {
                    Kind::Button => Vec2::ZERO,
                    Kind::Stick { .. } => point.logical - centre,
                    Kind::DragPad { .. } => point.logical - origin,
                };
                self.refresh(index);
            }
        }
    }

    fn refresh(&mut self, index: usize) {
        let control = &mut self.controls[index];
        control.axis = match control.kind {
            Kind::Button => {
                if control.touch.is_some() {
                    Vec2::X
                } else {
                    Vec2::ZERO
                }
            }
            Kind::Stick { radius, dead_zone } => {
                if control.touch.is_some() {
                    dead_zone.apply((control.value / radius).clamp_length_max(1.0))
                } else {
                    Vec2::ZERO
                }
            }
            Kind::DragPad { radius } => {
                if control.touch.is_some() {
                    (control.value / radius).clamp_length_max(1.0)
                } else {
                    Vec2::ZERO
                }
            }
        };
    }

    /// Add each control's axis to `values`, indexed by action.
    pub(super) fn actions(&self, values: &mut [Vec2; MAX_ACTIONS]) {
        for control in &self.controls {
            if let Some(value) = values.get_mut(control.action.0 as usize) {
                *value += control.axis;
            }
        }
    }

    /// Drop every capture and value, as when input stops being accepted.
    pub(super) fn reset(&mut self) {
        for control in &mut self.controls {
            control.touch = None;
            control.value = Vec2::ZERO;
            control.axis = Vec2::ZERO;
        }
    }
}

/// The pair of fingers a pinch is measured between, and their span when it formed.
#[derive(Clone, Copy)]
pub(super) struct Pinch {
    ids: (u64, u64),
    span: f32,
}

impl Input {
    /// Set the logical-to-physical pixel ratio used for touch positions and control
    /// areas. The window's scale factor events keep it current; a scripted or headless
    /// client sets it itself. 1.0 until set.
    pub fn set_scale_factor(&mut self, scale: f32) {
        if scale > 0.0 && scale.is_finite() && self.scale != scale {
            if let Some(pinch) = &mut self.pinch {
                pinch.span *= self.scale / scale;
            }
            self.scale = scale;
            self.mouse = None;
            for event in self
                .pointer_events
                .iter_mut()
                .chain(&mut self.pending_pointer_events)
            {
                if let Some(point) = &mut event.touch {
                    point.logical = point.position / scale;
                    point.start_logical = point.start / scale;
                }
            }
            for points in [
                &mut self.touches,
                &mut self.pending_started,
                &mut self.pending_ended,
                &mut self.started,
                &mut self.ended,
            ] {
                for point in points {
                    point.logical = point.position / scale;
                    point.start_logical = point.start / scale;
                }
            }
            for control in self.controls.iter_mut().flat_map(|set| &mut set.controls) {
                if let Some(point) = self.touches.iter().find(|p| control.touch == Some(p.id)) {
                    control.origin = point.start_logical;
                }
            }
        }
    }

    /// Physical pixels per logical pixel used for touch coordinates.
    pub fn scale_factor(&self) -> f32 {
        self.scale
    }

    /// Whether the first finger not captured by a control emulates the mouse pointer and
    /// its left button. True until turned off.
    pub fn touch_mouse_emulation(&self) -> bool {
        self.mouse_emulation
    }

    /// Turn the first-finger mouse emulation on or off. A game that handles touches
    /// itself turns it off; turning it off lets go of a button the pointer holds.
    pub fn set_touch_mouse_emulation(&mut self, enabled: bool) {
        if self.mouse_emulation == enabled {
            return;
        }
        self.mouse_emulation = enabled;
        if !enabled && self.pointer.take().is_some() {
            self.feed_button(MouseButton::Left, false, None);
        }
    }

    /// Every finger down right now, in the order they went down.
    pub fn touches(&self) -> impl Iterator<Item = &TouchPoint> {
        self.touches.iter().filter(|_| !self.latch.captured)
    }

    /// The finger with this window id, if it is down.
    pub fn touch(&self, id: u64) -> Option<&TouchPoint> {
        self.touches().find(|point| point.id == id)
    }

    /// The finger that stands in for the mouse, from the frame it goes down to the frame it
    /// lifts. `None` for a mouse, and for a finger on an on-screen control.
    pub fn pointer_touch(&self) -> Option<&TouchPoint> {
        if let Some(id) = self.pointer {
            return self.touch(id);
        }
        // It lifted since the previous frame and left the cursor where it was.
        self.ended.iter().rev().find(|point| {
            self.mouse_emulation
                && point.control.is_none()
                && self.cursor.pixels == Some(point.position)
        })
    }

    /// The fingers that went down since the previous frame.
    pub fn touches_started(&self) -> &[TouchPoint] {
        &self.started
    }

    /// The fingers that lifted or were cancelled since the previous frame.
    pub fn touches_ended(&self) -> &[TouchPoint] {
        &self.ended
    }

    /// The gestures recognized on this frame.
    pub fn gestures(&self) -> &[Gesture] {
        &self.gestures
    }

    /// The on-screen controls, when the game set any.
    pub fn touch_controls(&self) -> Option<&TouchControls> {
        self.controls.as_ref()
    }

    /// Borrows the installed control set for changes, or yields `None` if absent.
    pub fn touch_controls_mut(&mut self) -> Option<&mut TouchControls> {
        self.controls.as_mut()
    }

    /// Install a set of on-screen controls, or `None` to remove them. Removing or replacing
    /// them releases the actions they held; a finger already down is not captured.
    pub fn set_touch_controls(&mut self, controls: Option<TouchControls>) {
        self.controls = controls.map(|mut controls| {
            controls.reset();
            controls
        });
        self.publish_touch_controls();
    }

    /// Feed one touch transition in physical window pixels, for a window adapter that
    /// reads touches itself and for scripted input. Ignored while input is not accepted.
    pub fn queue_touch(&mut self, id: u64, phase: TouchPhase, position: Vec2) {
        if !self.accepting_input() {
            return;
        }
        let logical = self.to_logical(position);
        match phase {
            TouchPhase::Started => self.begin_touch(id, position, logical),
            TouchPhase::Moved => self.move_touch(id, position, logical),
            TouchPhase::Ended | TouchPhase::Cancelled => {
                self.end_touch(id, position, logical, phase);
            }
        }
    }

    fn to_logical(&self, position: Vec2) -> Vec2 {
        if self.scale > 0.0 {
            position / self.scale
        } else {
            position
        }
    }

    fn begin_touch(&mut self, id: u64, position: Vec2, logical: Vec2) {
        if self.touches.iter().any(|point| point.id == id) {
            // A start for a finger already down: the old one never lifted.
            self.end_touch(id, position, logical, TouchPhase::Cancelled);
        }
        // A control whose context is off leaves the finger to what lies over it, such as a menu.
        // One without an action in the map is read through its state alone and always works.
        let map = &self.map;
        let usable =
            |action: ActionId| map.kind(action).is_none() || map.action_active(action.0 as usize);
        let control = self
            .controls
            .as_mut()
            .and_then(|controls| controls.capture(id, logical, usable));
        let point = TouchPoint {
            id,
            position,
            logical,
            start: position,
            start_logical: logical,
            start_time: self.now,
            phase: TouchPhase::Started,
            control,
            dragged: false,
            long_pressed: false,
        };
        self.touches.push(point);
        self.pending_started.push(point);
        if control.is_some() {
            self.publish_touch_controls();
        }
        if control.is_none() && self.mouse_emulation && self.pointer.is_none() {
            self.pointer = Some(id);
        }
        if self.pointer == Some(id) {
            self.cursor.pixels = Some(position);
            self.feed_button(MouseButton::Left, true, Some(point));
        }
        self.device = if self.pointer == Some(id) {
            // The finger that stands in for the mouse reports what it did before
            // multi-touch, so games that read the device class keep their behaviour.
            DeviceClass::KeyboardMouse
        } else {
            DeviceClass::Touch
        };
    }

    fn move_touch(&mut self, id: u64, position: Vec2, logical: Vec2) {
        let Some(index) = self.touches.iter().position(|point| point.id == id) else {
            return;
        };
        let point = &mut self.touches[index];
        point.position = position;
        point.logical = logical;
        point.phase = TouchPhase::Moved;
        point.dragged |= point.delta().length_squared() > DRAG_SLOP * DRAG_SLOP;
        if self.pointer == Some(id) {
            self.cursor.pixels = Some(position);
            self.pending_pointer_events.push(super::PointerEvent {
                position: self.cursor.pixels,
                touch: Some(*point),
                button: None,
            });
        }
        self.device = if self.pointer == Some(id) {
            // The finger that stands in for the mouse reports what it did before
            // multi-touch, so games that read the device class keep their behaviour.
            DeviceClass::KeyboardMouse
        } else {
            DeviceClass::Touch
        };
    }

    fn end_touch(&mut self, id: u64, position: Vec2, logical: Vec2, phase: TouchPhase) {
        let Some(index) = self.touches.iter().position(|point| point.id == id) else {
            return;
        };
        // The next contact can reuse this ID before the next sample.
        if self
            .pinch
            .is_some_and(|pinch| pinch.ids.0 == id || pinch.ids.1 == id)
        {
            self.pinch = None;
        }
        let mut point = self.touches.remove(index);
        point.position = position;
        point.logical = logical;
        point.phase = phase;
        point.dragged |= point.delta().length_squared() > DRAG_SLOP * DRAG_SLOP;
        self.pending_ended.push(point);
        let emulated = self.pointer == Some(id);
        if emulated {
            self.pointer = None;
            self.cursor.pixels = (phase != TouchPhase::Cancelled).then_some(position);
            self.feed_button(MouseButton::Left, false, Some(point));
        }
        if point.control.is_some()
            && let Some(controls) = self.controls.as_mut()
        {
            controls.release(id);
            self.publish_touch_controls();
        }
        self.device = if emulated {
            DeviceClass::KeyboardMouse
        } else {
            DeviceClass::Touch
        };
    }

    /// Publish the controls' current values into the action system, releasing actions
    /// whose controls went away and pressing those whose controls just engaged.
    pub(super) fn publish_touch_controls(&mut self) {
        let mut next = [Vec2::ZERO; MAX_ACTIONS];
        if let Some(controls) = &self.controls {
            controls.actions(&mut next);
        }
        for index in 0..self.map.len() {
            let held = next[index] != Vec2::ZERO;
            let active = self.map.action_active(index);
            let mut carry = false;
            if !held {
                self.touch_parked[index] = false;
            } else if !active {
                self.touch_parked[index] = true;
            } else if self.touch_parked[index] && self.map.handoff(index) == Some(Handoff::Carry) {
                self.touch_parked[index] = false;
                carry = true;
            }
            let value = if active && !self.touch_parked[index] {
                next[index].clamp_length_max(1.0)
            } else {
                Vec2::ZERO
            };
            if value != self.touch_axis[index] {
                self.touch_axis[index] = value;
                self.resolve_action(index, carry);
            }
        }
    }

    /// Recompute the per-frame touch lists and gestures, and follow any captured fingers.
    pub(super) fn sample_touches(&mut self) {
        std::mem::swap(&mut self.started, &mut self.pending_started);
        self.pending_started.clear();
        std::mem::swap(&mut self.ended, &mut self.pending_ended);
        self.pending_ended.clear();
        self.track_gestures();
        if let Some(controls) = self.controls.as_mut() {
            controls.update(&self.touches);
            self.publish_touch_controls();
        }
    }

    fn track_gestures(&mut self) {
        self.gestures.clear();
        // A captured finger belongs to its control: it reports gestures of its own only
        // through the control's value.
        for point in &mut self.touches {
            if point.control.is_some() {
                continue;
            }
            if !point.long_pressed
                && !point.dragged
                && point.delta().length_squared() <= TAP_SLOP * TAP_SLOP
                && self.now - point.start_time >= LONG_PRESS_SECONDS
            {
                point.long_pressed = true;
                self.gestures.push(Gesture::LongPress {
                    id: point.id,
                    position: point.logical,
                });
            }
            if point.dragged {
                self.gestures.push(Gesture::Drag {
                    id: point.id,
                    start: point.start_logical,
                    current: point.logical,
                    delta: point.delta(),
                });
            }
        }
        for point in &self.ended {
            if point.control.is_some() || point.phase == TouchPhase::Cancelled {
                continue;
            }
            let still = !point.dragged && point.delta().length_squared() <= TAP_SLOP * TAP_SLOP;
            if point.dragged {
                // The drag's last position, on the frame the finger lifts.
                self.gestures.push(Gesture::Drag {
                    id: point.id,
                    start: point.start_logical,
                    current: point.logical,
                    delta: point.delta(),
                });
            }
            if still && self.now - point.start_time <= TAP_MAX_SECONDS {
                self.gestures.push(Gesture::Tap {
                    id: point.id,
                    position: point.logical,
                });
            }
        }
        let mut first = None;
        let mut second = None;
        for point in &self.touches {
            if point.control.is_some() {
                continue;
            }
            if first.is_none() {
                first = Some((point.id, point.logical));
            } else {
                second = Some((point.id, point.logical));
                break;
            }
        }
        match (first, second) {
            (Some((first_id, first_position)), Some((second_id, second_position))) => {
                let ids = (first_id, second_id);
                let span = first_position.distance(second_position).max(MIN_PINCH_SPAN);
                let pinch = match self.pinch {
                    Some(pinch) if pinch.ids == ids => pinch,
                    _ => {
                        let pinch = Pinch { ids, span };
                        self.pinch = Some(pinch);
                        pinch
                    }
                };
                self.gestures.push(Gesture::Pinch {
                    scale: span / pinch.span,
                    centre: (first_position + second_position) * 0.5,
                });
            }
            _ => self.pinch = None,
        }
    }
}

#[test]
fn density_change_rebases_active_touches() {
    let mut input = Input::default();
    input.set_scale_factor(2.);
    input.queue_touch(7, TouchPhase::Started, Vec2::splat(80.));
    input.queue_touch(7, TouchPhase::Moved, Vec2::splat(100.));
    input.set_scale_factor(4.);
    input.sample_touches();
    let point = input.touches().next().unwrap();
    assert_eq!(point.logical, Vec2::splat(25.));
    assert_eq!(point.start_logical, Vec2::splat(20.));
    assert_eq!(input.touches_started()[0].logical, point.start_logical);
}

#[test]
fn a_density_change_does_not_move_a_held_drag_pad() {
    let mut input = Input::default();
    input.set_scale_factor(2.);
    let mut controls = TouchControls::new();
    let area = ControlArea::circle(Vec2::splat(100.), 80.);
    let pad = controls.drag_pad(ActionId(0), area, 100.);
    input.set_touch_controls(Some(controls));
    let state = |input: &Input| input.touch_controls().unwrap().state(pad).unwrap();
    input.queue_touch(7, TouchPhase::Started, Vec2::splat(200.));
    input.queue_touch(7, TouchPhase::Moved, Vec2::splat(220.));
    input.sample_touches();
    assert_eq!(state(&input).value, Vec2::splat(10.));
    input.set_scale_factor(4.);
    input.sample_touches();
    // The same 20 pixels are half as many points now.
    assert_eq!(state(&input).value, Vec2::splat(5.));
    assert_eq!(state(&input).axis, Vec2::splat(0.05));
}

#[test]
fn a_density_change_leaves_a_resting_finger_at_exactly_nothing() {
    for scale in [3., 1.1, 0.7] {
        let mut input = Input::default();
        let mut controls = TouchControls::new();
        let area = ControlArea::circle(Vec2::splat(100.), 80.);
        let pad = controls.drag_pad(ActionId(0), area, 100.);
        input.set_touch_controls(Some(controls));
        input.queue_touch(7, TouchPhase::Started, Vec2::splat(100.));
        for scale in [scale, 1., scale] {
            input.set_scale_factor(scale);
            input.sample_touches();
            let state = input.touch_controls().unwrap().state(pad).unwrap();
            assert_eq!(state.axis, Vec2::ZERO, "at {scale}");
        }
    }
}
