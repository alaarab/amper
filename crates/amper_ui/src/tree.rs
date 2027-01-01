use crate::data::{SoundEvent, UiCue};
use crate::{
    Draw2d, LabelEffects, LabelOutline, LabelShadow, LayerName, Model, NodeRef, NodeView,
    Orientation, Quad, Rgba, SafeArea, ScreenId, TextRef, UiAction, UiScale, Widget, WorldUi,
    data::{Compiled, Compiler, Coordinates, FontStyle, Node, ScreenAssets, State, WidgetKind},
    draw::{Brush, Images, Mask, OnDemandImage, Paint, Rect, Renderer, Rotation, alpha, opaque},
    input::{Direction, ImeEdit, UiInput},
    model::Value,
    text::{Fit, FittedRun, Run, Text},
    world::TextEffect,
};
use amper_client_core::{DataPath, Error, FrameTime, IdMap, Sockets};
use amper_render::pipeline_stats::{FramePass, FrameUploads};
use amper_render::{FrameGpu, GpuCx, PassContributor, PassId, TargetId, WorldUiDepth, wgpu};
use arrayvec::ArrayString;
use glam::{Mat4, Vec2};
use std::{fmt::Write, ops::Range, time::Duration};
use taffy::{MaybeResolve, prelude::*};
use unicode_segmentation::UnicodeSegmentation;

// The `dev` tools are children of this module, so they reach its private types, in files
// beside it.
#[cfg(feature = "dev")]
#[path = "inspect.rs"]
mod inspect;
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
#[path = "reload.rs"]
mod reload;
#[cfg(feature = "dev")]
pub use inspect::NodeInfo;
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
pub use reload::{RELOAD_QUIET, UiReload};

const MAX_ROWS: usize = 2048;
const MAX_ACTIONS: usize = 128;
const CLIPBOARD_CAPACITY: usize = 1024;
/// The most text a field holds, in bytes.
pub(crate) const FIELD_LIMIT: usize = CLIPBOARD_CAPACITY;
/// Horizontal space between a text field's edge and its text, in layout units.
const TEXT_INSET: f32 = 12.0;
/// Where a text outline draws the run again, in steps of its width.
const OUTLINE_STEPS: [(f32, f32); 8] = [
    (-1.0, -1.0),
    (0.0, -1.0),
    (1.0, -1.0),
    (-1.0, 0.0),
    (1.0, 0.0),
    (-1.0, 1.0),
    (0.0, 1.0),
    (1.0, 1.0),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Easing {
    #[default]
    Linear,
    EaseOut,
    EaseInOut,
}

impl Easing {
    fn apply(self, t: f32) -> f32 {
        match self {
            Self::Linear => t,
            Self::EaseOut => 1.0 - (1.0 - t).powi(3),
            Self::EaseInOut => t * t * (3.0 - 2.0 * t),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub opacity: f32,
    /// Offset in reference units.
    pub offset: Vec2,
    pub scale: f32,
    /// Clockwise degrees added to the style rotation.
    pub rotate: f32,
    pub tint: Rgba,
}

impl Motion {
    /// Add a clockwise rotation target in degrees.
    pub fn with_rotation(mut self, degrees: f32) -> Self {
        self.rotate = degrees;
        self
    }
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            offset: Vec2::ZERO,
            scale: 1.0,
            rotate: 0.0,
            tint: [1.0; 4],
        }
    }
}

#[derive(Clone, Copy)]
struct Tween {
    from: Motion,
    to: Motion,
    start: f64,
    duration: f32,
    easing: Easing,
}

impl Tween {
    fn sample(self, now: f64) -> Motion {
        let t = self.easing.apply(if self.duration > 0.0 {
            ((now - self.start) as f32 / self.duration).clamp(0.0, 1.0)
        } else {
            1.0
        });
        Motion {
            opacity: self.from.opacity + (self.to.opacity - self.from.opacity) * t,
            rotate: self.from.rotate + (self.to.rotate - self.from.rotate) * t,
            offset: self.from.offset.lerp(self.to.offset, t),
            scale: self.from.scale + (self.to.scale - self.from.scale) * t,
            tint: std::array::from_fn(|i| {
                self.from.tint[i] + (self.to.tint[i] - self.from.tint[i]) * t
            }),
        }
    }
}

/// What a pointer is doing to a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pointer {
    Away,
    Hover,
    Pressed,
}

/// Everything about a node's state that its look depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Face {
    focused: bool,
    selected: bool,
    pointer: Pointer,
    disabled: bool,
}

/// A node's colours in one state, before the placement's tint and opacity.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    background: Rgba,
    /// The far end of the background's gradient; the background itself when it is flat.
    gradient_to: Rgba,
    angle: f32,
    border: Rgba,
    colour: Rgba,
    tint: Rgba,
    /// The style state whose skin image is drawn; `None` is the style's own `image`.
    image: Option<State>,
    /// What a disabled node with no disabled look of its own fades to.
    dim: f32,
}

impl Look {
    /// The look a node has in `face`: its style, the state bound to it, the built-in hover
    /// and press shading for a control with no states of its own, then the first of the
    /// style's states that applies (disabled; pressed, else hover; focused; then selected).
    fn of(spec: &Node, face: Face, foreground: Option<Rgba>, bound: Option<Rgba>) -> Self {
        let visual = &spec.visual;
        let mut background = visual.background;
        let mut gradient_to = visual.gradient.map(|gradient| gradient.to);
        let angle = visual.gradient.map_or(180.0, |gradient| gradient.angle);
        if let Some(gradient) = visual.gradient {
            background = gradient.from;
        }
        let mut flat = |colour: Rgba, background: &mut Rgba| {
            *background = colour;
            gradient_to = None;
        };
        if let Some(selected) = visual.selected_background.filter(|_| face.selected) {
            flat(selected, &mut background);
        } else if face.selected {
            if let Some(ready) = visual.ready {
                flat(ready, &mut background);
            } else if background[3] == 0.0 && gradient_to.is_none() {
                // A style with states of its own says what selected looks like.
                if visual.state(State::Selected).is_none() {
                    background = [0.25, 0.21, 0.15, 0.7];
                }
            }
        } else if visual.ready.is_some() {
            flat(visual.colour, &mut background);
        }
        let mut gradient_to = gradient_to.unwrap_or(background);
        if spec.kind.focusable() && face.pointer != Pointer::Away && !visual.skinned() {
            let blend = if face.pointer == Pointer::Pressed {
                0.24
            } else {
                0.13
            };
            for fill in [&mut background, &mut gradient_to] {
                for (channel, toward) in fill[..3].iter_mut().zip(visual.colour) {
                    *channel += (toward - *channel) * blend;
                }
            }
        }
        let mut look = Self {
            background,
            gradient_to,
            angle,
            border: visual.border,
            colour: foreground.unwrap_or(visual.colour),
            // A bound colour is the text colour of most nodes and the tint of a picture.
            tint: bound
                .filter(|_| {
                    matches!(
                        spec.kind,
                        WidgetKind::Image | WidgetKind::Icon | WidgetKind::Nine
                    )
                })
                .or(visual.tint)
                .unwrap_or([1.0; 4]),
            image: None,
            dim: if face.disabled { 0.45 } else { 1.0 },
        };
        let pointer: &[State] = match face.pointer {
            _ if face.disabled => &[State::Disabled],
            Pointer::Pressed => &[State::Pressed, State::Hover],
            Pointer::Hover => &[State::Hover],
            Pointer::Away => &[],
        };
        let applies = pointer
            .iter()
            .chain(face.focused.then_some(&State::Focused))
            .chain(face.selected.then_some(&State::Selected))
            .find_map(|&state| Some((state, visual.state(state)?)));
        if let Some((state, dress)) = applies {
            if let Some(gradient) = dress.gradient {
                look.background = gradient.from;
                look.gradient_to = gradient.to;
                look.angle = gradient.angle;
            } else if let Some(background) = dress.background {
                look.background = background;
                look.gradient_to = background;
            }
            look.border = dress.border.unwrap_or(look.border);
            look.colour = dress.colour.unwrap_or(look.colour);
            look.tint = dress.tint.unwrap_or(look.tint);
            if dress.image.is_some() {
                look.image = Some(state);
            }
            if state == State::Disabled {
                look.dim = 1.0;
            }
        }
        look
    }

    /// The name of the skin image this look draws.
    fn image<'a>(&self, spec: &'a Node) -> Option<&'a str> {
        match self.image {
            Some(state) => spec.visual.state(state)?.image.as_deref(),
            None => spec.visual.image.as_deref(),
        }
    }

    fn blend(self, to: Self, t: f32) -> Self {
        let mix = |a: Rgba, b: Rgba| std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t);
        Self {
            background: mix(self.background, to.background),
            gradient_to: mix(self.gradient_to, to.gradient_to),
            border: mix(self.border, to.border),
            colour: mix(self.colour, to.colour),
            tint: mix(self.tint, to.tint),
            dim: self.dim + (to.dim - self.dim) * t,
            ..to
        }
    }
}

/// A change of state under way: the look the node had when it changed, blending to the
/// look of its new state.
#[derive(Clone, Copy)]
struct Fade {
    from: Look,
    start: f64,
    seconds: f32,
    easing: Easing,
}

impl Fade {
    /// How far the change has come, 0 to 1.
    fn progress(self, now: f64) -> f32 {
        self.easing
            .apply(((now - self.start) as f32 / self.seconds).clamp(0.0, 1.0))
    }
}

/// Measurement plumbing for headless UI atlas tests.
#[doc(hidden)]
#[cfg(feature = "dev")]
#[derive(Debug)]
pub struct AtlasUsage {
    /// Texture payload in bytes, excluding driver padding.
    pub bytes: u64,
    /// Number of allocated array layers, including unused layers.
    pub layers: u32,
    /// Exclusive right and bottom edges including gutters, indexed by layer.
    pub occupied: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct UiStats {
    pub layout_passes: usize,
    pub quads: usize,
    pub draws: usize,
    pub cpu: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RowKey {
    Position(usize),
    Model(u64),
}

struct Row {
    key: RowKey,
    node: usize,
    seen: u64,
    next: Option<usize>,
}

/// Keep both UTF-8 and UTF-16 offsets identical in the canvas and HTML input.
pub(crate) fn single_line(value: &str) -> std::borrow::Cow<'_, str> {
    let breaks = [
        '\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    if !value.contains(breaks) {
        return value.into();
    }
    value
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\u{b}' | '\u{c}' => ' ',
            '\u{85}' => '\u{a0}',
            '\u{2028}' | '\u{2029}' => '\u{2002}',
            _ => c,
        })
        .collect::<String>()
        .into()
}

/// Map queued DOM snapshots to the accepted bytes until exchange corrects
/// the element. Only allocate when a browser insertion exceeds capacity.
#[cfg(any(test, target_arch = "wasm32", target_os = "ios"))]
#[derive(Default)]
pub(crate) struct BrowserBatch {
    rejected: Vec<bool>,
    selection: Option<Range<usize>>,
}

#[cfg(any(test, target_arch = "wasm32", target_os = "ios"))]
impl BrowserBatch {
    fn offset(&self, byte: usize) -> usize {
        byte - self
            .rejected
            .iter()
            .take(byte)
            .filter(|&&skip| skip)
            .count()
    }
}

#[derive(Default)]
struct Edit {
    rejected: bool,
    value: String,
    preedit: String,
    composition_cursor: Option<usize>,
    cursor: usize,
    anchor: usize,
    initialized: bool,
    writes: crate::model::TextWrites,
    /// Horizontal text offset in run units that keeps the caret inside the field.
    scroll: f32,
    history: History,
}

/// A field's text with its selection anchor and caret.
type EditState = (String, usize, usize);

/// The states an undo or redo shortcut returns to, oldest first.
#[derive(Clone, Default)]
struct History {
    undo: Vec<EditState>,
    redo: Vec<EditState>,
    /// The caret after the last edit, and whether that edit deleted. The next edit of the same
    /// kind at this place joins its step.
    run: Option<(usize, bool)>,
}

impl History {
    /// Older steps are forgotten, so a field holds at most this many copies of its text.
    const STEPS: usize = 64;
}

impl Edit {
    fn check_history(&mut self, writes: crate::model::TextWrites, password: bool) {
        if writes.resets != self.writes.resets || (password && writes.all != self.writes.all) {
            self.history = History::default();
        }
    }

    fn state(&self) -> EditState {
        (self.value.clone(), self.anchor, self.cursor)
    }

    /// Records the state before `range` is replaced with `text`. Typing makes one step a word,
    /// and a run of Backspace or Delete makes one step.
    fn remember(&mut self, range: &Range<usize>, text: &str) {
        let delete = text.is_empty();
        let single = |s: &str| s.graphemes(true).nth(1).is_none();
        let joins = match self.history.run {
            Some((at, true)) => {
                delete
                    && single(&self.value[range.clone()])
                    && (range.end == at || range.start == at)
            }
            Some((at, false)) => {
                let starts_word = !text.starts_with(char::is_whitespace)
                    && self.value[..range.start].ends_with(char::is_whitespace);
                !delete && range.is_empty() && range.start == at && single(text) && !starts_word
            }
            None => false,
        };
        if !joins {
            if self.history.undo.len() == History::STEPS {
                self.history.undo.remove(0);
            }
            let state = self.state();
            self.history.undo.push(state);
        }
        self.history.redo.clear();
        let one = if delete {
            single(&self.value[range.clone()])
        } else {
            single(text)
        };
        self.history.run = one.then_some((range.start + text.len(), delete));
    }

    /// Returns to the state before the last step, or to the one an undo left. Whether the
    /// value may have changed.
    fn step(&mut self, redo: bool) -> bool {
        let state = if redo {
            self.history.redo.pop()
        } else {
            self.history.undo.pop()
        };
        let Some(state) = state else {
            return false;
        };
        let current = self.state();
        if redo {
            self.history.undo.push(current);
        } else {
            self.history.redo.push(current);
        }
        self.history.run = None;
        (self.value, self.anchor, self.cursor) = state;
        self.preedit.clear();
        self.composition_cursor = None;
        self.rejected = false;
        true
    }

    /// Whether the committed value may have changed.
    fn input(&mut self, input: ImeEdit<'_>) -> bool {
        self.initialized = true;
        match input {
            ImeEdit::Commit(s) => self.insert(s),
            ImeEdit::Preedit(text, caret) => {
                self.preedit.clear();
                self.preedit.push_str(
                    &text[..text.floor_char_boundary(text.len().min(CLIPBOARD_CAPACITY))],
                );
                self.composition_cursor =
                    caret.map(|i| self.preedit.floor_char_boundary(i.min(self.preedit.len())));
                return false;
            }
            ImeEdit::Replace(s, start, end) => {
                if self.value == s {
                    self.preedit.clear();
                    self.composition_cursor = None;
                    self.anchor = s.floor_char_boundary(start.min(s.len()));
                    self.cursor = s.floor_char_boundary(end.min(s.len()));
                    return false;
                }
                self.replace(0..self.value.len(), s);
                self.anchor = self.value.floor_char_boundary(start.min(self.value.len()));
                self.cursor = self.value.floor_char_boundary(end.min(self.value.len()));
            }
            ImeEdit::Delete { backwards } => self.delete(backwards),
            ImeEdit::Move { direction, extend } => {
                let to = match direction {
                    Direction::Left if !extend && self.cursor != self.anchor => {
                        self.selection().start
                    }
                    Direction::Right if !extend && self.cursor != self.anchor => {
                        self.selection().end
                    }
                    Direction::Left => previous(&self.value, self.cursor),
                    Direction::Right => next(&self.value, self.cursor),
                    Direction::Up => 0,
                    Direction::Down => self.value.len(),
                };
                self.select(to, extend);
                return false;
            }
            ImeEdit::MoveWord { backwards, extend } => {
                let to = if backwards {
                    self.value[..self.cursor]
                        .unicode_word_indices()
                        .next_back()
                        .map_or(0, |(i, _)| i)
                } else {
                    self.value[self.cursor..]
                        .unicode_word_indices()
                        .next()
                        .map_or(self.value.len(), |(i, word)| self.cursor + i + word.len())
                };
                self.select(to, extend);
                return false;
            }
            ImeEdit::SelectAll => {
                self.anchor = 0;
                self.cursor = self.value.len();
                return false;
            }
        }
        true
    }

    fn display_index(&self, index: usize, password: bool) -> usize {
        if !password {
            return index;
        }
        let preedit_end = self.cursor + self.preedit.len();
        let count = if index <= self.cursor {
            self.value[..self.value.floor_char_boundary(index)]
                .chars()
                .count()
        } else {
            let before = self.value[..self.cursor].chars().count();
            if index <= preedit_end {
                before
                    + self.preedit[..self.preedit.floor_char_boundary(index - self.cursor)]
                        .chars()
                        .count()
            } else {
                let original = index - self.preedit.len();
                self.preedit.chars().count()
                    + self.value[..self.value.floor_char_boundary(original)]
                        .chars()
                        .count()
            }
        };
        count * '•'.len_utf8()
    }

    fn caret(&self) -> usize {
        self.cursor + self.composition_cursor.unwrap_or(self.preedit.len())
    }

    fn select(&mut self, cursor: usize, extend: bool) {
        self.cursor = cursor;
        if !extend {
            self.anchor = cursor;
        }
    }

    fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn insert(&mut self, text: &str) {
        self.replace(self.selection(), text);
    }

    /// Replaces `range`. An undo returns to the selection the player had, which can differ from it.
    fn replace(&mut self, range: Range<usize>, text: &str) {
        let room = CLIPBOARD_CAPACITY.saturating_sub(self.value.len() - range.len());
        let replacement = &text[..text.floor_char_boundary(room.min(text.len()))];
        self.rejected = replacement.len() != text.len();
        if self.value[range.clone()] != *replacement {
            self.remember(&range, replacement);
        }
        self.value.replace_range(range.clone(), replacement);
        self.select(range.start + replacement.len(), false);
        self.preedit.clear();
        self.composition_cursor = None;
    }

    fn delete(&mut self, backwards: bool) {
        let mut range = self.selection();
        if range.is_empty() {
            range = if backwards {
                previous(&self.value, self.cursor)..self.cursor
            } else {
                self.cursor..next(&self.value, self.cursor)
            };
        }
        self.replace(range, "");
    }
}

/// The start of the grapheme cluster before `position`: a base letter with its accents,
/// or an emoji with its modifiers, is one step for the caret and for Backspace.
fn previous(s: &str, position: usize) -> usize {
    s[..position]
        .grapheme_indices(true)
        .next_back()
        .map_or(0, |(i, _)| i)
}
/// The end of the grapheme cluster at `position`.
fn next(s: &str, position: usize) -> usize {
    s[position..]
        .graphemes(true)
        .next()
        .map_or(position, |cluster| position + cluster.len())
}

#[derive(Default)]
struct Feedback {
    previous: Option<u64>,
    changed: Option<f64>,
    shaken: Option<f64>,
    last_shake_request: Option<f64>,
    peak: f32,
}
impl Feedback {
    fn ghost(&self, drain: crate::data::Drain, value: f32, now: f64) -> f32 {
        let Some(start) = self.changed else {
            return value;
        };
        let t = (((now - start) as f32 - drain.delay) / drain.seconds).clamp(0., 1.);
        value + (self.peak - value).max(0.) * (1. - t)
    }
    fn shake(&mut self, now: f64) {
        if self
            .last_shake_request
            .replace(now)
            .is_none_or(|last| now - last >= f64::from(crate::SHAKE_SECONDS))
        {
            self.shaken = Some(now);
        }
    }
    fn observe(&mut self, spec: &Node, value: &Value, old: f32, new: f32, now: f64) {
        let key = match value {
            Value::Int(n) => *n as u64,
            Value::Float(n) => n.to_bits() as u64,
            Value::Bool(v) => u64::from(*v),
            Value::Text(t) => std::hash::BuildHasher::hash_one(
                &std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::new(),
                t,
            ),
            Value::List { .. } => return,
        };
        if self.previous.replace(key).is_some_and(|k| k != key) {
            if let Some(drain) = spec.drain {
                let old = old.clamp(0., 1.);
                self.peak = if new < old {
                    self.ghost(drain, old, now)
                } else {
                    new.clamp(0., 1.)
                };
            }
            self.changed = Some(now);
            self.shake(now);
        }
    }
    fn punch(&self, seconds: f32, now: f64) -> f32 {
        self.changed.map_or(0., |start| {
            (1. - ((now - start) as f32 / seconds).clamp(0., 1.)).powi(2)
        })
    }
}
/// Follow the same list scopes as Dom::sync. A keyed item can move between
/// layout and input, so resolve its key again before writing.
fn row_model<'a>(
    screen: &Screen,
    mut i: usize,
    root: &'a mut Model,
) -> Option<(&'a mut Model, usize)> {
    let instances = &screen.dom.instances;
    let index = instances[i].repeated?;
    loop {
        let parent = instances[i].parent?;
        let list = &instances[parent];
        if let Some(row) = list.rows.iter().find(|row| row.node == i) {
            let (owner, slot) = match screen.doc.nodes[list.def].list.as_ref()? {
                crate::data::Binding::Root(slot) => {
                    // A nested list may read the root even after its outer row vanished.
                    if list.repeated.is_some() {
                        row_model(screen, parent, root)?;
                    }
                    (root, *slot)
                }
                crate::data::Binding::Item(field) => {
                    let (owner, _) = row_model(screen, parent, root)?;
                    let slot = owner.find(&field.name)?;
                    (owner, slot)
                }
            };
            let Value::List { visible, items } = owner.value_mut(slot)? else {
                return None;
            };
            let items = &mut items[..*visible];
            let current = match row.key {
                RowKey::Position(_) => index,
                RowKey::Model(key)
                    if items.get(index).is_some_and(|item| item.key == Some(key)) =>
                {
                    index
                }
                RowKey::Model(key) => items.iter().position(|item| item.key == Some(key))?,
            };
            return Some((items.get_mut(current)?, current));
        }
        i = parent;
    }
}

struct Instance {
    feedback: Feedback,
    def: usize,
    id: NodeRef,
    node: NodeId,
    parent: Option<usize>,
    children: Range<usize>,
    rows: Vec<Row>,
    row_order: Vec<usize>,
    visible: bool,
    enabled: bool,
    selected: bool,
    position: [Option<f32>; 4],
    value: f32,
    repeated: Option<usize>,
    scroll: f32,
    threshold: f32,
    content_extent: f32,
    velocity: f32,
    measure_version: u64,
    measure: Vec2,
    /// The width its parents gave this wrapped text in the last layout, in layout units. `None`
    /// before that, or when the width comes from the text itself.
    box_width: Option<f32>,
    colour: Option<Rgba>,
    image: String,
    run: Run,
    fitted: Option<Box<FittedRun>>,
    text_metrics: Option<crate::TextMetrics>,
    #[cfg(feature = "dev")]
    reported: std::cell::Cell<u8>,
    edit: Option<Edit>,
    tile_override: Option<Option<f32>>,
    multiply_override: Option<bool>,
    rotation_override: Option<(f32, Vec2)>,
    mask_override: Option<Option<String>>,
    tween: Option<Tween>,
    /// The state the node was last painted in. None before its first paint.
    face: Option<Face>,
    fade: Option<Fade>,
    /// What bindings set in this instance's layout is out of date: a size class switch reset
    /// it to its node's look, or the window changed size or scale. Its next sync, however late
    /// (a hidden subtree is not synced), puts back bound positions and sizes and a list's
    /// height.
    stale: bool,
}

struct Dom {
    tab: u32,
    tree: TaffyTree<usize>,
    instances: Vec<Instance>,
    /// The instances of every node name, in the order they were made. An instance keeps its place and its
    /// node for as long as the tree lives, and a screen that loads again gets a new tree, so
    /// [Dom::create] is the only place that writes here.
    named: IdMap<String, Vec<usize>>,
    children: Vec<usize>,
    root: usize,
    tick: u64,
    row_slots: IdMap<RowKey, Option<usize>>,
    /// List, model length and rows selected before the parent was measured.
    virtual_windows: Vec<(usize, usize, Range<usize>)>,
    /// The shown texts that wrap at a width their own style does not fix.
    wrapped: Vec<usize>,
    #[cfg(test)]
    direct_matches: usize,
    dirty: bool,
    /// The window size, layout scale and safe rectangle of the last layout, `None` before
    /// the first.
    laid_out: Option<([u32; 2], f32, Rect, f32)>,
}

impl Dom {
    fn new(doc: &Compiled, next: &mut u32) -> Self {
        let mut dom = Self {
            tree: TaffyTree::with_capacity(doc.nodes.len()),
            instances: Vec::with_capacity(doc.nodes.len()),
            named: IdMap::with_capacity(doc.nodes.len()),
            children: Vec::with_capacity(doc.nodes.len()),
            root: 0,
            tick: 0,
            row_slots: IdMap::new(),
            virtual_windows: Vec::new(),
            wrapped: Vec::new(),
            #[cfg(test)]
            direct_matches: 0,
            tab: 0,
            dirty: true,
            laid_out: None,
        };
        dom.tree.disable_rounding();
        dom.root = dom.create(doc, doc.root, None, next);
        dom
    }

    fn create(
        &mut self,
        doc: &Compiled,
        def: usize,
        parent: Option<usize>,
        next: &mut u32,
    ) -> usize {
        let index = self.instances.len();
        let spec = &doc.nodes[def];
        let style = self.base_style(doc, def, parent);
        let id = NodeRef(*next);
        *next = next.checked_add(1).expect("UI node ID space exhausted");
        let node = self.tree.new_leaf_with_context(style, index).unwrap();
        match self.named.get_mut(&spec.name) {
            Some(named) => named.push(index),
            None => {
                self.named.insert(spec.name.clone(), vec![index]);
            }
        }
        self.instances.push(Instance {
            def,
            id,
            node,
            parent,
            children: 0..0,
            rows: Vec::new(),
            row_order: Vec::new(),
            visible: true,
            enabled: true,
            selected: false,
            position: [None; 4],
            value: 0.0,
            repeated: None,
            scroll: 0.0,
            threshold: 0.0,
            content_extent: 0.0,
            velocity: 0.,
            measure_version: 0,
            measure: Vec2::ZERO,
            box_width: None,
            colour: None,
            image: String::new(),
            run: Run::default(),
            fitted: None,
            text_metrics: None,
            #[cfg(feature = "dev")]
            reported: Default::default(),
            edit: (spec.kind == WidgetKind::TextInput).then(Edit::default),
            tile_override: None,
            multiply_override: None,
            rotation_override: None,
            mask_override: None,
            tween: None,
            feedback: Feedback::default(),
            face: None,
            fade: None,
            stale: false,
        });
        let start = self.children.len();
        self.children.resize(start + spec.children.len(), 0);
        for (slot, &child) in spec.children.iter().enumerate() {
            let child = self.create(doc, child, Some(index), next);
            self.children[start + slot] = child;
            self.tree
                .add_child(node, self.instances[child].node)
                .unwrap();
        }
        self.instances[index].children = start..start + spec.children.len();
        self.dirty = true;
        index
    }

    /// The layout an instance of node `def` under `parent` starts from.
    fn base_style(&self, doc: &Compiled, def: usize, parent: Option<usize>) -> Style {
        let spec = &doc.nodes[def];
        let mut style = spec.style.clone();
        if matches!(spec.kind, WidgetKind::Repeat)
            && let Some(parent) = parent
        {
            let parent_def = &doc.nodes[self.instances[parent].def];
            style.flex_direction = parent_def.style.flex_direction;
            style.gap = parent_def.style.gap;
        }
        if parent.is_none() {
            if style.size.width == Dimension::auto() {
                style.size.width = percent(1.0);
            }
            if style.size.height == Dimension::auto() {
                style.size.height = percent(1.0);
            }
        }
        style
    }

    /// Gives every instance its node's current layout again, after a size class change. Each
    /// instance's next sync puts back bound positions and sizes and a list's height, and list
    /// rows find their places again, even in a subtree that is hidden now.
    fn restyle(&mut self, doc: &Compiled) {
        for i in 0..self.instances.len() {
            self.instances[i].stale = true;
            let instance = &self.instances[i];
            let mut style = self.base_style(doc, instance.def, instance.parent);
            if !instance.visible {
                style.display = Display::None;
            }
            self.tree.set_style(instance.node, style).unwrap();
        }
        self.dirty = true;
    }

    /// Records the window this layout is for. When it differs from the last (a resize, or a
    /// screen pushed again after the window changed), every instance is marked stale, and
    /// the layout runs as after a resize. Returns whether it differs.
    fn lay_out_for(&mut self, window: ([u32; 2], f32, Rect, f32)) -> bool {
        if self.laid_out.replace(window) == Some(window) {
            return false;
        }
        for instance in &mut self.instances {
            instance.stale = true;
        }
        true
    }

    fn style(&mut self, i: usize, scale: f32) {
        let instance = &self.instances[i];
        let mut style = self.tree.style(instance.node).unwrap().clone();
        let [x, y, w, h] = instance.position;
        if let Some(x) = x {
            style.inset.left = length(x / scale);
            style.inset.right = auto();
        }
        if let Some(y) = y {
            style.inset.top = length(y / scale);
            style.inset.bottom = auto();
        }
        if let Some(w) = w {
            style.size.width = length(w.max(0.0) / scale);
        }
        if let Some(h) = h {
            style.size.height = length(h.max(0.0) / scale);
        }
        self.tree.set_style(instance.node, style).unwrap();
        self.dirty = true;
    }

    fn visibility(&mut self, i: usize, visible: bool, original: Display) {
        let instance = &mut self.instances[i];
        if instance.visible == visible {
            return;
        }
        instance.visible = visible;
        let mut style = self.tree.style(instance.node).unwrap().clone();
        style.display = if visible { original } else { Display::None };
        self.tree.set_style(instance.node, style).unwrap();
        self.dirty = true;
    }

    fn measure(&mut self, i: usize, size: Vec2) {
        if self.instances[i].measure != size {
            self.instances[i].measure = size;
            self.tree.mark_dirty(self.instances[i].node).unwrap();
            self.dirty = true;
        }
    }

    fn calculate(&mut self, doc: &Compiled, cx: &mut Build<'_>) -> usize {
        if !self.layout_pass(doc, cx) {
            return 0;
        }
        // A parent can grow through bindings or flex layout without a resize.
        // Only repeat layout if the measured viewport needs a different window.
        let changed = self.virtual_windows.iter().any(|(i, len, window)| {
            let list = &self.instances[*i];
            let height = self.tree.layout(list.node).unwrap().size.height;
            let row = doc.nodes[list.def].row_height.unwrap();
            let scroll = list.scroll.min((list.content_extent - height).max(0.));
            height > 0. && virtual_rows(*len, row, height, scroll) != *window
        });
        if self.fit_wrapped() || changed {
            cx.resized = false;
            return 1 + usize::from(self.layout_pass(doc, cx));
        }
        1
    }

    /// Notes the width the layout gave each wrapped text. Returns whether one differs from the
    /// width its lines were broken at, so they have to be laid out again.
    fn fit_wrapped(&mut self) -> bool {
        let mut changed = false;
        for n in 0..self.wrapped.len() {
            let i = self.wrapped[n];
            let width = self.width_is_given(i).then(|| {
                let layout = self.tree.layout(self.instances[i].node).unwrap();
                layout.size.width
            });
            changed |= width != self.instances[i].box_width;
            self.instances[i].box_width = width;
        }
        changed
    }

    /// Whether the width of `i` comes from the nodes around it and not from its content. Lines
    /// broken at a width that follows from the lines would get shorter with every layout.
    fn width_is_given(&self, i: usize) -> bool {
        let Some(parent) = self.instances[i].parent else {
            return true;
        };
        let style = self.tree.style(self.instances[i].node).unwrap();
        let width = style.size.width;
        if width.into_option().is_some() {
            return true;
        }
        let around = self.tree.style(self.instances[parent].node).unwrap();
        // The tracks of a grid can follow from what lies in them.
        let from_parent = around.display != Display::Grid
            && (!width.is_auto()
                || (style.position == Position::Relative
                    && around.flex_direction == FlexDirection::Column
                    && around.flex_wrap == FlexWrap::NoWrap
                    && around.align_items == AlignItems::STRETCH));
        from_parent && self.width_is_given(parent)
    }

    fn layout_pass(&mut self, doc: &Compiled, cx: &mut Build<'_>) -> bool {
        self.virtual_windows.clear();
        self.wrapped.clear();
        self.tick = self.tick.wrapping_add(1);
        self.sync(doc, self.root, cx.model, None, cx);
        if !self.dirty && !cx.resized {
            return false;
        }
        let root = self.instances[self.root].node;
        let size = cx.viewport / cx.scale;
        let instances = &self.instances;
        let widgets = cx.widgets;
        self.tree
            .compute_layout_with_measure(
                root,
                Size {
                    width: AvailableSpace::Definite(size.x),
                    height: AvailableSpace::Definite(size.y),
                },
                |input, _, context, style| {
                    taffy::compute::compute_leaf_layout(
                        input,
                        style,
                        |_, _| 0.0,
                        |known, available| {
                            let Some(instance) = context.as_ref().map(|i| &instances[**i]) else {
                                return Size::ZERO;
                            };
                            let spec = &doc.nodes[instance.def];
                            let avail = Vec2::new(
                                known
                                    .width
                                    .unwrap_or_else(|| available_width(available.width, size.x)),
                                known
                                    .height
                                    .unwrap_or_else(|| available_width(available.height, size.y)),
                            );
                            let measured = spec.widget.and_then(|i| widgets.get_index(i)).map_or(
                                instance.measure,
                                |(_, widget)| {
                                    let node = NodeView {
                                        id: instance.id,
                                        name: &spec.name,
                                        size: avail,
                                    };
                                    widget.measure(&node, avail).clamp(Vec2::ZERO, avail)
                                },
                            );
                            Size {
                                width: known.width.unwrap_or(measured.x),
                                height: known.height.unwrap_or(measured.y),
                            }
                        },
                    )
                },
            )
            .unwrap();
        self.dirty = false;
        true
    }

    fn sync(
        &mut self,
        doc: &Compiled,
        i: usize,
        item: &Model,
        row: Option<usize>,
        cx: &mut Build<'_>,
    ) {
        let spec = &doc.nodes[self.instances[i].def];
        let visible =
            spec.panel.is_none_or(|panel| panel == self.tab) && spec.visible.read(cx.model, item);
        self.visibility(i, visible, spec.style.display);
        if !visible {
            return;
        }

        let read = |bind: &Option<crate::data::Binding>| {
            bind.as_ref().and_then(|b| b.read(cx.model, item))
        };
        let pos = spec.position.each_ref().map(|b| match read(b) {
            Some(Value::Float(v)) if v.is_finite() => Some(*v),
            _ => None,
        });
        let instance = &mut self.instances[i];
        let stale = std::mem::take(&mut instance.stale);
        instance.repeated = row;
        instance.enabled = spec.enabled.read(cx.model, item);
        instance.selected =
            spec.tab == Some(self.tab) || matches!(read(&spec.state), Some(Value::Bool(true)));
        instance.colour = match read(&spec.colour) {
            Some(Value::Text(token)) => doc.assets.colour(token),
            _ => None,
        };
        let value = read(&spec.bind);
        if let Some(value) = value {
            let old = instance.value;
            instance.value = match value {
                Value::Float(n) => *n,
                Value::Bool(v) => f32::from(*v),
                Value::Int(n) => *n as f32,
                _ => instance.value,
            };
            if spec.pop.is_some() || spec.drain.is_some() || spec.shake.is_some() {
                instance
                    .feedback
                    .observe(spec, value, old, instance.value, cx.now);
            }
        }
        let moved =
            pos != instance.position || ((cx.resized || stale) && pos.iter().any(Option::is_some));
        instance.position = pos;
        let measure_version = match read(&spec.measure) {
            Some(Value::Int(value)) => *value as u64,
            Some(Value::Float(value)) => u64::from(value.to_bits()),
            Some(Value::Bool(value)) => u64::from(*value),
            Some(Value::Text(value)) => std::hash::BuildHasher::hash_one(
                &std::hash::BuildHasherDefault::<std::hash::DefaultHasher>::new(),
                value,
            ),
            _ => 0,
        };
        if measure_version != instance.measure_version {
            instance.measure_version = measure_version;
            self.tree.mark_dirty(instance.node).unwrap();
            self.dirty = true;
        }
        let threshold = match read(&spec.threshold) {
            Some(Value::Float(v)) => *v,
            _ => 0.0,
        };
        let content = &mut ArrayString::<128>::new();
        let mut bound_text = match value {
            Some(Value::Text(s)) => s.as_str(),
            Some(Value::Int(n)) => {
                let _ = write!(content, "{n}");
                content.as_str()
            }
            Some(Value::Float(n)) => {
                let _ = write!(content, "{n:.2}");
                content.as_str()
            }
            Some(Value::Bool(v)) if spec.kind == WidgetKind::Text => {
                if *v {
                    "true"
                } else {
                    "false"
                }
            }
            _ => &spec.text,
        };
        if spec.kind == WidgetKind::Select {
            bound_text = spec
                .options
                .get(instance.value as usize)
                .map_or(spec.text.as_str(), String::as_str);
        }
        let mut editing = ArrayString::<{ CLIPBOARD_CAPACITY * 2 }>::new();
        let mut display = String::new();
        if let Some(edit) = &mut instance.edit {
            let focused = cx.focus == Some(instance.id);
            let bound = &bound_text
                [..bound_text.floor_char_boundary(bound_text.len().min(CLIPBOARD_CAPACITY))];
            // A focused field keeps its text, except for a `replace_text` of its slot.
            let writes = match &spec.bind {
                Some(crate::data::Binding::Root(slot)) => cx.model.writes(*slot),
                Some(crate::data::Binding::Item(field)) => item
                    .find(&field.name)
                    .map(|slot| item.writes(slot))
                    .unwrap_or_default(),
                None => Default::default(),
            };
            edit.check_history(writes, spec.password);
            let written = writes.replacements != edit.writes.replacements;
            edit.writes = writes;
            if (!edit.initialized || (spec.bind.is_some() && (!focused || written)))
                && edit.value != bound
            {
                edit.rejected = false;
                edit.value.clear();
                edit.value.push_str(bound);
                edit.select(edit.value.len(), false);
                edit.history = History::default();
            }
            if !focused {
                edit.scroll = 0.0;
            }
            edit.initialized = true;
            if focused {
                let _ = editing.try_push_str(&edit.value[..edit.cursor]);
                let _ = editing.try_push_str(&edit.preedit);
                let _ = editing.try_push_str(&edit.value[edit.cursor..]);
                bound_text = &editing;
            } else {
                bound_text = &edit.value;
            }
        }
        if spec.password && spec.kind == WidgetKind::TextInput {
            display.extend(std::iter::repeat_n('•', bound_text.chars().count()));
            bound_text = &display;
        } else if spec.kind == WidgetKind::TextInput
            && let std::borrow::Cow::Owned(line) = single_line(bound_text)
        {
            display = line;
            bound_text = &display;
        }
        let measured = if spec.kind.has_text() {
            let width = if spec.visual.wrap && spec.kind != WidgetKind::TextInput {
                let w =
                    pos[2].or_else(|| spec.style.size.width.into_option().map(|v| v * cx.scale));
                if w.is_none() {
                    self.wrapped.push(i);
                }
                let w = w.or_else(|| instance.box_width.map(|v| v * cx.scale));
                Some(w.unwrap_or(cx.viewport.x) - 2.0 * cx.scale)
            } else {
                None
            };
            let index = spec.visual.font;
            let font = cx.fonts.get_index(index).unwrap().0;
            cx.text
                .layout(index, font, cx.scale, width, bound_text, &mut instance.run);
            if spec.kind == WidgetKind::Tooltip {
                Vec2::ZERO
            } else {
                let measured = instance.run.size / cx.scale;
                if spec.kind == WidgetKind::TextInput {
                    measured.max(Vec2::new(240.0, 28.0))
                } else {
                    measured
                }
            }
        } else {
            match spec.kind {
                WidgetKind::Progress | WidgetKind::Bar => Vec2::new(160.0, 14.0),
                WidgetKind::Radial => Vec2::splat(42.0),
                WidgetKind::Slider => Vec2::new(146.0, 24.0),
                WidgetKind::Image | WidgetKind::Icon | WidgetKind::Nine => {
                    let name = match value {
                        Some(Value::Text(s)) => s,
                        _ => &spec.image,
                    };
                    if &instance.image != name {
                        instance.image.clear();
                        instance.image.push_str(name);
                    }
                    Vec2::splat(34.0)
                }
                _ => Vec2::ZERO,
            }
        };
        self.instances[i].threshold = threshold;
        if moved {
            self.style(i, cx.scale);
        }
        if spec.row_height.is_none() {
            self.measure(i, measured);
        }
        for place in self.instances[i].children.clone() {
            self.sync(doc, self.children[place], item, row, cx);
        }
        if let (Some(list), Some(template)) = (&spec.list, spec.item) {
            let rows = match list.read(cx.model, item) {
                Some(Value::List { visible, items }) => &items[..*visible],
                _ => &[],
            };
            self.repeat(doc, i, template, rows, stale, cx);
        }
    }

    fn recycle(&mut self, i: usize, next: &mut u32) {
        let instance = &mut self.instances[i];
        instance.id = NodeRef(*next);
        *next = next.checked_add(1).expect("UI node ID space exhausted");
        instance.scroll = 0.0;
        instance.velocity = 0.;
        instance.tile_override = None;
        instance.multiply_override = None;
        instance.run.spacing_override = None;
        instance.rotation_override = None;
        instance.mask_override = None;
        instance.tween = None;
        instance.feedback = Feedback::default();
        instance.face = None;
        instance.fade = None;
        instance.value = 0.0;
        if let Some(edit) = &mut instance.edit {
            edit.value.clear();
            edit.preedit.clear();
            edit.composition_cursor = None;
            edit.select(0, false);
            edit.rejected = false;
            edit.initialized = false;
            edit.writes = Default::default();
            edit.history = History::default();
        }
        for place in instance.children.clone() {
            self.recycle(self.children[place], next);
        }
        for slot in 0..self.instances[i].rows.len() {
            self.recycle(self.instances[i].rows[slot].node, next);
        }
    }

    /// Match before syncing any nested lists, which share the slot index.
    fn match_rows(
        &mut self,
        i: usize,
        keys: impl ExactSizeIterator<Item = RowKey> + Clone,
        virtual_list: bool,
    ) {
        let list = &mut self.instances[i];
        if list.row_order.len() == keys.len()
            && list
                .row_order
                .iter()
                .zip(keys.clone())
                .all(|(&slot, key)| list.rows[slot].key == key)
        {
            #[cfg(test)]
            {
                self.direct_matches += keys.len();
            }
            return;
        }
        if list.rows.is_empty() {
            list.row_order.clear();
            list.row_order.extend(0..keys.len());
            return;
        }
        // Keep every requested key out of the spare pool. Rows with the same key are linked in
        // the order they were last shown, so each keeps its own slot.
        self.row_slots.clear();
        self.row_slots.extend(keys.clone().map(|key| (key, None)));
        let shown = list.row_order.first().map(|&slot| list.rows[slot].seen);
        let mut spare = None;
        for (slot, row) in list.rows.iter_mut().enumerate().rev() {
            let head = match self.row_slots.get_mut(&row.key) {
                Some(_) if Some(row.seen) == shown => continue,
                Some(head) => head,
                None => &mut spare,
            };
            row.next = head.replace(slot);
        }
        for &slot in list.row_order.iter().rev() {
            let row = &mut list.rows[slot];
            if let Some(head) = self.row_slots.get_mut(&row.key) {
                row.next = head.replace(slot);
            }
        }
        list.row_order.clear();
        let mut next = list.rows.len();
        for key in keys {
            let head = self.row_slots.get_mut(&key).unwrap();
            let source = if head.is_some() { head } else { &mut spare };
            let slot = if let Some(slot) = *source {
                *source = list.rows[slot].next;
                slot
            } else {
                next += 1;
                next - 1
            };
            list.row_order.push(slot);
        }
        // A retained key can have more copies than the new window requests.
        // Reuse those surplus copies before exceeding the virtual list's limit.
        if virtual_list && next > MAX_ROWS {
            let rows = &list.rows;
            let mut surplus = self
                .row_slots
                .values()
                .flat_map(|&head| std::iter::successors(head, move |&slot| rows[slot].next));
            for slot in &mut list.row_order {
                if *slot >= MAX_ROWS {
                    *slot = surplus.next().unwrap();
                }
            }
        }
    }

    /// Syncs a list's rows. `stale`: the list's layout went out of date since its last sync (a
    /// size class switch or a resize), so its height is set again.
    fn repeat(
        &mut self,
        doc: &Compiled,
        i: usize,
        template: usize,
        models: &[Model],
        stale: bool,
        cx: &mut Build<'_>,
    ) {
        let spec = &doc.nodes[self.instances[i].def];
        let node = self.instances[i].node;
        let window = if let Some(height) = spec.row_height {
            // Before layout, the cached height still belongs to the previous size class.
            let height_override = if stale || cx.resized {
                let dimension = self.tree.style(node).unwrap().size.height;
                if i == self.root && !spec.style.size.height.is_auto() {
                    dimension.maybe_resolve(Some(cx.viewport.y / cx.scale), |_, _| 0.0)
                } else {
                    dimension.into_option()
                }
            } else {
                None
            };
            let list_height = height_override
                .or_else(|| self.tree.layout(node).ok().map(|layout| layout.size.height))
                .filter(|&height| height > 0.0)
                .unwrap_or(360.0);
            let extent = models.len() as f32 * height;
            let size_auto = spec.style.size.height.is_auto();
            let max_height = spec
                .style
                .max_size
                .height
                .resolve_to_option(cx.viewport.y / cx.scale, |_, _| 0.0)
                .unwrap_or(360.0);
            let target_height = extent.min(max_height);
            let max = (extent - list_height).max(0.0);
            self.instances[i].scroll = self.instances[i].scroll.clamp(0.0, max);
            if size_auto && (self.instances[i].content_extent != extent || cx.resized || stale) {
                let mut style = self.tree.style(node).unwrap().clone();
                style.size.height = length(target_height);
                self.tree.set_style(node, style).unwrap();
                self.dirty = true;
            }
            self.instances[i].content_extent = extent;
            let window = virtual_rows(models.len(), height, list_height, self.instances[i].scroll);
            if spec.style.size.height.into_option().is_none() && !spec.style.size.height.is_auto() {
                self.virtual_windows.push((i, models.len(), window.clone()));
            }
            window
        } else {
            0..models.len().min(MAX_ROWS)
        };
        let start = window.start;
        let window = models[window]
            .iter()
            .enumerate()
            .map(|(n, model)| (start + n, model));
        let keys = window
            .clone()
            .map(|(index, model)| model.key.map_or(RowKey::Position(index), RowKey::Model));
        self.match_rows(i, keys.clone(), spec.row_height.is_some());
        for ((index, model), key) in window.zip(keys) {
            let slot = self.instances[i].row_order[index - start];
            let child = if let Some(row) = self.instances[i].rows.get_mut(slot) {
                row.seen = self.tick;
                let child = row.node;
                if row.key != key {
                    row.key = key;
                    self.recycle(child, cx.next);
                }
                child
            } else {
                let child = self.create(doc, template, Some(i), cx.next);
                self.instances[i].rows.push(Row {
                    key,
                    node: child,
                    seen: self.tick,
                    next: None,
                });
                self.tree
                    .add_child(node, self.instances[child].node)
                    .unwrap();
                child
            };
            if let Some(height) = spec.row_height {
                let id = self.instances[child].node;
                let style = self.tree.style(id).unwrap();
                let top = length(index as f32 * height);
                if style.inset.top != top || style.position != Position::Absolute {
                    let mut style = style.clone();
                    style.position = Position::Absolute;
                    style.inset.top = top;
                    style.size.height = length(height);
                    style.size.width = percent(1.0);
                    self.tree.set_style(id, style).unwrap();
                    self.dirty = true;
                }
            } else {
                let slot = self.instances[i].children.len() + index;
                let child_id = self.instances[child].node;
                if self.tree.child_at_index(node, slot).ok() != Some(child_id) {
                    // Insert reorders by moving the existing child within its parent.
                    self.tree.remove_child(node, child_id).unwrap();
                    self.tree
                        .insert_child_at_index(node, slot, child_id)
                        .unwrap();
                    self.dirty = true;
                }
            }
            self.sync(doc, child, model, Some(index), cx);
        }
        for slot in 0..self.instances[i].rows.len() {
            let row = &self.instances[i].rows[slot];
            if row.seen != self.tick {
                self.visibility(row.node, false, doc.nodes[template].style.display);
            }
        }
    }
}

fn virtual_rows(len: usize, height: f32, viewport: f32, scroll: f32) -> Range<usize> {
    let first = ((scroll / height).floor() as usize).min(len);
    let remaining = len - first;
    let visible = ((viewport / height).ceil() as usize).min(remaining);
    // Keep a navigation target above the viewport when visible rows leave room.
    let above = usize::from(first > 0 && visible < MAX_ROWS);
    let count = visible
        .saturating_add(2)
        .min(remaining)
        .min(MAX_ROWS - above);
    first - above..first + count
}

fn available_width(space: AvailableSpace, fallback: f32) -> f32 {
    match space {
        AvailableSpace::Definite(v) => v.max(0.0),
        _ => fallback,
    }
}

struct Build<'a> {
    now: f64,
    model: &'a Model,
    fonts: &'a IdMap<FontStyle, ()>,
    widgets: &'a IdMap<String, Box<dyn Widget>>,
    text: &'a mut Text,
    next: &'a mut u32,
    viewport: Vec2,
    scale: f32,
    resized: bool,
    focus: Option<NodeRef>,
}

#[derive(Clone, Copy)]
struct Playback {
    exit: bool,
    start: f64,
    end: f64,
    blocked: bool,
    reduced: bool,
}

struct Screen {
    playback: Option<Playback>,
    // Enter/exit playback expires independently of looping sheets.
    sheet_start: Option<f64>,
    doc: Compiled,
    dom: Dom,
    focus: Option<NodeRef>,
    pending_focus: Option<NodeRef>,
    // Nodes survive closing and reopening a screen. Native edits do not.
    #[cfg(any(test, target_os = "ios"))]
    opening: u64,
}

impl Screen {
    /// Dresses the screen for size `class`. Returns whether a node changed its look, which
    /// costs one layout; otherwise nothing is touched.
    fn wear(&mut self, class: Option<usize>) -> bool {
        if self.doc.class == class {
            return false;
        }
        self.doc.class = class;
        let mut changed = false;
        for node in &mut self.doc.nodes {
            changed |= node.wear(class);
        }
        if changed {
            self.dom.restyle(&self.doc);
            self.refocus(class);
        }
        changed
    }

    /// After a switch to size `class`: when it hides the focused node and shows another with
    /// the same id, focus moves to that copy.
    fn refocus(&mut self, class: Option<usize>) {
        let Some(focus) = self.focus else {
            return;
        };
        let Some(i) = self.dom.instances.iter().position(|i| i.id == focus) else {
            return;
        };
        if !self.class_hides(i, class) {
            return;
        }
        let instances = &self.dom.instances;
        let from = &self.doc.nodes[instances[i].def];
        if from.name.is_empty() {
            return;
        }
        // The same item field in another row belongs to a different model.
        let row = |mut child: usize| {
            while let Some(parent) = instances[child].parent {
                if self.doc.nodes[instances[parent].def].item == Some(instances[child].def) {
                    return Some(child);
                }
                child = parent;
            }
            None
        };
        let owner = match &from.bind {
            Some(crate::data::Binding::Item(_)) if from.kind == WidgetKind::TextInput => row(i),
            _ => None,
        };
        if let Some(copy) = (0..instances.len()).find(|&j| {
            self.doc.nodes[instances[j].def].name == from.name
                && !self.class_hides(j, class)
                && (owner.is_none() || row(j) == owner)
        }) {
            self.focus = Some(instances[copy].id);
            let to = &self.doc.nodes[instances[copy].def];
            if from.kind == WidgetKind::TextInput
                && to.kind == WidgetKind::TextInput
                && from.bind.is_some()
                && from.bind == to.bind
                && from.password == to.password
            {
                // Move the entire edit, including the write counters, undo stacks and preedit.
                let edit = self.dom.instances[i].edit.replace(Edit::default());
                self.dom.instances[copy].edit = edit;
            }
        }
    }

    /// Whether size `class` hides instance `i`: the look it or a node above it wears under
    /// that class is hidden outright. Bindings and list row counts do not count.
    fn class_hides(&self, mut i: usize, class: Option<usize>) -> bool {
        loop {
            let instance = &self.dom.instances[i];
            if self.doc.nodes[instance.def].hidden_under(class) {
                return true;
            }
            match instance.parent {
                Some(parent) => i = parent,
                None => return false,
            }
        }
    }

    /// The instance a lookup of id `name` finds: the first in tree order. In a screen with
    /// size classes, the first that `class` does not hide, if any does not.
    fn named(&self, name: &str, class: Option<usize>) -> Option<usize> {
        let named = self.dom.named.get(name).map_or(&[][..], Vec::as_slice);
        #[cfg(test)]
        assert!(
            (0..self.dom.instances.len())
                .filter(|&i| self.doc.nodes[self.dom.instances[i].def].name == name)
                .eq(named.iter().copied()),
            "the index of node names is wrong for {name:?}"
        );
        let first = *named.first()?;
        if self.doc.size_classes.is_empty() {
            return Some(first);
        }
        let shown = named.iter().find(|&&i| !self.class_hides(i, class));
        Some(shown.copied().unwrap_or(first))
    }
}

#[derive(Clone, Copy)]
struct Placed {
    screen: ScreenId,
    i: usize,
    rect: Rect,
    rotation: Rotation,
    clip: Rect,
    enabled: bool,
    opacity: f32,
    scale: f32,
    tint: Rgba,
    foreground: Option<Rgba>,
    mask: Option<Mask>,
    /// How many of the elements that follow are inside this one.
    inside: usize,
    /// The nearest scroll container around it: its instance, and its place among all elements as
    /// they were laid out. That place is wrong once a screen before it is gone.
    scroll: Option<(usize, usize)>,
}

/// Something a finger can land on, copied out of the layout for a browser event that comes
/// between frames.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) struct TouchTarget {
    rect: Rect,
    rotation: Rotation,
    clip: Rect,
    /// Set for a text field that takes focus.
    field: Option<TouchField>,
}

/// A text field a finger can start to edit.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TouchField {
    pub(crate) node: NodeRef,
    /// Whether it masks its text.
    pub(crate) password: bool,
    /// Its text as one line, as the browser's input element holds it.
    pub(crate) text: String,
}

#[cfg(any(target_arch = "wasm32", test))]
impl TouchTarget {
    /// The text field a press at `point` starts to edit. `targets` are topmost first, so a
    /// button over a field hides the field.
    pub(crate) fn field_at(targets: &[Self], point: Vec2) -> Option<&TouchField> {
        targets
            .iter()
            .find(|t| t.rect.contains(t.rotation.inverse(point)) && t.clip.contains(point))?
            .field
            .as_ref()
    }

    /// Whether a finger that went down at `start` has moved too far for a tap, by the measure
    /// `amper_input` has for a drag. Both are in CSS pixels, its logical pixels in a browser.
    pub(crate) fn dragged(start: Vec2, at: Vec2) -> bool {
        start.distance(at) > amper_input::DRAG_SLOP
    }
}

struct Placement<'a> {
    shake: crate::ScreenShake,
    window: Vec2,
    reduce: bool,
    out: &'a mut Vec<Placed>,
    images: &'a Images,
    screen: ScreenId,
    now: f64,
    scale: f32,
}

impl Placement<'_> {
    fn walk(&mut self, screen: &Screen, i: usize, parent: Placed, offset: Vec2) {
        let instance = &screen.dom.instances[i];
        if !instance.visible {
            return;
        }

        let spec = &screen.doc.nodes[instance.def];
        let layout = screen.dom.tree.layout(instance.node).unwrap();
        let base = Vec2::new(layout.location.x, layout.location.y);
        let size = Vec2::new(layout.size.width, layout.size.height);
        let mut motion = instance
            .tween
            .map_or_else(Motion::default, |t| t.sample(self.now));
        if let Some(play) = screen.playback
            && let Some(a) = spec.animations[usize::from(play.exit)]
        {
            use crate::data::Edge;
            let direction = match a.slide {
                Some(Edge::Left) => -Vec2::X,
                Some(Edge::Right) => Vec2::X,
                Some(Edge::Top) => -Vec2::Y,
                Some(Edge::Bottom) => Vec2::Y,
                None => Vec2::ZERO,
            };
            let rest = Motion::default();
            let away = Motion {
                opacity: if a.fade { 0. } else { 1. },
                offset: direction * self.window / self.scale,
                scale: a.scale.unwrap_or(1.),
                ..rest
            };
            let (from, to) = if play.exit {
                (rest, away)
            } else {
                (away, rest)
            };
            let sample = Tween {
                from,
                to,
                start: play.start + if play.reduced { 0. } else { a.delay as f64 },
                duration: if play.reduced {
                    a.duration.min(0.05)
                } else {
                    a.duration
                },
                easing: a.easing,
            };
            let m = if self.now < sample.start {
                from
            } else {
                sample.sample(self.now)
            };
            motion.opacity *= m.opacity;
            motion.offset += m.offset;
            motion.scale *= m.scale;
        }
        let mut min = parent.rect.min + offset + (base - size * spec.anchor_shift) * parent.scale;
        if let Some(x) = instance.position[0] {
            min.x = x;
        }
        if let Some(y) = instance.position[1] {
            min.y = y;
        }
        min += motion.offset * self.scale;
        let mut shake_offset = Vec2::ZERO;
        let mut scale = parent.scale * motion.scale.max(0.0);
        if !self.reduce {
            if let Some(pop) = spec.pop {
                let extra =
                    scale * (pop.scale - 1.) * instance.feedback.punch(pop.seconds, self.now);
                min -= size * (extra * 0.5);
                scale += extra;
            }
            if let (Some(shake), Some(start)) = (spec.shake, instance.feedback.shaken) {
                let age = (self.now - start).max(0.) as f32;
                let duration = shake.seconds.min(crate::SHAKE_SECONDS);
                if age < duration {
                    // Cap after UI scaling to keep even oversized widgets within two pixels.
                    let pixels = (shake.pixels * self.scale).min(2.) * f32::from(self.shake);
                    shake_offset = Vec2::new((age * 97.).cos(), (age * 127.).sin())
                        .clamp_length_max(1.)
                        * (pixels * (1. - age / duration));
                }
            }
        }
        let mut rect = Rect::new(min, size * scale).snapped();
        // Snapping after translation can round both axes up past the radial limit.
        rect.min += shake_offset;
        let (degrees, pivot) = instance
            .rotation_override
            .unwrap_or((spec.visual.rotate, spec.visual.pivot));
        let rotation = parent
            .rotation
            .about(degrees + motion.rotate, rect.min + rect.size * pivot);
        let mask = instance.mask_override.as_ref().unwrap_or(&spec.visual.mask);
        let placed = Placed {
            mask: mask
                .as_deref()
                .map(|name| self.images.mask(name, rect, rotation))
                .or(parent.mask),
            screen: self.screen,
            i,
            rect,
            rotation,
            clip: parent.clip,
            enabled: instance.enabled && parent.enabled,
            opacity: parent.opacity * motion.opacity * spec.visual.opacity,
            scale,
            tint: std::array::from_fn(|i| parent.tint[i] * motion.tint[i]),
            foreground: instance
                .colour
                .or(spec.visual.selected_colour.filter(|_| instance.selected))
                .or_else(|| spec.visual.explicit_colour.then_some(spec.visual.colour))
                .or(parent.foreground),
            inside: 0,
            scroll: parent.scroll,
        };
        let slot = self.out.len();
        // Keep the high-water capacity across frames, including newly expanded rows.
        self.out.push(placed);

        let mut child = placed;
        let mut offset = Vec2::ZERO;
        if spec.kind.scrolls() {
            let content = if let Some(row_height) = spec.row_height {
                // The virtual list sets the content extent even if its last rows are offscreen.
                instance.content_extent.max(row_height)
            } else {
                layout.scroll_height() + layout.size.height
            };
            let scroll = instance
                .scroll
                .clamp(0.0, (content - layout.size.height).max(0.0));
            offset.y = -scroll * scale;
            child.clip = child.clip.intersect(child.rotation.bounds(rect));
            child.scroll = Some((i, slot));
        }
        for place in instance.children.clone() {
            self.walk(screen, screen.dom.children[place], child, offset);
        }
        // Absolute row positions can change without changing the layout tree's
        // child order. Walk the current model order for paint and navigation.
        for &slot in &instance.row_order {
            self.walk(screen, instance.rows[slot].node, child, offset);
        }
        let inside = self.out.len().saturating_sub(slot + 1);
        if let Some(placed) = self.out.get_mut(slot) {
            placed.inside = inside;
        }
    }
}

/// Logical pixels per second above which a finger on a coasting list only stops it. Slower, the
/// list has less than six pixels to go and looks at rest.
const STILL_COASTS: f32 = 50.;

/// A press that drags a list.
#[derive(Clone, Copy)]
struct ScrollDrag {
    node: NodeRef,
    /// The pointer's height on the list when it last moved it.
    y: f32,
    /// `None` for a mouse. For a finger, whether it scrolls: it does not until it has moved
    /// further than a tap may, unless the list was still coasting.
    finger: Option<bool>,
    /// Where such a finger first was further away than a tap may go.
    left: Option<Vec2>,
}

/// The finger that moves the pointer.
#[derive(Clone, Copy)]
struct Finger {
    /// Where it went down.
    start: Vec2,
    /// Whether it has moved further than a tap may.
    dragged: bool,
    /// Whether it is so far away now.
    away: bool,
}

/// At most 80 ms of pointer history at 360 Hz, in the list's local coordinates.
/// Sampling per frame keeps a burst of input events from changing the estimate.
#[derive(Default)]
struct DragTrack {
    samples: arrayvec::ArrayVec<(f64, f32), 32>,
}

impl DragTrack {
    fn start(&mut self, now: f64, y: f32) {
        self.samples.clear();
        self.samples.push((now, y));
    }

    fn moving_at_lift(&self, now: f64, dt: f32) -> bool {
        // Allow the lift to arrive one frame after the last motion, however long that frame took.
        let frame = f64::from(dt) + 1e-3;
        self.samples
            .last()
            .is_some_and(|&(at, _)| now - at <= frame.max(0.05))
    }

    fn speed(&mut self, now: f64, y: f32) -> f32 {
        let samples = &mut self.samples;
        if samples.last().is_some_and(|&(at, _)| at >= now) {
            samples.pop();
        }
        if samples.is_full() {
            samples.remove(0);
        }
        let previous = samples.last().copied();
        samples.push((now, y));
        let Some((time, last)) = previous else {
            return 0.;
        };
        // A stationary frame before the lift deliberately stops the list.
        if (last - y).abs() < 0.01 {
            return 0.;
        }
        let &(at, from) = samples[..samples.len() - 1]
            .iter()
            .find(|&&(at, _)| at >= now - 0.08)
            .unwrap_or(&(time, last));
        (from - y) / (now - at) as f32
    }
}

/// Loaded screens and the retained UI runtime. Load a screen, push it on a layer, feed input
/// and bind the model, then lay out and compose once per frame.
pub struct Ui {
    palette: accessibility::Palette,
    #[cfg(feature = "dev")]
    editor_access: accessibility::EditorAccess,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    panel_edit: Option<(Edit, Rect, PanelDraft)>,
    screens: IdMap<String, Screen>,
    stack: Vec<ScreenId>,
    model: Model,
    widgets: IdMap<String, Box<dyn Widget>>,
    names: IdMap<String, ()>,
    fonts: IdMap<FontStyle, ()>,
    item_kinds: IdMap<String, IdMap<String, crate::Kind>>,
    world: WorldUi,
    assets: ScreenAssets,
    text: Text,
    images: Images,
    paint: Paint,
    custom: Vec<Quad>,
    immediate: Vec<Quad>,
    #[cfg(feature = "dev")]
    previews: Vec<crate::draw::Instance>,
    placed: Vec<Placed>,
    #[cfg(test)]
    pub(crate) placed_looked_at: std::cell::Cell<usize>,
    /// Scrollbars waiting for their content to be painted, each with the place in its screen
    /// where that content ends.
    scrollbars: Vec<(usize, Placed)>,
    renderer: Option<Renderer>,
    target: wgpu::TextureFormat,
    world_range: Range<u32>,
    ui_range: Range<u32>,
    viewport: [u32; 2],
    user_scale: f32,
    scale_override: Option<f32>,
    scale_policy: UiScale,
    /// Physical pixels per logical pixel, as the window reports it.
    scale_factor: f32,
    /// Insets of the usable screen, in logical pixels.
    safe_area: SafeArea,
    orientation: Orientation,
    orientation_changed: bool,
    shake: crate::ScreenShake,
    reduce_motion: bool,
    time: FrameTime,
    next_node: u32,
    sound_queue: Vec<std::rc::Rc<UiCue>>,
    sound_seed: u32,
    access_requests: Vec<accesskit::ActionRequest>,
    actions: Vec<UiAction>,
    host_actions: Vec<UiAction>,
    dropped_actions: u64,
    rejected_input: bool,
    pointer: Option<Vec2>,
    hover: Option<NodeRef>,
    pressed: Option<NodeRef>,
    /// Where the pressed control was, in case it is gone before the press ends.
    held: Option<Placed>,
    /// The node focused by a pointer press, or by the game since then. Keys and assistive
    /// technology that move the focus clear it.
    pub(crate) pointer_focus: Option<NodeRef>,
    /// A finger holds a control that takes the focus only when it lifts as a tap.
    focus_on_lift: bool,
    /// Where the last finger went down, until the next press. A press there is that finger's,
    /// also in a game that sends its own touches to `input`.
    touched: Option<Vec2>,
    pointer_captured: bool,
    scroll_drag: Option<ScrollDrag>,
    drag_track: DragTrack,
    /// The finger that moves the pointer this frame, if it is one.
    finger: Option<Finger>,
    stats: UiStats,
    /// The inspector overlay, while a game has it on.
    #[cfg(feature = "dev")]
    inspector: Option<Box<inspect::Inspector>>,
    #[cfg(feature = "dev")]
    overlay: Option<(Box<crate::DevOverlay>, f32)>,
    /// Where screens came from and what their last reload did, while live reload is on.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    live: Option<Box<reload::Live>>,
}

impl Default for Ui {
    fn default() -> Self {
        amper_client_core::heap_scope!(Ui);
        Self {
            screens: IdMap::new(),
            stack: Vec::with_capacity(32),
            model: Model::default(),
            widgets: IdMap::new(),
            names: IdMap::new(),
            fonts: IdMap::new(),
            item_kinds: IdMap::new(),
            world: WorldUi::default(),
            assets: ScreenAssets::default(),
            text: Text::default(),
            images: Images::default(),
            paint: Paint::default(),
            custom: Vec::with_capacity(4096),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            panel_edit: None,
            immediate: Vec::with_capacity(4096),
            #[cfg(feature = "dev")]
            previews: Vec::new(),
            placed: Vec::with_capacity(8192),
            #[cfg(test)]
            placed_looked_at: Default::default(),
            scrollbars: Vec::new(),
            renderer: None,
            target: wgpu::TextureFormat::Rgba8UnormSrgb,
            world_range: 0..0,
            ui_range: 0..0,
            viewport: [0; 2],
            user_scale: 1.0,
            scale_override: None,
            scale_policy: UiScale::Reference,
            scale_factor: 1.0,
            safe_area: SafeArea::ZERO,
            orientation: Orientation::Landscape,
            orientation_changed: false,
            palette: Default::default(),
            #[cfg(feature = "dev")]
            editor_access: Default::default(),
            shake: Default::default(),
            reduce_motion: false,
            time: FrameTime::default(),
            next_node: 0,
            sound_queue: Vec::with_capacity(MAX_ACTIONS),
            sound_seed: 1,
            access_requests: Vec::new(),
            // Reserve a full dispatch budget even after publishing a full host batch.
            actions: Vec::with_capacity(2 * MAX_ACTIONS),
            host_actions: Vec::with_capacity(MAX_ACTIONS),
            dropped_actions: 0,
            rejected_input: false,
            pointer: None,
            hover: None,
            pressed: None,
            held: None,
            pointer_focus: None,
            focus_on_lift: false,
            touched: None,
            pointer_captured: false,
            scroll_drag: None,
            drag_track: DragTrack::default(),
            finger: None,
            stats: UiStats::default(),
            #[cfg(feature = "dev")]
            inspector: None,
            #[cfg(feature = "dev")]
            overlay: None,
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            live: None,
        }
    }
}

impl Ui {
    /// Load a JSON screen using this UI’s shared assets. Tabs start at index 0.
    /// A button’s `tab` selects matching `panel` nodes. Use `wrap_grid` for wrapping
    /// rows and opt into `momentum` and `scrollbar` on scroll or list nodes.
    /// The optional `states` style supplies hover, pressed, disabled, focused and
    /// selected overrides. Bind selection to a Boolean with `state_bind`.
    ///
    /// ```
    /// use amper_client_core::DataPath;
    /// use amper_ui::{DIALOG_SCREEN, Ui};
    /// let mut ui = Ui::default();
    /// let path = DataPath::from_bytes("dialog.json", DIALOG_SCREEN, 0);
    /// let dialog = ui.load_screen(&path).unwrap();
    /// ui.push(dialog);
    /// assert!(ui.transition_done(dialog));
    /// ```
    pub fn load_screen(&mut self, path: &DataPath) -> Result<ScreenId, Error> {
        amper_client_core::heap_scope!(Ui);
        self.load_screen_with_assets(path, &self.assets.clone())
    }

    /// Reloading the same screen name replaces its tree and keeps its stack position.
    /// Feedback is off by default. Bound text accepts `pop` with scale ≥ 1. Bound linear bars and
    /// progress indicators accept `drain` with nonnegative delay. Any node can specify `shake`
    /// with nonnegative reference pixels. Each effect requires a positive duration in seconds.
    /// Image, icon and nine-slice styles accept a non-tiled `sheet` with positive finite
    /// frames per second and 1 to `columns * rows` frames. Loop and ping-pong default to false.
    /// Text glow radius and shadow softness accept 0–16 reference pixels. A missing softness
    /// gives a hard shadow. The optional text gradient runs from top to bottom on each line.
    pub fn load_screen_with_assets(
        &mut self,
        path: &DataPath,
        assets: &ScreenAssets,
    ) -> Result<ScreenId, Error> {
        amper_client_core::heap_scope!(Ui);
        let widgets = &self.widgets;
        let mut compiler = Compiler {
            model: &self.model,
            widget: &|name| widgets.get_index_of(name),
            actions: &mut self.names,
            fonts: &mut self.fonts,
            item_kinds: &self.item_kinds,
        };
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        let snapshot = self
            .live
            .as_ref()
            .filter(|_| path.embedded_bytes().is_none())
            .map(|live| live.snapshot(path))
            .transpose()?;
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        let input = snapshot.as_ref().map_or(path, |(_, input)| input);
        #[cfg(not(all(feature = "dev", not(target_arch = "wasm32"))))]
        let input = path;
        let mut doc = compiler.load(input, assets)?;
        doc.assets
            .validate_fonts(&self.text)
            .map_err(|e| path.error(e))?;
        for spec in &doc.nodes {
            if let Some(name) = &spec.visual.mask
                && !self.images.has_mask_image(name)
            {
                return Err(path.error(format!("unknown mask image {name:?}")));
            }
        }
        for spec in &doc.nodes {
            if spec.kind == WidgetKind::TextInput
                && let Some(crate::data::Binding::Root(slot)) = spec.bind
            {
                self.model.reserve_text(slot, CLIPBOARD_CAPACITY);
            }
        }
        if doc.assets.has_theme() {
            self.world.set_theme_number(doc.assets.number_style.clone());
            self.assets.theme_changed = false;
        }
        for (name, style) in doc.label_styles.drain(..) {
            self.world.insert_label_style(name, style);
        }
        let name = doc.name.clone();
        let dom = Dom::new(&doc, &mut self.next_node);
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some(live) = &mut self.live {
            live.remember(path, assets, &doc, snapshot.map(|(saved, _)| saved));
        }
        let mut screen = Screen {
            // An accepted pop still owns the stack entry until its original deadline.
            playback: self
                .screens
                .get(&name)
                .and_then(|old| old.playback)
                .filter(|play| play.exit),
            sheet_start: None,
            doc,
            dom,
            focus: None,
            pending_focus: None,
            #[cfg(any(test, target_os = "ios"))]
            opening: 0,
        };
        // Default focus goes to the copy the class the window gives shows.
        let class = screen.doc.pick(self.viewport, self.scale_factor);
        screen.focus = screen
            .doc
            .default_focus
            .as_deref()
            .and_then(|name| screen.named(name, class))
            .map(|i| screen.dom.instances[i].id);
        // A press on the old screen ends here: the new one may have another widget in its place,
        // and after a live reload under the same id.
        let old = self.screens.get_index_of(&name);
        let on_old = |node: NodeRef| {
            old.and_then(|index| self.screens.get_index(index))
                .is_some_and(|(_, old)| old.dom.instances.iter().any(|i| i.id == node))
        };
        let held_on_old = self.held.is_some_and(|p| old == Some(p.screen.0 as usize));
        let pressed = self.pressed.filter(|&node| held_on_old || on_old(node));
        if self.scroll_drag.is_some_and(|drag| on_old(drag.node)) {
            self.scroll_drag = None;
        }
        if let Some(pressed) = pressed {
            self.pressed = None;
            self.focus_on_lift = false;
            if let Some(held) = self.held.take() {
                self.widget_input(held, pressed, &UiInput::PointerLeft);
            }
        }
        let (index, _) = self.screens.insert_full(name, screen);
        let id = ScreenId(index as u32);
        self.placed.retain(|node| node.screen != id);
        if self.stack.contains(&id) {
            self.sort_stack();
        }
        Ok(id)
    }

    pub fn screen_assets(&mut self) -> &mut ScreenAssets {
        self.assets.aliases = Some(self.text.alias_names());
        &mut self.assets
    }

    pub fn declare_item_field(&mut self, list: &str, field: &str, kind: crate::Kind) {
        amper_client_core::heap_scope!(Ui);
        self.item_kinds
            .entry(list.to_owned())
            .or_default()
            .insert(field.to_owned(), kind);
    }

    /// CPU image and glyph atlas backing, including the pages retained for re-upload.
    pub fn cpu_atlas_bytes(&self) -> usize {
        self.images.cpu_bytes() + self.text.cpu_atlas_bytes()
    }

    /// Retained font file buffers and observable shaping and layout caches.
    /// Font library internals do not expose all of their allocation capacities.
    pub fn cpu_font_bytes(&self) -> usize {
        self.text.cpu_font_bytes()
            + self.world.cpu_font_bytes()
            + self
                .screens
                .values()
                .flat_map(|screen| &screen.dom.instances)
                .map(|instance| {
                    instance.run.cpu_bytes()
                        + instance.fitted.as_deref().map_or(0, FittedRun::cpu_bytes)
                })
                .sum::<usize>()
    }

    /// Loads a font file. A style selects it by its family name (`"font": "Inter"`, with a
    /// ` Semibold` or ` Bold` suffix for a weight). The first font loaded is the default
    /// face: styles with no `font`, or one that names nothing loaded, use it. A glyph a
    /// face lacks comes from another loaded font that has it.
    pub fn load_font(&mut self, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.text.load_font(path)
    }

    /// Loads a font file under a name of the game's choosing, so screens ask for a role
    /// (`"font": "display"`, `"font": "body"`) and the game decides which file plays it.
    /// Registering a name again repoints it; text laid out afterwards uses the new face.
    ///
    /// In a weight or slant the file lacks, the name draws the loaded file of the same family that
    /// comes nearest, and its own file if no other comes nearer. It never takes a font of another
    /// family for a letter these files have.
    pub fn load_font_as(&mut self, name: &str, path: &DataPath) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.text.load_font_as(name, path)
    }

    /// Register or replace a named RGBA8 image. Each dimension must be in 1..=2046.
    ///
    /// All pictures share a sheet of limited size. While it is full, pictures that are not drawn
    /// leave it and return when they are drawn again. If one frame draws more than fits, some of its
    /// pictures are drawn at half their size or less.
    pub fn register_image(&mut self, name: &str, size: [u32; 2], rgba: &[u8]) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.images.register(name, size, rgba)
    }

    /// [`register_image`](Self::register_image) for a large picture the game can supply again. `source`
    /// is called now, and the engine drops its copy of the pixels once the graphics card has them. A
    /// new renderer, as after a change of the graphics settings, calls `source` again in its first
    /// frame, and so does a frame that draws the picture after it had to leave a full sheet. If it
    /// fails then, the picture stays empty for 600 frames and the log says why.
    ///
    /// # Errors
    /// Passes on an error of `source`, and otherwise fails as `register_image` does.
    pub fn register_image_from(
        &mut self,
        name: &str,
        size: [u32; 2],
        source: impl Fn() -> Result<Vec<u8>, Error> + 'static,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.images.register_from(name, size, source)
    }

    /// Names a picture without loading it. It loads when it is first drawn or when
    /// [`prefetch_image`](Self::prefetch_image) asks for it, and may leave memory about 600 frames
    /// after it was last drawn or asked for.
    ///
    /// Until it is there its [preview](OnDemandImage::preview) is drawn, and it loads strip by strip
    /// in the time a frame can spare. One without a preview loads completely in the frame that first
    /// draws it, which can hold that frame up, so prefetch it.
    ///
    /// If its source fails, the preview stays, or nothing is drawn, and the log says why. The engine
    /// asks again after 600 frames, or at once when the name is registered again.
    ///
    /// # Errors
    /// Fails if a side is not in 1..=2046, the strips have no rows, or the preview's pixels do not
    /// match its size.
    pub fn register_image_on_demand(
        &mut self,
        name: &str,
        image: OnDemandImage,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.images.register_on_demand(name, image)
    }

    /// Loads a picture on demand ahead of the frame that draws it, a little in each frame. Returns
    /// true once there is nothing to wait for, also if the picture failed to load, found no room or
    /// has no such name. Call it in every frame of a loading screen, for every picture that comes next.
    pub fn prefetch_image(&mut self, name: &str) -> bool {
        amper_client_core::heap_scope!(Ui);
        self.images.prefetch(name)
    }

    /// Register linear RGBA8 MSDF data with a positive full distance range in source pixels.
    /// The median RGB channel is 0.5 at the edge and higher inside. Style tint supplies colour.
    /// Supply four bytes per texel and 1–2046 texels per axis. The range must be finite.
    pub fn register_msdf(
        &mut self,
        name: &str,
        size: [u32; 2],
        rgba: &[u8],
        range: f32,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Ui);
        self.images.register_msdf(name, size, rgba, range)
    }

    /// Registers a render target under a name usable by an image or icon node.
    pub fn register_target_image(&mut self, name: &str, id: TargetId) {
        amper_client_core::heap_scope!(Ui);
        self.images.register_target(name, id);
    }

    /// Release a named image. Returns whether the image was registered.
    /// Subsequent compositions skip references to that name until it is registered again.
    pub fn unregister_image(&mut self, name: &str) -> bool {
        amper_client_core::heap_scope!(Ui);
        self.images.unregister(name)
    }

    /// Release images whose names start with the given prefix and return the count.
    /// An empty prefix releases all registered images.
    pub fn clear_images(&mut self, prefix: &str) -> usize {
        amper_client_core::heap_scope!(Ui);
        self.images.clear(prefix)
    }

    fn cue(&mut self, screen: ScreenId, def: usize, event: SoundEvent) {
        if self.sound_queue.len() == self.sound_queue.capacity() {
            return;
        }
        let doc = &self.screens.get_index(screen.0 as usize).unwrap().1.doc;
        if let Some(cue) = doc.nodes[def]
            .sounds
            .get(&event)
            .or_else(|| doc.sounds.get(&event))
        {
            self.sound_queue.push(cue.clone());
        }
    }
    fn feedback(&mut self, p: Placed, event: SoundEvent) {
        self.cue(p.screen, self.instance(p).def, event)
    }
    /// Dispatch bounded feedback in input order using unscaled seconds. Arguments are
    /// bank name, linear volume, pitch multiplier and variant seed.
    /// A widget cue overrides the screen cue for the same event. Omitted cues are silent. Volume
    /// is nonnegative (default 1). Pitch varies around 1 by at most `pitch_jitter` in `0..1`
    /// (default 0). Each cue suppresses repeats for `min_interval` seconds (default 0).
    pub fn drain_sounds(&mut self, now: f64, mut play: impl FnMut(&str, f32, f32, u32)) {
        for cue in self.sound_queue.drain(..) {
            if cue.last.get().is_some_and(|t| now < t + cue.min_interval) {
                continue;
            }
            cue.last.set(Some(now));
            self.sound_seed = self
                .sound_seed
                .wrapping_mul(1664525)
                .wrapping_add(1013904223);
            let jitter = 2. * (self.sound_seed as f32 / u32::MAX as f32) - 1.;
            play(
                &cue.sound,
                cue.volume,
                1. + jitter * cue.pitch_jitter,
                self.sound_seed,
            );
        }
    }
    /// Bring a loaded screen to the front of its layer and restart entry and sheet playback.
    /// Optional `enter` and `exit` animations require a duration in seconds. Delay and
    /// child stagger default to zero seconds. Times and scale must be finite and nonnegative.
    /// By default easing is linear, input is blocked and no fade, slide or scale is applied.
    /// Reduced motion skips delays and limits each animation to 50 ms.
    pub fn push(&mut self, screen: ScreenId) {
        let fresh = !self.stack.contains(&screen);
        amper_client_core::heap_scope!(Ui);
        if let Some(index) = self.stack.iter().position(|id| *id == screen) {
            self.stack.remove(index);
        }
        if self
            .screen(screen)
            .is_some_and(|s| s.doc.layer == LayerName::Modal)
        {
            self.end_press();
            self.hover = None;
            self.scroll_drag = None;
        }
        if self.stack.len() < self.stack.capacity() && self.screen(screen).is_some() {
            let opened = self.screen_mut(screen);
            opened.sheet_start = None;
            if fresh {
                // Nothing moved the lists while the screen was closed.
                for instance in &mut opened.dom.instances {
                    instance.velocity = 0.;
                }
            }
            self.stack.push(screen);
            self.play(screen, false);
            if fresh {
                self.cue(
                    screen,
                    self.screen(screen).unwrap().doc.root,
                    SoundEvent::Open,
                );
            }
            self.sort_stack();
        }
    }

    fn play(&mut self, id: ScreenId, exit: bool) -> bool {
        let start = self.time.now;
        let reduced = self.reduce_motion;
        let mut duration = 0f32;
        let mut blocked = false;
        for a in self
            .screen(id)
            .unwrap()
            .doc
            .nodes
            .iter()
            .filter_map(|n| n.animations[usize::from(exit)])
        {
            duration = duration.max(if reduced {
                a.duration.min(0.05)
            } else {
                a.delay + a.duration
            });
            blocked |= matches!(a.input, crate::data::During::Block);
        }
        self.screen_mut(id).playback = (duration > 0.).then_some(Playback {
            exit,
            start,
            end: start + duration as f64,
            blocked,
            reduced,
        });
        if duration > 0. && blocked {
            // The transition can be over before the next frame hands these on.
            self.access_requests
                .retain(|request| request.action == accesskit::Action::Focus);
        }
        if duration > 0. && (blocked || exit) {
            self.end_press();
            self.hover = None;
            self.scroll_drag = None;
            self.pointer_captured = false;
        }
        duration > 0.
    }

    /// Replace the top screen of the incoming layer, overlapping exit and entry.
    pub fn replace(&mut self, id: ScreenId) {
        if let Some(s) = self.screen(id) {
            self.pop(s.doc.layer);
            self.push(id);
        }
    }

    /// True when the last stack animation on this screen has finished.
    /// Also true for an unknown screen or one without playback. Looping sheets do not count.
    pub fn transition_done(&self, id: ScreenId) -> bool {
        self.screen(id).is_none_or(|s| s.playback.is_none())
    }

    pub(crate) fn blocked(&self) -> bool {
        self.stack
            .iter()
            .any(|&id| self.screen(id).unwrap().playback.is_some_and(|p| p.blocked))
    }

    fn exiting(&self, id: ScreenId) -> bool {
        self.screen(id).unwrap().playback.is_some_and(|p| p.exit)
    }

    fn sort_stack(&mut self) {
        let screens = &self.screens;
        // Stable order within a layer, with a bounded stack on the frame path.
        for i in 1..self.stack.len() {
            let layer = |j: usize, stack: &[ScreenId]| {
                screens.get_index(stack[j].0 as usize).unwrap().1.doc.layer
            };
            let mut j = i;
            while j > 0 && layer(j - 1, &self.stack) > layer(j, &self.stack) {
                self.stack.swap(j - 1, j);
                j -= 1;
            }
        }
    }

    pub fn pop(&mut self, layer: LayerName) {
        if let Some(i) = self
            .stack
            .iter()
            .rposition(|&id| !self.exiting(id) && self.screen(id).unwrap().doc.layer == layer)
        {
            let id = self.stack[i];
            #[cfg(any(test, target_os = "ios"))]
            {
                let screen = self.screen_mut(id);
                screen.opening = screen.opening.wrapping_add(1);
            }
            self.cue(id, self.screen(id).unwrap().doc.root, SoundEvent::Close);
            if self.play(id, true) {
                return;
            }
            if self
                .pressed
                .and_then(|id| self.placed_node(id))
                .is_some_and(|p| p.screen == id)
            {
                self.end_press();
            }
            self.stack.remove(i);
            self.placed.retain(|node| node.screen != id);
        }
    }

    pub fn top(&self, layer: LayerName) -> Option<ScreenId> {
        self.stack
            .iter()
            .rev()
            .find(|&&id| !self.exiting(id) && self.screen(id).unwrap().doc.layer == layer)
            .copied()
    }

    fn screen(&self, screen: ScreenId) -> Option<&Screen> {
        self.screens.get_index(screen.0 as usize).map(|(_, s)| s)
    }

    fn screen_mut(&mut self, screen: ScreenId) -> &mut Screen {
        self.screens.get_index_mut(screen.0 as usize).unwrap().1
    }

    pub fn model(&mut self) -> &mut Model {
        &mut self.model
    }

    pub fn values(&self) -> &Model {
        &self.model
    }

    pub fn register_widget(&mut self, name: &str, widget: Box<dyn Widget>) {
        amper_client_core::heap_scope!(Ui);
        self.widgets.insert(name.to_owned(), widget);
    }

    pub fn invalidate_measure(&mut self, node: NodeRef) {
        if let Some((_, screen)) = self
            .screens
            .iter_mut()
            .find(|(_, s)| s.dom.instances.iter().any(|i| i.id == node))
            && let Some(instance) = screen.dom.instances.iter().find(|i| i.id == node)
        {
            screen.dom.tree.mark_dirty(instance.node).unwrap();
            screen.dom.dirty = true;
        }
    }

    pub fn invalidate_widget(&mut self, name: &str) {
        let widget = self.widgets.get_index_of(name);
        if widget.is_none() {
            return;
        }
        for (_, screen) in &mut self.screens {
            for instance in &screen.dom.instances {
                if screen.doc.nodes[instance.def].widget == widget {
                    screen.dom.tree.mark_dirty(instance.node).unwrap();
                    screen.dom.dirty = true;
                }
            }
        }
    }

    /// The node with id `name` in `screen`: the first in tree order. A screen with
    /// `size_classes` may write a node once per class under different parents; there the
    /// lookup skips a copy that the class the current window gives hides (it or a node above
    /// it has `visible: false` in that class's look). A binding or a list's row count never
    /// makes it skip a copy.
    ///
    /// The class is known once the window size is: after [Ui::set_viewport] or a layout,
    /// which the client does at the start of every frame. Before that, in a game's init, the
    /// lookup goes by the nodes' own looks, so a [NodeRef] taken then may name a copy the
    /// class hides.
    ///
    /// A [NodeRef] names one copy. After [Ui::size_class] changes, a game that keeps
    /// references to per-class copies asks again.
    pub fn node(&self, screen: ScreenId, name: &str) -> Option<NodeRef> {
        let s = self.screen(screen)?;
        let class = s.doc.pick(self.viewport, self.scale_factor);
        s.named(name, class).map(|i| s.dom.instances[i].id)
    }

    /// Where the last layout put `node`, in physical pixels; `None` while it is hidden or
    /// not laid out yet. The frame lays the UI out after the game's UI pass, so a pass reads
    /// the layout of the model as the pass before left it: a slot written now (a `visible`
    /// flag, a text) moves the rects for the next pass, or at once after [Ui::layout].
    pub fn node_rect(&self, node: NodeRef) -> Option<Rect> {
        self.placed_node(node).map(|p| p.rect)
    }

    /// The last composed text in logical pixels. Returns `None` for an unplaced node
    /// or one with no composed text. Layout alone does not compose a new frame.
    pub fn text_metrics(&self, node: NodeRef) -> Option<crate::TextMetrics> {
        self.instance(self.placed_node(node)?).text_metrics
    }

    /// The name (`id`) a screen gave `node`, while the node is laid out. Rows of a `repeat`
    /// share their item's names.
    pub fn node_name(&self, node: NodeRef) -> Option<&str> {
        self.placed_node(node).map(|p| self.spec(p).name.as_str())
    }

    /// Every placed label failing its screen rules on the last composed frame.
    pub fn text_violations(&self) -> impl Iterator<Item = crate::TextViolation<'_>> {
        self.placed.iter().filter_map(|&p| self.violation(p))
    }

    fn violation(&self, p: Placed) -> Option<crate::TextViolation<'_>> {
        let screen = self.screen(p.screen)?;
        let instance = &screen.dom.instances[p.i];
        let metrics = instance.text_metrics?;
        let floor = screen.doc.min_text_px;
        let below_floor = metrics.font_size < floor;
        let truncated = screen.doc.no_truncation && metrics.truncated;
        if !below_floor && !truncated {
            return None;
        }
        let spec = &screen.doc.nodes[instance.def];
        let src = &spec.origin;
        Some(crate::TextViolation {
            origin: crate::NodeOrigin {
                file: &src.file,
                pointer: &src.pointer,
                via: &src.via,
            },
            id: &spec.name,
            row: instance.repeated,
            below_floor,
            truncated,
            floor,
            font_size: metrics.font_size,
        })
    }

    /// Where the screen data wrote `node`, while its screen is loaded.
    pub fn node_origin(&self, node: NodeRef) -> Option<crate::NodeOrigin<'_>> {
        self.screens.values().find_map(|screen| {
            let instance = screen.dom.instances.iter().find(|i| i.id == node)?;
            let origin = &screen.doc.nodes[instance.def].origin;
            Some(crate::NodeOrigin {
                file: &origin.file,
                pointer: &origin.pointer,
                via: &origin.via,
            })
        })
    }

    /// The node under the pointer: the topmost control or `interactive` box that would take a
    /// click there, as of the last `UiInput::Pointer` and the layout it was tested against.
    /// `None` when the pointer is over no such node, has left, or the node is no longer shown.
    pub fn hovered(&self) -> Option<NodeRef> {
        self.hover.filter(|&node| self.placed_node(node).is_some())
    }

    /// The topmost pointer target at a point in physical pixels, using the last layout.
    pub fn hit(&self, point: Vec2) -> Option<NodeRef> {
        self.hit_placed(point).map(|p| self.instance(p).id)
    }

    /// Whether the UI would consume a press at this point in physical pixels.
    /// A modal also consumes presses in its backdrop, and the inspector (`dev`) every press.
    pub fn captures_pointer(&self, point: Vec2) -> bool {
        self.blocked() || self.inspecting() || self.modal_open() || self.hit(point).is_some()
    }

    /// Whether the UI consumed the current press. Capture persists when the pointer moves
    /// off the target and ends on release or [UiInput::PointerLeft]. Always true while the
    /// inspector (`dev`) is on: it takes every press.
    pub fn pointer_captured(&self) -> bool {
        self.blocked() || self.pointer_captured || self.inspecting()
    }

    fn modal_open(&self) -> bool {
        self.top(LayerName::Modal).is_some()
    }

    /// Whether the inspector (`dev`) is on and so has the pointer.
    #[cfg(feature = "dev")]
    fn inspecting(&self) -> bool {
        self.inspector.is_some()
    }

    #[cfg(not(feature = "dev"))]
    fn inspecting(&self) -> bool {
        false
    }

    pub fn world(&mut self) -> &mut WorldUi {
        &mut self.world
    }

    /// Shape sample strings at import time. Bake one loaded face at 32 or 48 texels per em.
    pub fn bake_font_atlas(
        &mut self,
        name: &str,
        em: u16,
        samples: &[&str],
    ) -> Result<amper_assets::font::FontAtlas, Error> {
        self.text.bake_atlas(name, em, samples)
    }

    /// Install imported glyphs after loading the named font. Names that play the same file share
    /// the glyphs of all atlases installed for it.
    pub fn install_font_atlas(
        &mut self,
        name: &str,
        atlas: amper_assets::font::FontAtlas,
    ) -> Result<(), Error> {
        self.text.install_atlas(name, atlas)
    }

    /// Select raster text (Mobile) or 32/48 texel MSDF outlines (Medium/High).
    pub fn set_text_quality(&mut self, quality: amper_render::Preset) {
        self.text.quality = quality;
    }

    /// Queue a paragraph at the given pixel origin. Returns its wrapped size.
    pub fn rich_text(&mut self, text: &mut crate::RichText, rect: Rect, seconds: f32) -> Vec2 {
        text.reduced = self.reduce_motion;
        self.text.queue_rich(text, rect, seconds)
    }

    pub fn immediate(&mut self) -> Draw2d<'_> {
        Draw2d {
            quads: &mut self.immediate,
        }
    }

    /// Drops the quads, rich text and world UI queued for this frame. The client calls it in a
    /// frame that draws no UI, so that nothing piles up until the next one that does.
    pub fn discard_immediate(&mut self) {
        self.world.discard_immediate();
        self.discard_queued();
    }

    fn discard_queued(&mut self) {
        self.immediate.clear();
        self.text.discard_rich();
        #[cfg(feature = "dev")]
        self.previews.clear();
    }

    /// The player's saved UI scale. The client applies it every frame.
    pub fn set_scale(&mut self, scale: f32) {
        if scale.is_finite() {
            self.user_scale = scale.clamp(0.25, 4.0);
        }
    }

    /// A game-chosen presentation scale (for example a portrait browser layout) that wins
    /// over the saved scale until cleared with `None`. The saved preference is unchanged.
    pub fn set_scale_override(&mut self, scale: Option<f32>) {
        self.scale_override = scale
            .filter(|scale| scale.is_finite())
            .map(|scale| scale.clamp(0.25, 4.0));
    }

    /// How the UI turns the window size into layout units.
    ///
    /// [`UiScale::Reference`], the default, is the behaviour every desktop game already has.
    /// A game that also runs on a phone opts into [`UiScale::Auto`], which keeps text and
    /// touch targets readable on a small, high-density screen. The policy is set once; the
    /// client applies the player's saved scale on top every frame.
    pub fn set_scale_policy(&mut self, policy: UiScale) {
        self.scale_policy = policy;
    }

    pub fn scale_policy(&self) -> UiScale {
        self.scale_policy
    }

    /// The window's device pixel ratio: physical pixels per logical pixel. The client keeps
    /// it current; [`UiScale::Auto`] uses it to keep a unit at least one logical pixel.
    pub fn set_scale_factor(&mut self, factor: f32) {
        if factor.is_finite() {
            self.scale_factor = factor.clamp(0.1, 16.0);
        }
    }

    pub fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// The insets of the usable screen, in logical pixels; [`SafeArea::ZERO`] on a desktop.
    ///
    /// The client sets these from the browser's `env(safe-area-inset-*)` values, or from the
    /// native mobile shell later, and every screen lays out inside what is left. A node placed
    /// past that rectangle still shows, so a backdrop can cover the whole window. A game can
    /// also read the value to place its own touch controls clear of a notch or a home
    /// indicator. Negative and non-finite edges become zero.
    pub fn set_safe_area(&mut self, area: SafeArea) {
        self.safe_area = area.sanitized();
    }

    pub fn safe_area(&self) -> SafeArea {
        self.safe_area
    }

    /// The rectangle screens lay out in: the window less the safe-area insets, in physical
    /// pixels. Equal to the whole viewport while the insets are zero.
    pub fn safe_rect(&self) -> Rect {
        let size = Vec2::new(self.viewport[0] as f32, self.viewport[1] as f32);
        self.safe_area.physical(self.scale_factor).rect(size)
    }

    /// Physical pixels per layout unit for the current window, policy and saved scale. A
    /// screen with a `max_scale` can use less: see [`screen_scale`](Self::screen_scale).
    pub fn layout_scale(&self) -> f32 {
        self.capped_scale(None)
    }

    /// Physical pixels per layout unit on `screen`: [`layout_scale`](Self::layout_scale), held
    /// to the screen's `max_scale`. `None` when the screen is not loaded.
    pub fn screen_scale(&self, screen: ScreenId) -> Option<f32> {
        Some(self.capped_scale(self.screen(screen)?.doc.max_scale))
    }

    /// The player's own scale applies on top of the cap, so larger text stays a choice.
    fn capped_scale(&self, max_scale: Option<f32>) -> f32 {
        let viewport = self.viewport_rect().size;
        let base = self.scale_policy.base(viewport, self.scale_factor);
        max_scale.map_or(base, |max| base.min(max * self.scale_factor))
            * self.scale_override.unwrap_or(self.user_scale)
    }

    /// The size class `screen` takes for the current window: the first of its `size_classes`
    /// whose bounds hold, or `None` when none does or it has none. The next layout dresses the
    /// screen in it, so a game can read it in its UI pass, for example to pick a UI scale.
    pub fn size_class(&self, screen: ScreenId) -> Option<&str> {
        let doc = &self.screen(screen)?.doc;
        doc.pick(self.viewport, self.scale_factor)
            .map(|class| doc.size_classes[class].name.as_str())
    }

    /// Records the window size before the game's UI pass, so [`Ui::orientation`] and
    /// [`Ui::orientation_changed`] are current while the game lays out. The frame's own
    /// [`Ui::layout`] call afterwards uses the same size.
    pub fn set_viewport(&mut self, size: [u32; 2]) {
        self.viewport = size;
        // A minimized window is no rotation, so its zero size leaves the orientation alone.
        if size.contains(&0) {
            self.orientation_changed = false;
            return;
        }
        let orientation = Orientation::of(size);
        self.orientation_changed = orientation != self.orientation;
        self.orientation = orientation;
    }

    /// The window size in physical pixels, as last recorded by [`Ui::set_viewport`],
    /// [`Ui::layout`] or [`Ui::compose`].
    pub fn viewport(&self) -> [u32; 2] {
        self.viewport
    }

    /// Which way round the window is: [`Orientation::Portrait`] when it is taller than wide.
    pub fn orientation(&self) -> Orientation {
        self.orientation
    }

    /// True when the last observation of the window size saw a new orientation, which is how
    /// a layout learns about a rotation. The client records the size before the game's UI
    /// pass, so the game reads a rotation on the frame it happens; the layout that follows
    /// the pass clears it again.
    pub fn orientation_changed(&self) -> bool {
        self.orientation_changed
    }

    /// Limit element shake independently of other feedback.
    pub fn set_screen_shake(&mut self, shake: crate::ScreenShake) {
        self.shake = shake;
    }

    pub fn set_reduce_motion(&mut self, reduce: bool) {
        if reduce && !self.reduce_motion {
            for screen in self.screens.values_mut() {
                for instance in &mut screen.dom.instances {
                    instance.velocity = 0.;
                }
            }
        }
        self.reduce_motion = reduce;
    }

    pub fn set_target_format(&mut self, format: wgpu::TextureFormat) {
        if self.target != format {
            self.target = format;
            self.renderer = None;
        }
    }

    /// Set a node's mask to a registered atlas image. Passing None clears the node's
    /// mask so it inherits the nearest ancestor mask.
    pub fn set_mask(&mut self, node: NodeRef, image: Option<&str>) -> bool {
        if image.is_some_and(|name| !self.images.has_mask_image(name)) {
            return false;
        }
        for (_, screen) in &mut self.screens {
            if let Some(instance) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                amper_client_core::heap_scope!(Ui);
                instance.mask_override = Some(image.map(str::to_owned));
                return true;
            }
        }
        false
    }

    /// Set the base rotation of a node around a pivot in unit box coordinates.
    /// Passing no pivot selects the centre.
    pub fn set_rotation(&mut self, node: NodeRef, degrees: f32, pivot: Option<Vec2>) -> bool {
        let pivot = pivot.unwrap_or(Vec2::splat(0.5));
        if !degrees.is_finite() || !pivot.cmpge(Vec2::ZERO).all() || !pivot.cmple(Vec2::ONE).all() {
            return false;
        }
        for (_, screen) in &mut self.screens {
            if let Some(instance) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                instance.rotation_override = Some((degrees, pivot));
                return true;
            }
        }
        false
    }

    /// Set extra advance between glyphs in reference units.
    pub fn set_letter_spacing(&mut self, node: NodeRef, spacing: f32) -> bool {
        if !spacing.is_finite() {
            return false;
        }
        for (_, screen) in &mut self.screens {
            if let Some(i) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                i.run.spacing_override = Some(spacing);
                return true;
            }
        }
        false
    }

    /// Tile an atlas image at its native size times the scale, or restore stretching with None.
    pub fn set_image_tile(&mut self, node: NodeRef, scale: Option<f32>) -> bool {
        if scale.is_some_and(|s| !s.is_finite() || s <= 0.0) {
            return false;
        }
        for (_, screen) in &mut self.screens {
            if let Some(i) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                let spec = &screen.doc.nodes[i.def];
                if scale.is_some() && (spec.kind == WidgetKind::Nine || spec.visual.sheet.is_some())
                {
                    return false;
                }
                i.tile_override = Some(scale);
                return true;
            }
        }
        false
    }

    /// Multiply the destination by the node's atlas images and skins.
    pub fn set_image_multiply(&mut self, node: NodeRef, multiply: bool) -> bool {
        for (_, screen) in &mut self.screens {
            if let Some(i) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                i.multiply_override = Some(multiply);
                return true;
            }
        }
        false
    }

    /// Restart the shake declared on a node, including unbound containers.
    /// Returns false for an unknown node or missing shake settings.
    pub fn shake(&mut self, node: NodeRef) -> bool {
        for (_, screen) in &mut self.screens {
            if let Some(i) = screen.dom.instances.iter_mut().find(|i| i.id == node)
                && screen.doc.nodes[i.def].shake.is_some()
            {
                i.feedback.shake(self.time.now);
                return true;
            }
        }
        false
    }

    pub fn tween(&mut self, node: NodeRef, target: Motion, seconds: f32, easing: Easing) -> bool {
        for (_, screen) in &mut self.screens {
            if let Some(instance) = screen.dom.instances.iter_mut().find(|i| i.id == node) {
                let from = instance
                    .tween
                    .map_or_else(Motion::default, |t| t.sample(self.time.now));
                let duration = if self.reduce_motion {
                    seconds.min(0.05)
                } else {
                    seconds
                };
                instance.tween = Some(Tween {
                    from,
                    to: target,
                    start: self.time.now,
                    duration,
                    easing,
                });
                return true;
            }
        }
        false
    }

    pub fn actions(&self) -> &[UiAction] {
        &self.actions
    }

    /// Actions lost since this `Ui` was made because the buffer was full. The first one is also
    /// logged. A game that calls [`Self::clear_actions`] once a frame should always read 0.
    pub fn dropped_actions(&self) -> u64 {
        self.dropped_actions
    }

    pub fn intern_action(&mut self, name: &str) -> TextRef {
        amper_client_core::heap_scope!(Ui);
        TextRef(self.names.insert_full(name.to_owned(), ()).0 as u32)
    }

    pub fn action_name(&self, id: TextRef) -> Option<&str> {
        self.names
            .get_index(id.0 as usize)
            .map(|(s, ())| s.as_str())
    }

    /// Route input received between UI passes. Model changes take effect immediately,
    /// but their actions belong to the next pass, even if the last pass filled its buffer.
    pub fn host_input<R>(&mut self, route: impl FnOnce(&mut Self) -> R) -> R {
        std::mem::swap(&mut self.actions, &mut self.host_actions);
        let result = route(self);
        std::mem::swap(&mut self.actions, &mut self.host_actions);
        result
    }

    /// Discard the previous pass and publish any intervening host actions once.
    /// Call before dispatching the current frame's controls.
    pub fn clear_actions(&mut self) {
        self.actions.clear();
        self.actions.append(&mut self.host_actions);
    }

    /// Measure the distinct glyph tiles requested by the frames composed in `draw`.
    /// Includes failed placements and cached runs, excluding speculative ASCII warming.
    /// The closure operates on this UI, so layout and scale changes persist.
    #[doc(hidden)]
    #[cfg(feature = "dev")]
    pub fn measure_glyph_pages(&mut self, draw: impl FnOnce(&mut Self)) -> crate::GlyphReport {
        self.text.start_report();
        draw(self);
        self.text.finish_report()
    }

    /// Measurement plumbing for headless tests, returning glyph then image usage after upload.
    #[doc(hidden)]
    #[cfg(feature = "dev")]
    pub fn atlas_usage(&self) -> Option<[AtlasUsage; 2]> {
        self.renderer
            .as_ref()
            .map(|renderer| renderer.atlas_usage(&self.text, &self.images))
    }

    pub fn stats(&self) -> UiStats {
        self.stats
    }

    /// Update the retained layout explicitly before using it for hit-testing in
    /// a headless host. The pass hook also uses the render viewport automatically.
    pub fn layout(&mut self, size: [u32; 2]) {
        amper_client_core::heap_scope!(Ui);
        self.set_viewport(size);
        if size.contains(&0) {
            self.placed.clear();
            return;
        }
        self.build();
    }

    pub fn update(&mut self, time: FrameTime, _sockets: &dyn Sockets, _view_projection: Mat4) {
        let dt = (time.now - self.time.now).max(0.) as f32;
        self.time = time;
        for i in (0..self.stack.len()).rev() {
            let id = self.stack[i];
            if let Some(play) = self.screen(id).unwrap().playback
                && time.now >= play.end
            {
                self.screen_mut(id).playback = None;
                if play.exit {
                    self.stack.remove(i);
                    self.placed.retain(|p| p.screen != id);
                }
            }
        }
        for i in 0..self.placed.len() {
            let p = self.placed[i];
            let v = self.instance(p).velocity;
            if v == 0.
                || self
                    .scroll_drag
                    .is_some_and(|drag| drag.node == self.instance(p).id)
            {
                continue;
            }
            let decay = (-9. * dt).exp();
            let before = self.instance(p).scroll;
            self.scroll_by(p, v * (1. - decay) / 9.);
            let inst = &mut self.screen_mut(p.screen).dom.instances[p.i];
            inst.velocity = if v.abs() < 1. || (dt > 0. && before == inst.scroll) {
                0.
            } else {
                v * decay
            };
        }
        self.world.advance();
    }

    fn viewport_rect(&self) -> Rect {
        Rect::new(
            Vec2::ZERO,
            Vec2::new(self.viewport[0] as f32, self.viewport[1] as f32),
        )
    }

    fn build(&mut self) {
        let safe = self.safe_rect();
        self.text.scale_factor = self.scale_factor;
        self.placed.clear();
        self.stats.layout_passes = 0;
        let (viewport, scale_factor) = (self.viewport, self.scale_factor);
        for index in 0..self.stack.len() {
            let id = self.stack[index];
            let scale = self.screen_scale(id).unwrap();
            let window = (viewport, scale, safe, scale_factor);
            let screen = self.screens.get_index_mut(id.0 as usize).unwrap().1;
            let pending = screen.pending_focus.take();
            if let Some(node) = pending {
                screen.focus = Some(node);
            }
            let class = screen.doc.pick(viewport, scale_factor);
            let restyled = screen.wear(class);
            // Each screen against the window it was last laid out for, so one pushed again
            // after a resize catches up too.
            let resized = screen.dom.lay_out_for(window);
            let mut build = Build {
                now: self.time.now,
                model: &self.model,
                widgets: &self.widgets,
                fonts: &self.fonts,
                text: &mut self.text,
                next: &mut self.next_node,
                viewport: safe.size,
                scale,
                resized: resized || restyled,
                focus: screen.focus,
            };
            self.stats.layout_passes += screen.dom.calculate(&screen.doc, &mut build);
            let parent = Placed {
                screen: id,
                i: screen.dom.root,
                rect: safe,
                rotation: Rotation::IDENTITY,
                // Screens lay out inside the insets, but a backdrop may reach the window's edges.
                clip: Rect::new(
                    Vec2::ZERO,
                    Vec2::new(viewport[0] as f32, viewport[1] as f32),
                ),
                enabled: true,
                opacity: 1.0,
                scale,
                tint: [1.0; 4],
                foreground: None,
                mask: None,
                inside: 0,
                scroll: None,
            };
            let focus = screen.focus;
            let entering = screen.playback.is_some_and(|play| !play.exit);
            let start = self.placed.len();
            self.place_screen(parent);
            if pending.is_some()
                && let Some(p) = focus.and_then(|node| self.placed_node(node))
                // A fading or sliding screen may not take input yet, but it can already scroll.
                && (self.focusable(p) || (entering && self.enabled_control(p)))
                && self.reveal(p)
            {
                // Use the new scroll offsets for both hit testing and painting this frame.
                self.placed.truncate(start);
                self.place_screen(parent);
            }
        }
        self.reveal_caret();
    }

    fn place_screen(&mut self, parent: Placed) {
        let screen = self.screens.get_index(parent.screen.0 as usize).unwrap().1;
        Placement {
            window: parent.rect.size,
            shake: self.shake,
            reduce: self.reduce_motion,
            out: &mut self.placed,
            images: &self.images,
            screen: parent.screen,
            now: self.time.now,
            scale: parent.scale,
        }
        .walk(screen, screen.dom.root, parent, Vec2::ZERO);
    }

    /// Scrolls the focused field's text so its caret stays inside the field.
    fn reveal_caret(&mut self) {
        let Some(p) = self.focused() else {
            return;
        };
        let scale = (p.scale / self.screen_scale(p.screen).unwrap()).max(0.01);
        let password = self.spec(p).password;
        let instance = &mut self.screen_mut(p.screen).dom.instances[p.i];
        let Some(edit) = &mut instance.edit else {
            return;
        };
        // Text that fits up to the field's right edge stays where it always was.
        let view = ((p.rect.size.x - TEXT_INSET * p.scale - 1.0) / scale).max(0.0);
        let caret = instance
            .run
            .caret(edit.display_index(edit.caret(), password));
        let end = (instance.run.size.x - view).max(0.0);
        edit.scroll = edit.scroll.clamp(caret - view, caret).clamp(0.0, end);
    }

    /// Compose viewport quads without a GPU. The result can be uploaded by a host
    /// or inspected through `stats` in a headless frame.
    pub fn compose(&mut self, size: [u32; 2], view_projection: Mat4) {
        amper_client_core::heap_scope!(Ui);
        #[cfg(not(target_arch = "wasm32"))]
        let start = std::time::Instant::now();
        self.text.begin();
        if !size.contains(&0) {
            self.images.begin(self.renderer.is_none());
        }
        self.layout(size);
        if size.contains(&0) {
            self.world_range = 0..0;
            self.ui_range = 0..0;
            self.paint.clear();
            self.discard_queued();
            self.stats = UiStats::default();
            return;
        }
        self.paint(view_projection);
        #[cfg(feature = "dev")]
        for &p in &self.placed {
            let violation = self.violation(p);
            let flags = violation
                .as_ref()
                .map_or(0, |v| u8::from(v.below_floor) + 2 * u8::from(v.truncated));
            if self.instance(p).reported.replace(flags) != flags
                && let Some(issue) = violation
            {
                eprintln!("{issue}");
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.stats.cpu = start.elapsed();
        }
    }

    fn paint(&mut self, camera: Mat4) {
        let viewport = self.viewport_rect();
        let scale = self.layout_scale();
        self.paint.clear();
        self.paint.clip = viewport;
        if self.assets.theme_changed {
            self.world
                .set_theme_number(self.assets.number_style.clone());
            self.assets.theme_changed = false;
        }
        self.world.draw(
            camera,
            viewport.size,
            scale,
            self.reduce_motion,
            &mut self.text,
            &mut self.paint,
        );
        self.world_range = 0..self.paint.instances.len() as u32;

        self.track_faces();
        let now = self.time.now;
        let focus_screen = self.focus_screen();
        let modal = self.top(LayerName::Modal);
        for group in self.placed.chunk_by(|a, b| a.screen == b.screen) {
            // Lower screens can use the entire frame budget before the modal that owns input. The
            // raised limit holds for the rest of the frame, for its tooltip and rich text.
            if Some(group[0].screen) == modal {
                self.paint.limit = self.paint.instances.len() + crate::draw::MAX_QUADS;
            }
            for (index, placed) in group.iter().enumerate() {
                // A scrollbar lies over its own content and under whatever comes after it.
                while let Some((_, bar)) = self.scrollbars.pop_if(|(end, _)| *end <= index) {
                    paint_scrollbar(&self.screens, bar, &mut self.paint);
                }
                // Text is laid out at its own screen's scale.
                let scale = self.screen_scale(placed.screen).unwrap();
                let screen = self
                    .screens
                    .get_index_mut(placed.screen.0 as usize)
                    .unwrap()
                    .1;
                let instance = &mut screen.dom.instances[placed.i];
                let spec = &screen.doc.nodes[instance.def];
                if spec.scrollbar && spec.kind.scrolls() {
                    self.scrollbars.push((index + 1 + placed.inside, *placed));
                }
                self.paint.mask = placed.mask;
                self.paint.rotation = placed.rotation;
                self.paint.clip = placed.clip;
                self.paint.local_clip = None;
                let focused =
                    screen.focus == Some(instance.id) && focus_screen == Some(placed.screen);
                if spec.kind == WidgetKind::Tooltip {
                    instance.text_metrics = None;
                    continue;
                }
                let face = instance.face.expect("faces are tracked before painting");
                let settled = Look::of(spec, face, placed.foreground, instance.colour);
                // A change of state under way blends the colours and cross-fades the skin.
                let fade = instance
                    .fade
                    .map(|fade| (fade.from, fade.progress(now)))
                    .filter(|(_, progress)| *progress < 1.0);
                let mut look =
                    fade.map_or(settled, |(from, progress)| from.blend(settled, progress));
                if self.palette == accessibility::Palette::HighContrast
                    && (spec.kind.has_text() || spec.kind.focusable())
                {
                    look.background = match face.pointer {
                        Pointer::Pressed => [0.16, 0.16, 0.16, 1.],
                        Pointer::Hover => [0.08, 0.08, 0.08, 1.],
                        Pointer::Away if face.selected => [0., 0.12, 0.22, 1.],
                        Pointer::Away => [0., 0., 0., 1.],
                    };
                    look.gradient_to = look.background;
                    look.colour = [1.; 4];
                    look.dim = if placed.enabled { 1. } else { 0.7 };
                }
                if self.palette != accessibility::Palette::Original
                    && (face.selected
                        || matches!(
                            spec.kind,
                            WidgetKind::Progress
                                | WidgetKind::Bar
                                | WidgetKind::Radial
                                | WidgetKind::Slider
                        ))
                {
                    look.colour = self.palette.inks()[0];
                }
                let opacity = placed.opacity * look.dim;
                let tint = |colour: Rgba| {
                    alpha(std::array::from_fn(|i| colour[i] * placed.tint[i]), opacity)
                };
                let colour = if let Some(pop) = spec.pop
                    && !self.reduce_motion
                {
                    let t = instance.feedback.punch(pop.seconds, now);
                    tint(std::array::from_fn(|i| {
                        look.colour[i] + (pop.flash[i] - look.colour[i]) * t
                    }))
                } else {
                    tint(look.colour)
                };
                let mut width = spec.visual.border_width * placed.scale;
                let border = if focused {
                    width = width.max(2.0 * placed.scale);
                    if self.palette == accessibility::Palette::Original {
                        spec.visual.focus
                    } else {
                        self.palette.inks()[0]
                    }
                } else {
                    look.border
                };
                let rect = placed.rect;
                let radius = spec.visual.radius * placed.scale;
                let fill = if look.gradient_to == look.background {
                    Brush::Solid {
                        radius,
                        border: tint(border),
                        width,
                    }
                } else {
                    Brush::Gradient {
                        radius,
                        border: tint(border),
                        width,
                        to: tint(look.gradient_to),
                        angle: look.angle,
                    }
                };
                self.paint.add(rect, tint(look.background), fill);
                let fill = crate::draw::ImageFill {
                    cell: None,
                    slice: Some((spec.visual.slice, placed.scale)),
                    tile_scale: instance
                        .tile_override
                        .unwrap_or(spec.visual.tile_scale)
                        .map(|s| s * placed.scale),
                    multiply: instance.multiply_override.unwrap_or(spec.visual.multiply),
                };
                let skins = [
                    fade.and_then(|(from, progress)| Some((from.image(spec)?, 1.0 - progress)))
                        .filter(|(name, _)| Some(*name) != settled.image(spec)),
                    settled.image(spec).map(|name| {
                        let arriving = fade.filter(|(from, _)| from.image(spec) != Some(name));
                        (name, arriving.map_or(1.0, |(_, progress)| progress))
                    }),
                ];
                let skinned = skins.iter().any(Option::is_some);
                for (name, weight) in skins.into_iter().flatten() {
                    let tinted = alpha(tint(look.tint), weight);
                    self.images.draw(name, rect, fill, tinted, &mut self.paint);
                }
                if skinned && focused {
                    // The skin covers the fill's border: the focus ring goes over it.
                    let ring = Brush::Solid {
                        radius,
                        border: tint(border),
                        width,
                    };
                    self.paint.add(rect, [0.0; 4], ring);
                }
                match spec.kind {
                    WidgetKind::Image | WidgetKind::Icon | WidgetKind::Nine => {
                        let slice = (spec.kind == WidgetKind::Nine)
                            .then_some((spec.visual.slice, placed.scale));
                        if !self.images.draw_target(
                            &instance.image,
                            rect,
                            spec.visual.radius * placed.scale,
                            fill.multiply,
                            tint(look.tint),
                            &mut self.paint,
                        ) {
                            self.images.draw(
                                &instance.image,
                                rect,
                                crate::draw::ImageFill {
                                    slice,
                                    cell: spec.visual.sheet.map(|sheet| {
                                        sheet.cell(now - *screen.sheet_start.get_or_insert(now))
                                    }),
                                    ..fill
                                },
                                tint(look.tint),
                                &mut self.paint,
                            );
                        }
                    }
                    WidgetKind::Progress | WidgetKind::Bar | WidgetKind::Slider => {
                        let height = if spec.kind == WidgetKind::Slider {
                            (rect.size.y * 0.3).max(1.0)
                        } else {
                            rect.size.y
                        };
                        let track = Rect::new(
                            Vec2::new(rect.min.x, rect.center().y - height * 0.5),
                            Vec2::new(rect.size.x, height),
                        );
                        self.paint
                            .add(track, tint([0.12, 0.11, 0.15, 0.95]), Brush::SOLID);
                        let fill = track.size.x * instance.value.clamp(0.0, 1.0);
                        if let Some(drain) = spec.drain
                            && !self.reduce_motion
                        {
                            let end = track.size.x
                                * instance
                                    .feedback
                                    .ghost(drain, instance.value.clamp(0., 1.), now);
                            if end > fill {
                                self.paint.add(
                                    Rect::new(
                                        track.min + Vec2::X * fill,
                                        Vec2::new(end - fill, height),
                                    ),
                                    tint(drain.colour),
                                    Brush::SOLID,
                                );
                            }
                        }
                        self.paint.add(
                            Rect::new(track.min, Vec2::new(fill, height)),
                            colour,
                            Brush::SOLID,
                        );
                        if spec.kind == WidgetKind::Slider {
                            self.paint.add(
                                Rect::new(
                                    track.min + Vec2::new(fill - 3.0, -3.0),
                                    Vec2::new(6.0, height + 6.0),
                                ),
                                colour,
                                Brush::SOLID,
                            );
                        }
                        if instance.threshold > 0.0 {
                            let x = track.min.x + track.size.x * instance.threshold.clamp(0.0, 1.0);
                            self.paint.add(
                                Rect::new(Vec2::new(x, track.min.y), Vec2::new(1.5, height)),
                                tint([1.0; 4]),
                                Brush::SOLID,
                            );
                        }
                    }
                    WidgetKind::Radial => {
                        let side = rect.size.min_element();
                        let radial =
                            Rect::new(rect.center() - Vec2::splat(side * 0.5), Vec2::splat(side));
                        self.paint
                            .add(radial, tint([0.08, 0.07, 0.10, 0.65]), Brush::Radial(1.0));
                        self.paint
                            .add(radial, colour, Brush::Radial(instance.value));
                    }
                    WidgetKind::Custom => {
                        let (_, widget) = self.widgets.get_index(spec.widget.unwrap()).unwrap();
                        let node = NodeView {
                            id: instance.id,
                            name: &spec.name,
                            size: rect.size,
                        };
                        self.custom.clear();
                        widget.draw(
                            &node,
                            &self.model,
                            &mut Draw2d {
                                quads: &mut self.custom,
                            },
                        );
                        let origin = if spec.coordinates == Coordinates::Viewport {
                            Vec2::ZERO
                        } else {
                            rect.min
                        };
                        for quad in &self.custom {
                            self.paint.add(
                                Rect::new(origin + quad.at, quad.size),
                                tint(opaque(quad.color)),
                                Brush::SOLID,
                            );
                        }
                    }
                    _ => {}
                }
                if spec.kind.has_text() {
                    let motion_scale = placed.scale / scale;
                    // The box in whole pixels before any motion. The moving rectangle is rounded
                    // to other pixels in every frame, so the text would fit in some and not in
                    // others.
                    let layout = screen.dom.tree.layout(instance.node).unwrap();
                    let still = (Vec2::new(layout.size.width, layout.size.height) * scale).round();
                    let run = if let Some(overflow) = spec.visual.overflow
                        && spec.kind != WidgetKind::TextInput
                        && motion_scale > 0.0
                    {
                        self.paint.clip_text(rect);
                        self.text.fit(
                            &mut instance.run,
                            self.fonts.get_index(spec.visual.font).unwrap().0,
                            Fit {
                                wrap: spec.visual.wrap,
                                overflow,
                                bounds: still,
                            },
                            instance.fitted.get_or_insert_with(Box::default),
                        )
                    } else {
                        &mut instance.run
                    };
                    let input = spec.kind == WidgetKind::TextInput;
                    let mut available = if spec.visual.overflow.is_some() && !input {
                        still * motion_scale
                    } else {
                        rect.size
                    };
                    if input {
                        available.x = (available.x - TEXT_INSET * placed.scale).max(0.0);
                    }
                    instance.text_metrics = run.metrics(
                        motion_scale,
                        available,
                        self.scale_factor,
                        input || spec.visual.overflow.is_some(),
                    );
                    let run_width = run.size.x * motion_scale;
                    let run_height = run.size.y * motion_scale;
                    let at = if spec.kind.focusable() || instance.position[2].is_some() {
                        let mut x = rect.center().x - run_width * 0.5;
                        if let Some(edit) = &instance.edit {
                            x = rect.min.x + TEXT_INSET * placed.scale - edit.scroll * motion_scale;
                        }
                        Vec2::new(x, rect.center().y - run_height * 0.5).round()
                    } else {
                        rect.min
                    };
                    if spec.kind == WidgetKind::TextInput {
                        // Scrolled text stops at the inset instead of running under the edge.
                        let scrolled = instance.edit.as_ref().is_some_and(|e| e.scroll > 0.0);
                        let inset = Vec2::new(f32::from(scrolled) * TEXT_INSET * placed.scale, 0.0);
                        self.paint
                            .clip_text(Rect::new(rect.min + inset, rect.size - inset));
                    }
                    if focused && let Some(edit) = &instance.edit {
                        paint_edit(
                            &mut self.paint,
                            run,
                            edit,
                            at,
                            motion_scale,
                            colour,
                            spec.password,
                        );
                    }
                    let effect = |colour: Rgba| alpha(tint(colour), look.colour[3]);
                    let effects = LabelEffects {
                        shadow: spec.visual.text_shadow.map(|shadow| LabelShadow {
                            colour: effect(shadow.colour),
                            ..shadow
                        }),
                        outline: spec
                            .visual
                            .text_outline
                            .map(|(colour, width)| LabelOutline {
                                colour: effect(colour),
                                width,
                            }),
                    };
                    let glow = spec.visual.text_glow;
                    let softness = effects.shadow.map_or(0.0, |s| s.softness);
                    if glow.is_some() || softness > 0.0 {
                        let layers = [
                            glow.map(|(ink, radius)| (at, effect(ink), radius)),
                            effects.shadow.filter(|s| s.softness > 0.0).map(|s| {
                                (
                                    (at + Vec2::from(s.offset) * placed.scale).round(),
                                    s.colour,
                                    s.softness,
                                )
                            }),
                        ];
                        self.text.draw_soft_layers(
                            run,
                            layers,
                            scale,
                            motion_scale,
                            &mut self.paint,
                        );
                    }
                    let effects_start = self.paint.instances.len();
                    for layer in effects.layers() {
                        match layer {
                            TextEffect::Shadow(shadow) => {
                                if shadow.softness > 0.0 {
                                    continue;
                                }
                                let at = (at + Vec2::from(shadow.offset) * placed.scale).round();
                                self.text.draw(
                                    run,
                                    at,
                                    motion_scale,
                                    shadow.colour,
                                    &mut self.paint,
                                );
                            }
                            TextEffect::Outline(outline) => {
                                let step = (outline.width * placed.scale).round().max(1.0);
                                for (x, y) in OUTLINE_STEPS {
                                    let at = at + Vec2::new(x, y) * step;
                                    self.text.draw(
                                        run,
                                        at,
                                        motion_scale,
                                        outline.colour,
                                        &mut self.paint,
                                    );
                                }
                            }
                        }
                    }
                    for quad in &mut self.paint.instances[effects_start..] {
                        quad.silhouette();
                    }
                    if let Some(gradient) = spec.visual.text_gradient {
                        self.text.draw_gradient(
                            run,
                            at,
                            motion_scale,
                            colour,
                            gradient,
                            &mut self.paint,
                        );
                    } else {
                        self.text
                            .draw(run, at, motion_scale, colour, &mut self.paint);
                    }
                    if spec.kind == WidgetKind::Toggle && instance.value > 0.5 {
                        self.paint.add(
                            Rect::new(rect.min + Vec2::new(4.0, 4.0), Vec2::splat(4.0)),
                            colour,
                            Brush::SOLID,
                        );
                    }
                }
            }
            for (_, bar) in self.scrollbars.drain(..).rev() {
                paint_scrollbar(&self.screens, bar, &mut self.paint);
            }
        }
        self.paint.clip = viewport;
        self.paint.local_clip = None;
        self.paint_tooltip();
        self.paint.mask = None;
        self.paint.rotation = Rotation::IDENTITY;
        self.text.flush_rich(&self.images, &mut self.paint);
        for quad in self.immediate.drain(..) {
            self.paint.add(
                Rect::new(quad.at, quad.size),
                opaque(quad.color),
                Brush::SOLID,
            );
        }
        #[cfg(feature = "dev")]
        if !self.previews.is_empty() {
            // Reserve the end of the buffer for the editor overlay.
            self.previews
                .truncate(crate::draw::MAX_QUADS.saturating_sub(self.paint.instances.len() + 1024));
            self.paint.instances.append(&mut self.previews);
        }
        #[cfg(feature = "dev")]
        self.paint_dev();
        self.text.finish_faces(&mut self.paint);
        self.ui_range = self.world_range.end..self.paint.instances.len() as u32;
        self.world_range.end = self
            .world
            .exclude_hud(&mut self.paint, self.world_range.end);
        self.stats.quads = self.world_range.len() + self.ui_range.len();
        self.stats.draws =
            usize::from(!self.world_range.is_empty()) + usize::from(!self.ui_range.is_empty());
    }

    /// Notes each placed node's state for this frame and, where it changed and the style
    /// has a `transition`, starts the blend from the look the node has right now.
    fn track_faces(&mut self) {
        let active = self.focus_screen();
        let now = self.time.now;
        for index in 0..self.placed.len() {
            let placed = self.placed[index];
            let (_, screen) = self
                .screens
                .get_index_mut(placed.screen.0 as usize)
                .unwrap();
            let instance = &mut screen.dom.instances[placed.i];
            let spec = &screen.doc.nodes[instance.def];
            let face = Face {
                focused: placed.enabled
                    && active == Some(placed.screen)
                    && screen.focus == Some(instance.id)
                    && spec.visual.state(State::Focused).is_some(),
                selected: instance.selected,
                pointer: if self.pressed == Some(instance.id) {
                    Pointer::Pressed
                } else if self.hover == Some(instance.id) {
                    Pointer::Hover
                } else {
                    Pointer::Away
                },
                disabled: !placed.enabled,
            };
            let Some(previous) = instance.face.replace(face) else {
                continue;
            };
            if previous == face {
                continue;
            }
            instance.fade = spec.visual.transition.map(|(seconds, easing)| {
                let look = |face| Look::of(spec, face, placed.foreground, instance.colour);
                let was = look(previous);
                let from = match instance.fade {
                    Some(fade) => fade.from.blend(was, fade.progress(now)),
                    None => was,
                };
                Fade {
                    from,
                    start: now,
                    seconds: if self.reduce_motion {
                        seconds.min(0.05)
                    } else {
                        seconds
                    },
                    easing,
                }
            });
        }
    }

    fn paint_tooltip(&mut self) {
        let Some(pointer) = self.pointer else {
            return;
        };
        // Find the topmost tooltip whose owning node contains the pointer.
        for placed in self.placed.iter().rev() {
            let screen = self.screens.get_index(placed.screen.0 as usize).unwrap().1;
            let instance = &screen.dom.instances[placed.i];
            if screen.doc.nodes[instance.def].kind != WidgetKind::Tooltip
                || !self.in_scope(placed.screen)
            {
                continue;
            }
            let parent = instance
                .parent
                .and_then(|i| self.placed_instance(placed.screen, i));
            if !parent.is_some_and(|p| {
                p.rect.contains(p.rotation.inverse(pointer)) && p.clip.contains(pointer)
            }) {
                continue;
            }
            let screen = self
                .screens
                .get_index_mut(placed.screen.0 as usize)
                .unwrap()
                .1;
            let instance = &mut screen.dom.instances[placed.i];
            instance.text_metrics =
                instance
                    .run
                    .metrics(1.0, instance.run.size, self.scale_factor, false);
            let padding = Vec2::new(9.0, 5.0);
            let size = instance.run.size + padding * 2.0;
            let min = (pointer + Vec2::new(12.0, 18.0))
                .min(self.paint.clip.max() - size)
                .max(Vec2::ZERO);
            self.paint.mask = placed.mask;
            self.paint.rotation = placed.rotation;
            let min = placed.rotation.inverse(min);
            self.paint.add(
                Rect::new(min, size),
                [0.12, 0.10, 0.14, 0.98],
                Brush::Solid {
                    radius: 4.0,
                    border: [0.5, 0.4, 0.3, 1.0],
                    width: 1.0,
                },
            );
            self.text.draw(
                &mut instance.run,
                (min + padding).round(),
                1.0,
                [1.0; 4],
                &mut self.paint,
            );
            break;
        }
    }
}

impl Ui {
    /// Releases replaced browser atlases after submitting all draws since the last
    /// upload. Call once before the next upload, including for a frame with no quads.
    /// Skip this if any renderer or capture still has commands waiting to submit.
    pub fn frame_submitted(&mut self) {
        if let Some(renderer) = &mut self.renderer {
            renderer.submitted();
        }
    }

    /// Upload the most recently composed quads to the render device.
    pub fn upload(&mut self, gpu: &GpuCx<'_>) {
        self.upload_with_targets(gpu, |_| None);
    }

    /// Uploads the composed UI and resolves named target images to their current colour views.
    /// An image with no available view leaves its background visible.
    pub fn upload_with_targets<'a>(
        &mut self,
        gpu: &GpuCx<'_>,
        color: impl FnMut(TargetId) -> Option<&'a wgpu::TextureView>,
    ) {
        self.upload_counted(gpu, color);
    }

    /// Uploads the composed UI and reports the frame buffer writes.
    pub fn upload_counted<'a>(
        &mut self,
        gpu: &GpuCx<'_>,
        color: impl FnMut(TargetId) -> Option<&'a wgpu::TextureView>,
    ) -> FrameUploads {
        amper_client_core::heap_scope!(Ui);
        if let Some(renderer) = &mut self.renderer {
            renderer.begin_upload();
        }
        if self.paint.instances.is_empty() && !self.images.is_busy() {
            if let Some(renderer) = &mut self.renderer {
                renderer.still = false;
                renderer.shrink_images(gpu, &mut self.images);
                renderer.upload_targets(gpu, &[], color);
            }
            return FrameUploads::default();
        }
        let new = self.renderer.is_none();
        let renderer = self.renderer.get_or_insert_with(|| {
            Renderer::new(
                gpu.device,
                self.target,
                &mut self.images,
                &self.text,
                gpu.collector.clone(),
                gpu.cache,
            )
        });
        let uploads = renderer.upload(
            gpu,
            self.viewport,
            &mut self.paint,
            &mut self.images,
            &mut self.text,
            new,
        );
        renderer.upload_targets(gpu, &self.paint.targets, color);
        uploads
    }
}

impl Ui {
    /// Whether the last upload drew the same interface as the one before it and nothing on it is
    /// about to move. False while a text field is edited, because its caret and the keyboard
    /// answer the player, and while the interface shows a render target.
    pub fn is_still(&self) -> bool {
        self.renderer
            .as_ref()
            .is_some_and(|renderer| renderer.still)
            && self.paint.targets.is_empty()
            && !self.is_editing()
            && !self.is_animating()
    }

    /// Whether a transition, tween or image sheet runs, also between two of its steps.
    fn is_animating(&self) -> bool {
        let now = self.time.now;
        self.stack.iter().any(|&id| !self.transition_done(id))
            || self.placed.iter().any(|&placed| {
                let instance = self.instance(placed);
                instance
                    .tween
                    .is_some_and(|tween| now < tween.start + f64::from(tween.duration))
                    || instance
                        .fade
                        .is_some_and(|fade| now < fade.start + f64::from(fade.seconds))
                    || self.spec(placed).visual.sheet.is_some_and(|sheet| {
                        let start = self.screen(placed.screen).and_then(|s| s.sheet_start);
                        start.is_none_or(|start| sheet.runs(now - start))
                    })
            })
    }
}

impl PassContributor for Ui {
    fn prepare(&mut self, gpu: &GpuCx<'_>, frame: &FrameGpu<'_>) {
        self.compose(frame.size, frame.view_projection);
        self.upload(gpu);
    }

    /// Only world UI that the scene can hide reads it.
    fn reads_scene_depth(&self) -> bool {
        let world = self.world_range.start as usize..self.world_range.end as usize;
        self.paint
            .instances
            .get(world)
            .is_none_or(|instances| instances.iter().any(|instance| instance.hidden_by_scene()))
    }

    fn draw<'p>(&'p self, pass: PassId, rp: &mut wgpu::RenderPass<'p>) {
        self.draw_counted(pass, &mut FramePass::untracked(rp));
    }

    fn draw_counted<'p>(&'p self, pass: PassId, rp: &mut FramePass<'_, 'p>) {
        let range = match pass {
            PassId::WorldUi => self.world_range.clone(),
            PassId::Ui => self.ui_range.clone(),
            _ => return,
        };
        if let Some(renderer) = &self.renderer {
            renderer.draw(rp, range, &self.paint.targets, &self.paint.multiply, None);
        }
    }

    fn draw_world_ui_counted<'p>(&'p self, rp: &mut FramePass<'_, 'p>, depth: &WorldUiDepth) {
        if let Some(renderer) = &self.renderer {
            renderer.draw(rp, self.world_range.clone(), &[], &[], Some(depth));
        }
    }
}

impl Ui {
    fn in_scope(&self, screen: ScreenId) -> bool {
        if self.exiting(screen) {
            return false;
        }
        self.top(LayerName::Modal)
            .is_none_or(|modal| screen == modal)
    }

    fn focus_screen(&self) -> Option<ScreenId> {
        self.top(LayerName::Modal)
            .or_else(|| self.top(LayerName::Menu))
            .or_else(|| self.top(LayerName::Hud))
    }

    fn placed_node(&self, id: NodeRef) -> Option<Placed> {
        self.placed
            .iter()
            .find(|p| self.instance(**p).id == id)
            .copied()
    }

    /// Where instance `i` of a screen was placed.
    fn placed_instance(&self, screen: ScreenId, i: usize) -> Option<&Placed> {
        self.placed.iter().find(|p| {
            #[cfg(test)]
            self.placed_looked_at.update(|count| count + 1);
            p.screen == screen && p.i == i
        })
    }

    fn instance(&self, p: Placed) -> &Instance {
        &self.screen(p.screen).unwrap().dom.instances[p.i]
    }

    fn spec(&self, p: Placed) -> &Node {
        let s = self.screen(p.screen).unwrap();
        &s.doc.nodes[s.dom.instances[p.i].def]
    }

    fn enabled_control(&self, p: Placed) -> bool {
        p.enabled && (self.spec(p).kind.focusable() || self.spec(p).interactive)
    }

    /// A control scrolled out of a visible scroll container stays focusable; focusing it
    /// scrolls it back into view.
    fn focusable(&self, p: Placed) -> bool {
        self.enabled_control(p)
            && p.opacity > 0.0
            && (p.rotation.bounds(p.rect).intersects(p.clip)
                || self.scroll_ancestors(p).next().is_some_and(|scroll| {
                    scroll.rotation.bounds(scroll.rect).intersects(scroll.clip)
                }))
    }

    /// Placed scroll containers around `p`, nearest first.
    fn scroll_ancestors(&self, p: Placed) -> impl Iterator<Item = Placed> + '_ {
        let around = |p: &Placed| {
            let (i, place) = p.scroll?;
            // Every control of a long list asks, so look at its place first.
            #[cfg(test)]
            self.placed_looked_at.update(|count| count + 1);
            self.placed
                .get(place)
                .filter(|at| at.screen == p.screen && at.i == i)
                .or_else(|| self.placed_instance(p.screen, i))
                .copied()
        };
        std::iter::successors(around(&p), around)
    }

    /// The nearest list still coasting visibly, `p` itself or one around it.
    fn coasting(&self, p: Placed) -> Option<Placed> {
        let limit = STILL_COASTS * self.scale_factor;
        std::iter::once(p)
            .chain(self.scroll_ancestors(p))
            .find(|&list| list.enabled && self.instance(list).velocity.abs() > limit)
    }

    /// Scrolls each container around `p` until its rect is in view, nearest container first.
    fn reveal(&mut self, p: Placed) -> bool {
        let mut moved = false;
        let mut rect = p.rect;
        let mut ancestor = self.scroll_ancestors(p).next();
        while let Some(container) = ancestor {
            ancestor = self.scroll_ancestors(container).next();
            // A list that still coasts would carry the control away again.
            self.screen_mut(container.screen).dom.instances[container.i].velocity = 0.;
            let view = container.rect;
            // Align the top when the control is taller than the container.
            let delta = if rect.min.y < view.min.y || rect.size.y > view.size.y {
                rect.min.y - view.min.y
            } else if rect.max().y > view.max().y {
                rect.max().y - view.max().y
            } else {
                0.0
            };
            if delta != 0.0 {
                let before = self.instance(container).scroll;
                self.scroll_by(container, delta);
                let change = self.instance(container).scroll - before;
                moved |= change != 0.;
                rect.min.y -= change * container.scale;
            }
        }
        moved
    }

    fn hit_placed(&self, point: Vec2) -> Option<Placed> {
        self.placed.iter().rev().copied().find(|&p| {
            self.in_scope(p.screen)
                && p.rect.contains(p.rotation.inverse(point))
                && p.clip.contains(point)
                && self.takes_pointer(p)
        })
    }

    fn takes_pointer(&self, p: Placed) -> bool {
        p.opacity > 0.0
            && (self.spec(p).kind.focusable()
                || self.spec(p).interactive
                || self.spec(p).kind.scrolls())
    }

    /// Fills `out` with what [Self::hit] tests, topmost first, or leaves it empty while no text
    /// field can be pressed. A finger on a field in a coasting list only stops the list.
    #[cfg(any(target_arch = "wasm32", test))]
    pub(crate) fn touch_targets(&self, out: &mut Vec<TouchTarget>) {
        out.clear();
        let is_field = |p: Placed| {
            self.spec(p).kind == WidgetKind::TextInput
                && self.focusable(p)
                && self.coasting(p).is_none()
        };
        let in_reach = |p: &Placed| self.in_scope(p.screen) && self.takes_pointer(*p);
        if self.blocked() || !self.placed.iter().any(|p| in_reach(p) && is_field(*p)) {
            return;
        }
        out.extend(
            self.placed
                .iter()
                .rev()
                .filter(|p| in_reach(p))
                .map(|&p| TouchTarget {
                    rect: p.rect,
                    rotation: p.rotation,
                    clip: p.clip,
                    field: is_field(p).then(|| {
                        let instance = self.instance(p);
                        let text = instance
                            .edit
                            .as_ref()
                            .map_or("", |edit| edit.value.as_str());
                        TouchField {
                            node: instance.id,
                            password: self.spec(p).password,
                            text: single_line(text).into_owned(),
                        }
                    }),
                }),
        );
    }

    /// After layout, move focus off a disabled or missing control on the active screen.
    /// Prefer the nearest visible enabled control, or the first when there is no previous rect.
    pub fn recover_focus(&mut self, screen: ScreenId) {
        if self.focus_screen() != Some(screen) || self.focused().is_some() {
            return;
        }
        let origin = self
            .screen(screen)
            .and_then(|s| s.focus)
            .and_then(|id| self.node_rect(id))
            .map(|r| r.center());
        let distance = |p: Placed| origin.map_or(0., |at| at.distance_squared(p.rect.center()));
        if let Some(next) = self
            .placed
            .iter()
            .copied()
            .filter(|p| p.screen == screen && self.focusable(*p))
            .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
        {
            self.focus(self.instance(next).id);
        }
    }

    pub fn focus(&mut self, node: NodeRef) {
        if let Some(p) = self.placed_node(node)
            && self.focusable(p)
            && self.in_scope(p.screen)
        {
            // A game may answer a press by moving the focus, for example to a resting place out
            // of sight. That still belongs to the pointer.
            let by_pointer = self.pressed.is_some() || self.pointer_focus.is_some();
            self.focus_placed(p);
            self.pointer_focus = by_pointer.then_some(node);
            self.reveal(p);
        } else if let Some(index) = self
            .screens
            .values()
            .position(|s| s.dom.instances.iter().any(|i| i.id == node))
        {
            // A screen that is not laid out yet, such as one just pushed, starts with this focus.
            let id = ScreenId(index as u32);
            if self.placed.iter().all(|p| p.screen != id) {
                self.screen_mut(id).pending_focus = Some(node);
            }
        }
    }

    fn focus_placed(&mut self, p: Placed) {
        #[cfg(feature = "dev")]
        self.editor_access.clear_focus();
        let id = self.instance(p).id;
        if let Some(active) = self.focus_screen()
            && let Some(previous) = self.screen(active).and_then(|s| s.focus)
            && previous != id
            && let Some(old) = self.placed_node(previous)
            && let Some(edit) = &mut self.screen_mut(old.screen).dom.instances[old.i].edit
        {
            edit.preedit.clear();
            edit.composition_cursor = None;
        }
        if self.screen(p.screen).unwrap().focus != Some(id) {
            self.feedback(p, SoundEvent::FocusMove);
        }
        self.screen_mut(p.screen).focus = Some(id);
        self.pointer_focus = None;
        // A finger that is still down does not take it back when it lifts.
        self.focus_on_lift = false;
    }

    fn focused(&self) -> Option<Placed> {
        let screen = self.focus_screen()?;
        let id = self.screen(screen)?.focus?;
        self.placed_node(id).filter(|&p| self.focusable(p))
    }

    /// Route the native IME, selection and clipboard to a developer panel.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub fn panel_edit(&mut self, field: Option<(PanelDraft, Rect)>) {
        let Some((draft, rect)) = field else {
            self.panel_edit = None;
            return;
        };
        if let Some((_, area, current)) = &mut self.panel_edit
            && std::sync::Arc::ptr_eq(current, &draft)
        {
            *area = rect;
            return;
        }
        let mut edit = Edit::default();
        edit.insert(&draft.lock().unwrap().value);
        edit.history = History::default();
        self.panel_edit = Some((edit, rect, draft));
    }
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    pub fn load_editor_fonts(&mut self) {
        self.text.editor_fonts();
    }

    pub fn editing_node(&self) -> Option<NodeRef> {
        let focused = self.focused()?;
        self.instance(focused).edit.as_ref()?;
        Some(self.instance(focused).id)
    }

    /// Stops editing the focused text field, which closes an on-screen keyboard. The field
    /// keeps its text. Returns whether a field was being edited.
    pub fn end_editing(&mut self) -> bool {
        if self.editing_node().is_none() {
            return false;
        }
        let p = self.focused().unwrap();
        let screen = self.screen_mut(p.screen);
        screen.focus = None;
        let edit = screen.dom.instances[p.i].edit.as_mut().unwrap();
        edit.preedit.clear();
        edit.composition_cursor = None;
        true
    }

    /// A finger went down at `point`. Away from every control it stops text entry, so a
    /// player can close the on-screen keyboard. A control takes focus through its press or tap,
    /// and while one is held, another finger does not close the keyboard.
    ///
    /// [`MenuActions`](crate::MenuActions) calls this. A game that sends touches to
    /// [`input`](Self::input) itself calls it for each new finger, before the press. `point` is
    /// in physical pixels, as in [`UiInput::Pointer`](crate::UiInput::Pointer).
    pub fn touch_started(&mut self, point: Vec2) {
        self.touched = Some(point);
        self.finger_down(point);
    }

    /// The part of [`touch_started`](Self::touch_started) for `MenuActions`, which names the
    /// finger of each press with `set_finger`.
    pub(crate) fn finger_down(&mut self, point: Vec2) {
        if !self.blocked()
            && self.pressed.is_none()
            && self.hit_placed(point).is_none_or(|p| !self.focusable(p))
        {
            self.end_editing();
        }
    }

    pub fn is_editing(&self) -> bool {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.panel_edit.is_some() {
            return true;
        }
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.hud_input().is_some() {
            return true;
        }
        self.editing_node().is_some()
    }

    pub fn editing_password(&self) -> bool {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.panel_edit.is_some() {
            return false;
        }
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.hud_input().is_some() {
            return false;
        }
        self.focused().is_some_and(|p| self.spec(p).password)
    }

    /// What the field being edited holds, for the platform's password AutoFill. A field's
    /// `autofill` property sets it; a `password` field without one is
    /// [`Autofill::Password`](crate::Autofill::Password).
    pub fn editing_autofill(&self) -> crate::Autofill {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.panel_edit.is_some() || self.hud_input().is_some() {
            return crate::Autofill::Off;
        }
        self.focused()
            .filter(|&p| self.instance(p).edit.is_some())
            .map_or(crate::Autofill::Off, |p| self.spec(p).autofill)
    }

    /// The other half of the sign-in form the edited field belongs to: for a username field,
    /// the first laid-out password field on the same screen, and for a password field, the
    /// first username field. AutoFill fills both at once. Returns the partner, whether it is
    /// masked, what it holds and its current value.
    pub fn autofill_partner(&self) -> Option<(NodeRef, bool, crate::Autofill, &str)> {
        let focused = self.focused()?;
        let want = self.spec(focused).autofill.partner()?;
        self.placed
            .iter()
            .copied()
            .filter(|&p| p.screen == focused.screen && p.i != focused.i && p.enabled)
            .find_map(|p| {
                let spec = self.spec(p);
                let edit = self.instance(p).edit.as_ref()?;
                (spec.kind == WidgetKind::TextInput && want.contains(&spec.autofill)).then(|| {
                    (
                        self.instance(p).id,
                        spec.password,
                        spec.autofill,
                        edit.value.as_str(),
                    )
                })
            })
    }

    /// Identifies this opening even while a field is hidden.
    #[cfg(any(test, target_os = "ios"))]
    pub(crate) fn form_opening(&self, node: NodeRef) -> Option<u64> {
        self.stack.iter().find_map(|&id| {
            let screen = self.screen(id)?;
            (!self.exiting(id) && screen.dom.instances.iter().any(|i| i.id == node))
                .then_some(screen.opening)
        })
    }

    /// Input uses the last placement, but the model may already have dropped its row.
    fn row_removed(&mut self, p: Placed) -> bool {
        let screen = self.screens.get_index(p.screen.0 as usize).unwrap().1;
        screen.dom.instances[p.i].repeated.is_some()
            && row_model(screen, p.i, &mut self.model).is_none()
    }

    /// Replace the whole value of the laid-out text field `node`, focused or not, as if the
    /// player had typed it: the bound slot takes it and the field's `change` action fires.
    /// For text the platform filled in, such as AutoFill writing a username and password
    /// together. Returns false when `node` is not a laid-out text field.
    pub fn fill_text(&mut self, node: NodeRef, text: &str) -> bool {
        amper_client_core::heap_scope!(Ui);
        let Some(p) = self.placed_node(node) else {
            return false;
        };
        if self.row_removed(p) {
            return false;
        }
        let Some(edit) = self.screen_mut(p.screen).dom.instances[p.i].edit.as_mut() else {
            return false;
        };
        let line = single_line(text);
        let end = line.len();
        if edit.input(ImeEdit::Replace(&line, end, end)) {
            self.edited(p);
        }
        true
    }

    pub fn edit_value(&self) -> Option<(&str, Range<usize>)> {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some((e, _, _)) = &self.panel_edit {
            return Some((&e.value, e.selection()));
        }
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some(e) = self.hud_input() {
            return Some((&e.value, e.selection()));
        }
        let edit = self.instance(self.focused()?).edit.as_ref()?;
        Some((&edit.value, edit.selection()))
    }

    /// Bounding rectangle of the focused caret in viewport pixels, after rotation.
    pub fn caret_rect(&self) -> Option<Rect> {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some((_, rect, _)) = &self.panel_edit {
            return Some(*rect);
        }
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if self.hud_input().is_some() {
            return self.panel_caret();
        }
        let p = self.focused()?;
        let instance = self.instance(p);
        let edit = instance.edit.as_ref()?;
        let scale = p.scale / self.screen_scale(p.screen).unwrap();
        let x = p.rect.min.x
            + TEXT_INSET * p.scale
            + (instance
                .run
                .caret(edit.display_index(edit.caret(), self.spec(p).password))
                - edit.scroll)
                * scale;
        let height = (instance.run.size.y * scale).max(12.0);
        Some(
            p.rotation.bounds(Rect::new(
                Vec2::new(
                    x.min(p.rect.max().x - 1.0),
                    p.rect.center().y - height * 0.5,
                )
                .round(),
                Vec2::new(1.0, height),
            )),
        )
    }

    /// Apply the changed span only. The browser reports a whole value, but
    /// capacity belongs to the insertion and separators outside it are model data.
    #[cfg(any(test, target_arch = "wasm32", target_os = "ios"))]
    pub(crate) fn browser_input(
        &mut self,
        batch: &mut BrowserBatch,
        previous: &str,
        text: &str,
        (start, end): (usize, usize),
        input: bool,
    ) {
        let Some(p) = self.focused() else { return };
        if self.row_removed(p) {
            return;
        }
        let Some(edit) = self.screen_mut(p.screen).dom.instances[p.i].edit.as_mut() else {
            return;
        };
        let accepted = single_line(&edit.value);
        if !single_line(previous)
            .bytes()
            .enumerate()
            .filter_map(|(i, b)| (!batch.rejected.get(i).copied().unwrap_or(false)).then_some(b))
            .eq(accepted.bytes())
        {
            // A programmatic replacement invalidated the browser snapshot.
            return;
        }
        let selected = batch
            .selection
            .replace(start.min(end)..start.max(end))
            .unwrap_or_else(|| edit.selection());
        if previous == text && (!input || selected.is_empty() || start != selected.end) {
            edit.preedit.clear();
            edit.composition_cursor = None;
            edit.anchor = batch.offset(start);
            edit.cursor = batch.offset(end);
            return;
        }

        // Prefer the selection when repeated characters make a diff ambiguous.
        // For a deletion or autocorrection, align the suffix at the new caret.
        let tail = &previous[selected.end..];
        let (left, right) = if start >= selected.start
            && text.starts_with(&previous[..selected.start])
            && &text[start..] == tail
        {
            (selected.start, tail.len())
        } else {
            let right = previous
                .chars()
                .rev()
                .zip(text[start..].chars().rev())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum::<usize>();
            let left = previous[..previous.len() - right]
                .chars()
                .zip(text[..text.len() - right].chars())
                .take_while(|(a, b)| a == b)
                .map(|(c, _)| c.len_utf8())
                .sum();
            (left, right)
        };
        let removed = left..previous.len() - right;
        let inserted = &text[left..text.len() - right];
        let base = batch.offset(left);
        // The changed span can be larger than the player's selection, as with Backspace.
        self.apply_edit(|edit| {
            edit.initialized = true;
            edit.replace(base..batch.offset(removed.end), inserted);
            true
        });
        let edit = self.screen_mut(p.screen).dom.instances[p.i]
            .edit
            .as_mut()
            .unwrap();
        if edit.rejected || !batch.rejected.is_empty() {
            let kept = edit.cursor - base;
            batch.rejected.resize(previous.len(), false);
            batch
                .rejected
                .splice(removed, (0..inserted.len()).map(|i| i >= kept));
        }
        edit.anchor = batch.offset(start);
        edit.cursor = batch.offset(end);
    }

    /// Report and clear any field insertion that exceeded the byte limit since
    /// the last call, including earlier inputs in the same browser frame.
    pub fn take_edit_rejected(&mut self) -> bool {
        std::mem::take(&mut self.rejected_input)
    }

    pub fn edit(&mut self, input: ImeEdit<'_>) -> bool {
        self.apply_edit(|edit| edit.input(input))
    }

    /// Undoes the last step of the field being edited, or redoes the one last undone. Returns
    /// whether a field is being edited.
    pub(crate) fn undo_edit(&mut self, redo: bool) -> bool {
        // A shortcut can arrive after a game write but before the next layout takes it.
        if let Some(p) = self.focused() {
            let screen = self.screens.get_index_mut(p.screen.0 as usize).unwrap().1;
            let spec = &screen.doc.nodes[screen.dom.instances[p.i].def];
            let writes = match &spec.bind {
                Some(crate::data::Binding::Root(slot)) => Some(self.model.writes(*slot)),
                Some(crate::data::Binding::Item(field)) => row_model(screen, p.i, &mut self.model)
                    .and_then(|(row, _)| row.find(&field.name).map(|slot| row.writes(slot))),
                None => None,
            };
            if let Some(writes) = writes
                && let Some(edit) = &mut screen.dom.instances[p.i].edit
            {
                edit.check_history(writes, spec.password);
            }
        }
        self.apply_edit(|edit| edit.step(redo))
    }

    /// Changes the text being edited. `change` returns whether the committed value may differ.
    fn apply_edit(&mut self, change: impl FnOnce(&mut Edit) -> bool) -> bool {
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some((e, _, draft)) = &mut self.panel_edit {
            change(e);
            let mut display = e.value.clone();
            if !e.preedit.is_empty() {
                display.insert_str(e.cursor, &e.preedit);
                display.insert(e.caret(), '|');
            } else if e.cursor == e.anchor {
                display.insert(e.cursor, '|');
            } else {
                let r = e.selection();
                display.insert(r.end, '›');
                display.insert(r.start, '‹');
            }
            *draft.lock().unwrap() = PanelText {
                value: e.value.clone(),
                display,
                composing: !e.preedit.is_empty(),
            };
            return true;
        }
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        if let Some(e) = self.hud_input_mut() {
            change(e);
            return true;
        }
        amper_client_core::heap_scope!(Ui);
        let Some(p) = self.focused() else {
            return false;
        };
        if self.row_removed(p) {
            return false;
        }
        let instance = &mut self.screen_mut(p.screen).dom.instances[p.i];
        let Some(edit) = &mut instance.edit else {
            return false;
        };
        if !change(edit) {
            return true;
        }
        self.edited(p);
        true
    }

    /// Writes the field's new value to its bound slot and fires its `change` action.
    fn edited(&mut self, p: Placed) {
        let Some(edit) = &self.screen(p.screen).unwrap().dom.instances[p.i].edit else {
            return;
        };
        let rejected = edit.rejected;
        self.rejected_input |= rejected;
        let screen = self.screens.get_index(p.screen.0 as usize).unwrap().1;
        let instance = &screen.dom.instances[p.i];
        let node = &screen.doc.nodes[instance.def];
        let text = &instance.edit.as_ref().unwrap().value;
        match &node.bind {
            Some(crate::data::Binding::Root(slot)) => {
                self.model.write_text(*slot, format_args!("{text}"))
            }
            Some(crate::data::Binding::Item(field)) => {
                let Some((item, _)) = row_model(screen, p.i, &mut self.model) else {
                    // A removed row no longer has a valid change action target.
                    return;
                };
                let slot = item
                    .find(&field.name)
                    .unwrap_or_else(|| item.declare(&field.name, crate::Kind::Text));
                item.write_text(slot, format_args!("{text}"));
            }
            None => {}
        }
        if let Some(name) = node.change {
            self.emit(p, name, None, None);
        }
    }

    fn emit(&mut self, p: Placed, name: TextRef, pointer: Option<Vec2>, value: Option<f32>) {
        let screen = self.screens.get_index(p.screen.0 as usize).unwrap().1;
        let instance = &screen.dom.instances[p.i];
        let index = if instance.repeated.is_some() {
            let Some((_, current)) = row_model(screen, p.i, &mut self.model) else {
                return;
            };
            Some(current)
        } else {
            None
        };
        let action = UiAction {
            name,
            index,
            node: instance.id,
            pointer,
            value,
        };
        self.push_action(action);
    }

    /// The buffer never grows during a frame. An action that does not fit is counted.
    fn push_action(&mut self, action: UiAction) {
        if self.actions.len() < self.actions.capacity() {
            self.actions.push(action);
            return;
        }
        if self.dropped_actions == 0 {
            log::warn!(
                "UI action {:?} dropped: {} actions are waiting. Call Ui::clear_actions once a frame",
                self.action_name(action.name).unwrap_or_default(),
                self.actions.len()
            );
        }
        self.dropped_actions += 1;
    }

    fn change(&mut self, p: Placed, value: f32, pointer: Option<Vec2>) {
        if self.row_removed(p) {
            return;
        }
        let screen = self.screens.get_index(p.screen.0 as usize).unwrap().1;
        let spec = &screen.doc.nodes[screen.dom.instances[p.i].def];
        let name = spec.change.or(spec.activate);
        let target = match &spec.bind {
            Some(crate::data::Binding::Root(slot)) => Some((&mut self.model, *slot)),
            Some(crate::data::Binding::Item(field)) => row_model(screen, p.i, &mut self.model)
                .and_then(|(row, _)| row.find(&field.name).map(|slot| (row, slot))),
            None => None,
        };
        if let Some((model, slot)) = target {
            match spec.kind {
                WidgetKind::Slider => model.set_f32(slot, value),
                WidgetKind::Toggle => model.set_bool(slot, value > 0.5),
                WidgetKind::Select => model.set_i64(slot, value as i64),
                _ => {}
            }
        }
        let instance = &mut self.screen_mut(p.screen).dom.instances[p.i];
        let changed = instance.value != value;
        instance.value = value;
        if changed {
            self.feedback(p, SoundEvent::ValueTick);
        }
        if let Some(name) = name {
            self.emit(p, name, pointer, Some(value));
        }
    }

    fn activate(&mut self, p: Placed, pointer: Option<Vec2>) {
        if !p.enabled {
            return;
        }
        if let Some(tab) = self.spec(p).tab {
            self.screen_mut(p.screen).dom.tab = tab;
        }
        let spec = self.spec(p);
        match spec.kind {
            WidgetKind::Toggle => self.change(p, f32::from(self.instance(p).value <= 0.5), pointer),
            WidgetKind::Select if !spec.options.is_empty() => {
                self.change(
                    p,
                    ((self.instance(p).value as usize + 1) % spec.options.len()) as f32,
                    pointer,
                );
            }
            WidgetKind::TextInput if pointer.is_none() => {
                if let Some(name) = spec.submit.or(spec.activate) {
                    self.emit(p, name, None, None);
                }
            }
            WidgetKind::Slider => {}
            _ => {
                if let Some(name) = spec.activate {
                    self.emit(p, name, pointer, None);
                }
            }
        }
    }

    /// Forgets the press. A custom widget learns that no release will come.
    pub(crate) fn end_press(&mut self) {
        let held = self.held.take();
        let Some(id) = self.pressed.take() else {
            return;
        };
        if let Some(p) = self.placed_node(id) {
            self.custom_input(p, &UiInput::PointerLeft);
        } else if let Some(p) = held.filter(|p| {
            let screen = self.screen(p.screen);
            screen.is_some_and(|screen| p.i < screen.dom.instances.len())
        }) {
            // The node is gone, and with it whatever an action would name.
            self.widget_input(p, id, &UiInput::PointerLeft);
        }
    }

    fn slider_at(&mut self, p: Placed, pointer: Vec2) {
        let value = ((p.rotation.inverse(pointer).x - p.rect.min.x) / p.rect.size.x.max(1.0))
            .clamp(0.0, 1.0);
        self.change(p, value, Some(pointer));
    }

    fn custom_input(&mut self, p: Placed, event: &UiInput) {
        if let Some(action) = self.widget_input(p, self.instance(p).id, event) {
            let pointer = match event {
                UiInput::Pointer(_) | UiInput::Press | UiInput::Release => self.pointer,
                _ => None,
            };
            self.emit(p, action.name, pointer, action.value);
        }
    }

    fn widget_input(&mut self, p: Placed, id: NodeRef, event: &UiInput) -> Option<UiAction> {
        let index = self.spec(p).widget?;
        let (doc, widgets) = (&self.screens, &mut self.widgets);
        let screen = doc.get_index(p.screen.0 as usize).unwrap().1;
        let spec = &screen.doc.nodes[screen.dom.instances[p.i].def];
        let widget = widgets.get_index_mut(index).unwrap().1;
        let local = match event {
            UiInput::Pointer(point) if spec.coordinates == Coordinates::Local => {
                UiInput::Pointer(p.rotation.inverse(*point) - p.rect.min)
            }
            _ => *event,
        };
        widget.input(
            &NodeView {
                id,
                name: &spec.name,
                size: p.rect.size,
            },
            &local,
        )
    }

    /// The container a wheel moves: like a finger, the nearest one with something to scroll.
    /// With none it is the topmost, which takes the event and stays where it is.
    fn scroll_target(&self, pointer: Vec2) -> Option<Placed> {
        let top = self.placed.iter().rev().copied().find(|&p| {
            self.in_scope(p.screen)
                && p.enabled
                && p.rect.contains(p.rotation.inverse(pointer))
                && p.clip.contains(pointer)
                && self.spec(p).kind.scrolls()
        })?;
        std::iter::once(top)
            .chain(self.scroll_ancestors(top))
            .find(|&p| self.scroll_limit(p) > 0.)
            .or(Some(top))
    }

    /// The finger that moves the pointer this frame, before the frame's pointer events.
    pub(crate) fn set_finger(&mut self, finger: Option<&amper_input::TouchPoint>) {
        self.finger = finger.map(|finger| Finger {
            start: finger.start,
            dragged: finger.dragged,
            away: finger.delta().length() > amper_input::DRAG_SLOP,
        });
    }

    /// A place the finger passed since the last frame. The pointer skips it, but a finger that
    /// set out along the list has scrolled, wherever it is by the end of the frame.
    pub(crate) fn finger_passed(&mut self, finger: &amper_input::TouchPoint) {
        if let Some(drag) = &mut self.scroll_drag
            && finger.dragged
        {
            drag.left.get_or_insert(finger.position);
        }
    }

    /// Decides what a finger on a list does once it has moved further than a tap: along the
    /// list it scrolls and presses nothing, sideways it stays an ordinary pointer.
    fn follow_finger(&mut self, point: Vec2) {
        let Some(drag) = self.scroll_drag.filter(|drag| drag.finger == Some(false)) else {
            return;
        };
        let Some((p, finger)) = self.placed_node(drag.node).zip(self.finger) else {
            return;
        };
        let at = p.rotation.inverse(point);
        if !finger.dragged {
            // The list starts to move from here, without a jump.
            self.scroll_drag = Some(ScrollDrag { y: at.y, ..drag });
            return;
        }
        let start = p.rotation.inverse(finger.start);
        let along = |place: Vec2| {
            let moved = (p.rotation.inverse(place) - start).abs();
            moved.y > moved.x
        };
        // Near its start, the way it has gone says nothing.
        let scrolls = finger.away && along(point) || drag.left.is_some_and(along);
        self.scroll_drag = None;
        if scrolls {
            self.end_press();
            self.pressed = Some(drag.node);
            self.scroll_drag = Some(ScrollDrag {
                finger: Some(true),
                ..drag
            });
        }
    }

    /// Moves the pointer to where it lifts. That is where its last move was, unless the lift shares
    /// a frame with that move, and a list goes on with the speed the move gave it. A pointer
    /// that has rested for a frame has stopped the list before.
    pub(crate) fn input_at_lift(&mut self, event: UiInput) -> bool {
        let dragged = self
            .scroll_drag
            .filter(|drag| {
                drag.finger != Some(false)
                    && self.drag_track.moving_at_lift(self.time.now, self.time.dt)
            })
            .and_then(|drag| Some((self.placed_node(drag.node)?, drag.y)))
            .filter(|(list, y)| {
                // Only the way along the list counts. The rest is rounding on a turned one.
                matches!(event, UiInput::Pointer(point)
                    if (list.rotation.inverse(point).y - y).abs() < 0.01)
            })
            .map(|(list, _)| (list, self.instance(list).velocity));
        let consumed = self.input(event);
        if let Some((list, velocity)) = dragged {
            self.screen_mut(list.screen).dom.instances[list.i].velocity = velocity;
        }
        consumed
    }

    fn fling(&mut self, p: Placed, pixels: f32, velocity: f32) {
        self.scroll_by(p, pixels);
        if self.spec(p).momentum && !self.reduce_motion {
            self.screen_mut(p.screen).dom.instances[p.i].velocity = velocity.clamp(-4500., 4500.);
        }
    }
    /// How far the content of `p` can scroll, in its own units.
    fn scroll_limit(&self, p: Placed) -> f32 {
        let screen = self.screen(p.screen).unwrap();
        let instance = &screen.dom.instances[p.i];
        let layout = screen.dom.tree.layout(instance.node).unwrap();
        let content = if screen.doc.nodes[instance.def].row_height.is_some() {
            instance.content_extent
        } else {
            layout.scroll_height() + layout.size.height
        };
        (content - layout.size.height).max(0.0)
    }

    fn scroll_by(&mut self, p: Placed, pixels: f32) {
        let max = self.scroll_limit(p);
        let instance = &mut self.screen_mut(p.screen).dom.instances[p.i];
        // The content may have shrunk since: go on from the place that is shown.
        let shown = instance.scroll.clamp(0.0, max);
        instance.scroll = (shown + pixels / p.scale.max(0.01)).clamp(0.0, max);
    }

    /// Route an input event. The return value determines whether it reaches the game.
    pub fn input(&mut self, event: UiInput) -> bool {
        if self.blocked() {
            // A press after the transition uses the last position, even without another move.
            match event {
                UiInput::Pointer(point) => self.pointer = Some(point),
                UiInput::PointerLeft => self.pointer = None,
                _ => {}
            }
            return true;
        }
        amper_client_core::heap_scope!(Ui);
        #[cfg(feature = "dev")]
        if let Some(consumed) = self.inspect_input(event) {
            return consumed;
        }
        let modal = self.top(LayerName::Modal).is_some();
        match event {
            UiInput::Pointer(point) => {
                self.pointer = Some(point);
                let hit = self.hit_placed(point);
                if let Some(p) = hit
                    && p.enabled
                    && self.hover != Some(self.instance(p).id)
                {
                    self.feedback(p, SoundEvent::Hover);
                }
                self.hover = hit.map(|p| self.instance(p).id);
                self.follow_finger(point);
                // A finger that may still scroll the list leaves the slider's value alone.
                if self.scroll_drag.is_none()
                    && let Some(p) = self.pressed.and_then(|id| self.placed_node(id))
                    && p.enabled
                    && self.spec(p).kind == WidgetKind::Slider
                {
                    self.slider_at(p, point);
                    return true;
                }
                if let Some(drag) = self.scroll_drag
                    && drag.finger != Some(false)
                    && let Some(p) = self.placed_node(drag.node)
                {
                    let y = p.rotation.inverse(point).y;
                    let delta = drag.y - y;
                    if drag.finger.is_none() && self.spec(p).momentum {
                        if self.pressed != Some(drag.node) && delta.abs() < 4. {
                            return true;
                        }
                        if self.pressed != Some(drag.node) {
                            self.end_press();
                        }
                        self.pressed = Some(drag.node);
                    }
                    let speed = self.drag_track.speed(self.time.now, y);
                    self.fling(p, delta, speed);
                    self.scroll_drag = Some(ScrollDrag { y, ..drag });
                    return true;
                }
                if let Some(p) = hit
                    && p.enabled
                {
                    self.custom_input(p, &event);
                }
                hit.is_some() || modal
            }
            UiInput::PointerLeft => {
                self.pointer = None;
                self.hover = None;
                self.pointer_captured = false;
                self.end_press();
                self.scroll_drag = None;
                modal
            }
            UiInput::Press => {
                let hit = self.pointer.and_then(|point| self.hit_placed(point));
                let touched = self.touched.take();
                let by_finger =
                    self.finger.is_some() || (touched.is_some() && touched == self.pointer);
                self.pointer_captured = hit.is_some() || modal;
                let Some(p) = hit else {
                    return modal;
                };
                let slider = self.spec(p).kind == WidgetKind::Slider;
                // A disabled row still scrolls its list, a disabled list the one around it.
                let target = if self.finger.is_some() {
                    // The nearest list with something to scroll, also from one of its rows.
                    std::iter::once(p)
                        .filter(|&p| self.spec(p).kind.scrolls())
                        .chain(self.scroll_ancestors(p))
                        .find(|&list| list.enabled && self.scroll_limit(list) > 0.)
                } else if slider {
                    None
                } else if p.enabled && self.spec(p).kind.scrolls() {
                    Some(p)
                } else {
                    self.scroll_ancestors(p)
                        .find(|&a| a.enabled && self.spec(a).momentum)
                };
                if self.finger.is_some()
                    && let Some(list) = self.coasting(p)
                {
                    // The finger stops the list, or drags it on, and presses nothing.
                    self.screen_mut(list.screen).dom.instances[list.i].velocity = 0.;
                    let node = self.instance(list).id;
                    self.focus_on_lift = false;
                    self.pressed = Some(node);
                    self.held = None;
                    let y = list.rotation.inverse(self.pointer.unwrap()).y;
                    self.drag_track.start(self.time.now, y);
                    self.scroll_drag = Some(ScrollDrag {
                        node,
                        y,
                        finger: Some(true),
                        left: None,
                    });
                    return true;
                }
                if p.enabled {
                    self.feedback(p, SoundEvent::Press);
                } else if self.finger.is_none() || target.is_none() {
                    self.feedback(p, SoundEvent::Error);
                }
                if p.enabled {
                    let id = self.instance(p).id;
                    let focusable = self.focusable(p);
                    // A new focus can open or close a phone's keyboard, which moves the screen
                    // away from under the finger. So a finger moves the focus when it lifts. In a
                    // browser the keyboard moves nothing, and `WebIme` hands over at the press.
                    self.focus_on_lift = focusable && by_finger && !cfg!(target_arch = "wasm32");
                    if focusable && !self.focus_on_lift {
                        self.focus_placed(p);
                        self.pointer_focus = Some(id);
                    }
                    self.pressed = Some(id);
                    self.held = Some(p);
                }
                if let Some(container) = target {
                    self.screen_mut(container.screen).dom.instances[container.i].velocity = 0.;
                    let y = container.rotation.inverse(self.pointer.unwrap()).y;
                    self.drag_track.start(self.time.now, y);
                    self.scroll_drag = Some(ScrollDrag {
                        node: self.instance(container).id,
                        y,
                        finger: self.finger.map(|_| false),
                        left: None,
                    });
                }
                if p.enabled {
                    if slider && target.is_none() {
                        self.slider_at(p, self.pointer.unwrap());
                    }
                    self.custom_input(p, &event);
                }
                true
            }
            UiInput::Release => {
                self.pointer_captured = false;
                let finger = self.scroll_drag.take().and_then(|drag| drag.finger);
                let scrolled = finger == Some(true);
                let pressed = self.pressed;
                let focus = std::mem::take(&mut self.focus_on_lift);
                let hit = self.pointer.and_then(|point| self.hit_placed(point));
                let tapped =
                    hit.filter(|&p| !scrolled && pressed == Some(self.instance(p).id) && p.enabled);
                if tapped.is_none() {
                    self.end_press();
                }
                self.pressed = None;
                if let Some(p) = tapped {
                    if focus && self.focusable(p) {
                        self.focus_placed(p);
                        self.pointer_focus = pressed;
                    }
                    // A tap on a slider in a list: it waited to see whether the finger scrolls.
                    if finger.is_some() && self.spec(p).kind == WidgetKind::Slider {
                        self.slider_at(p, self.pointer.unwrap());
                    }
                    self.custom_input(p, &event);
                    self.activate(p, self.pointer);
                } else if let Some(p) = hit
                    && finger == Some(false)
                    && pressed.is_none()
                    && !p.enabled
                {
                    // A tap on a disabled row: it waited to see whether the finger scrolls.
                    self.feedback(p, SoundEvent::Error);
                }
                pressed.is_some() || hit.is_some() || modal
            }
            UiInput::Scroll(amount) => {
                if let Some(p) = self.pointer.and_then(|point| self.scroll_target(point)) {
                    self.fling(p, amount, amount * 6.);
                    true
                } else {
                    modal
                }
            }
            UiInput::Move(direction) => {
                if self.is_editing() {
                    return true;
                }
                if let Some(p) = self.focused()
                    && self.spec(p).kind == WidgetKind::Slider
                    && matches!(direction, Direction::Left | Direction::Right)
                {
                    self.change(
                        p,
                        (self.instance(p).value + direction.vector().x * 0.05).clamp(0.0, 1.0),
                        None,
                    );
                    return true;
                }
                self.navigate(Some(direction), false) || modal
            }
            // Tab also leaves a text field being edited; it stays when nothing else can focus.
            UiInput::Tab { backwards } => {
                self.navigate(None, backwards) || self.is_editing() || modal
            }
            UiInput::Accept => {
                if let Some(p) = self.focused() {
                    self.custom_input(p, &event);
                    self.feedback(p, SoundEvent::Press);
                    self.activate(p, None);
                    true
                } else {
                    self.navigate(None, false) || modal
                }
            }
            UiInput::Back => {
                if self.is_editing() {
                    self.end_editing();
                    return true;
                }
                if let Some(screen) = self.focus_screen()
                    && let Some(name) = self.screen(screen).unwrap().doc.back
                    && let Some(p) = self.placed.iter().find(|p| p.screen == screen).copied()
                {
                    self.emit(p, name, None, None);
                    true
                } else {
                    modal
                }
            }
        }
    }

    fn navigate(&mut self, direction: Option<Direction>, backwards: bool) -> bool {
        let Some(screen) = self.focus_screen() else {
            return false;
        };
        let current = self.focused();
        let mut candidates = self
            .placed
            .iter()
            .copied()
            .filter(|p| p.screen == screen && self.focusable(*p));
        let target = if let Some(current) = current {
            if let Some(direction) = direction {
                let spec = self.spec(current);
                let override_name = match direction {
                    Direction::Left => &spec.nav.left,
                    Direction::Right => &spec.nav.right,
                    Direction::Up => &spec.nav.up,
                    Direction::Down => &spec.nav.down,
                };
                let named = |name: &str| candidates.clone().find(|&p| self.spec(p).name == name);
                // A hidden or disabled control must not close the direction.
                override_name.as_deref().and_then(named).or_else(|| {
                    let axis = direction.vector();
                    // A slider consumes Left and Right. In a single row, only an explicit
                    // vertical link can get focus back out of it without Tab.
                    let single_row = override_name.is_some()
                        && axis.x != 0.
                        && candidates
                            .clone()
                            .all(|p| p.rect.center().y == current.rect.center().y);
                    candidates
                        .clone()
                        .filter(|&p| {
                            if !single_row || self.spec(p).kind != WidgetKind::Slider {
                                return true;
                            }
                            let nav = &self.spec(p).nav;
                            [nav.up.as_deref(), nav.down.as_deref()]
                                .into_iter()
                                .flatten()
                                .filter_map(named)
                                .any(|q| q.i != p.i)
                        })
                        .filter_map(|p| {
                            let offset = p.rect.center() - current.rect.center();
                            let ahead = offset.dot(axis);
                            (ahead > 0.0).then_some((p, ahead + 2.0 * offset.perp_dot(axis).abs()))
                        })
                        .min_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(p, _)| p)
                })
            } else if let Some(target) = if backwards {
                &self.spec(current).nav.previous
            } else {
                &self.spec(current).nav.next
            } && let Some(placed) =
                candidates.clone().find(|&p| *self.spec(p).name == **target)
            {
                Some(placed)
            } else if backwards {
                candidates
                    .clone()
                    .take_while(|p| p.i != current.i)
                    .last()
                    .or_else(|| candidates.last())
            } else {
                candidates
                    .clone()
                    .skip_while(|p| p.i != current.i)
                    .nth(1)
                    .or_else(|| candidates.next())
            }
        } else if backwards {
            candidates.last()
        } else {
            candidates.next()
        };
        if let Some(target) = target {
            self.focus_placed(target);
            self.reveal(target);
            true
        } else {
            false
        }
    }
}

/// Paints how far `p` is scrolled along its right edge, when there is more than it shows.
fn paint_scrollbar(screens: &IdMap<String, Screen>, p: Placed, paint: &mut Paint) {
    let screen = screens.get_index(p.screen.0 as usize).unwrap().1;
    let instance = &screen.dom.instances[p.i];
    let spec = &screen.doc.nodes[instance.def];
    let layout = screen.dom.tree.layout(instance.node).unwrap();
    let height = layout.size.height;
    let range = if spec.row_height.is_some() {
        instance.content_extent - height
    } else {
        layout.scroll_height()
    };
    if range <= 0. {
        return;
    }
    let bar = (p.rect.size.y * height / (height + range))
        .max(12. * p.scale)
        .min(p.rect.size.y);
    let y = (p.rect.size.y - bar) * (instance.scroll / range).clamp(0., 1.);
    paint.clip = p.clip;
    paint.rotation = p.rotation;
    paint.mask = p.mask;
    paint.local_clip = None;
    let width = (4. * p.scale).max(2.);
    let at = p.rect.min + Vec2::new(p.rect.size.x - width, y);
    paint.add(
        Rect::new(at, Vec2::new(width, bar)),
        alpha(spec.visual.colour, p.opacity * 0.8),
        Brush::SOLID,
    );
}

fn paint_edit(
    paint: &mut Paint,
    run: &Run,
    edit: &Edit,
    at: Vec2,
    scale: f32,
    colour: Rgba,
    password: bool,
) {
    let height = run.size.y * scale;
    let caret = edit.caret();
    let x = |cursor| run.caret(edit.display_index(cursor, password)) * scale;
    let composing = !edit.preedit.is_empty();
    let range = if composing {
        edit.cursor..edit.cursor + edit.preedit.len()
    } else {
        edit.selection()
    };
    if !range.is_empty() {
        let bytes =
            edit.display_index(range.start, password)..edit.display_index(range.end, password);
        for [left, right] in run.selection_spans(bytes) {
            let width = (right - left) * scale;
            let (y, size, tint) = if composing {
                (height - 1., Vec2::new(width.max(1.), 1.), colour)
            } else {
                (0., Vec2::new(width, height), [0.36, 0.45, 0.7, 0.65])
            };
            paint.add(
                Rect::new(at + Vec2::new(left * scale, y), size),
                tint,
                Brush::SOLID,
            );
        }
    }
    paint.add(
        Rect::new(at + Vec2::X * x(caret), Vec2::new(1.0, height.max(12.0))),
        colour,
        Brush::SOLID,
    );
}

#[cfg(feature = "dev")]
impl Ui {
    /// Resolve a selection in the active device layout, including a responsive
    /// copy under another container. Never bind a repeated row by name alone.
    pub fn preview_copy(&self, id: ScreenId, selected: &NodeInfo) -> Option<NodeRef> {
        if !selected.name.is_empty() && selected.row.is_none() && selected.via.is_empty() {
            return self.node(id, &selected.name);
        }
        self.placed.iter().find_map(|&p| {
            let instance = self.instance(p);
            let spec = self.spec(p);
            (p.screen == id
                && instance.repeated == selected.row
                && spec.name == selected.name
                && spec.origin.pointer == selected.pointer
                && spec.origin.via.to_string() == selected.via)
                .then_some(instance.id)
        })
    }

    /// Rotate a layout guide about the actual paint pivot and clip it to
    /// the scroll viewport. Parent guides follow the container transform.
    pub fn preview_line(
        &self,
        node: NodeRef,
        parent: bool,
        a: Vec2,
        b: Vec2,
    ) -> Option<(Vec2, Vec2)> {
        let p = self.placed_node(node)?;
        let turn = if parent {
            self.instance(p)
                .parent
                .and_then(|i| self.placed_instance(p.screen, i))
                .map_or(Rotation::IDENTITY, |q| q.rotation)
        } else {
            p.rotation
        };
        let map = |v| turn.bounds(Rect::new(v, Vec2::ZERO)).min;
        let a = map(a);
        let d = map(b) - a;
        let clip = p.clip.intersect(Rect::new(
            Vec2::ZERO,
            Vec2::from_array(self.viewport().map(|v| v as f32)),
        ));
        let (mut start, mut end) = (0.0_f32, 1.0_f32);
        for i in 0..2 {
            if d[i].abs() < f32::EPSILON {
                if a[i] < clip.min[i] || a[i] > clip.max()[i] {
                    return None;
                }
            } else {
                let u = (clip.min[i] - a[i]) / d[i];
                let v = (clip.max()[i] - a[i]) / d[i];
                start = start.max(u.min(v));
                end = end.min(u.max(v));
            }
        }
        (start < end && d != Vec2::ZERO).then_some((a + d * start, a + d * end))
    }

    /// Parent bounds and resolved absolute anchor. Flow children have no fixed anchor.
    pub fn preview_parent(&self, node: NodeRef) -> Option<(Rect, Option<Vec2>)> {
        let p = self.placed_node(node)?;
        let parent = self
            .instance(p)
            .parent
            .and_then(|i| self.placed_instance(p.screen, i))
            .map_or_else(|| self.safe_rect(), |q| q.rect);
        let spec = self.spec(p);
        let inset = spec.style.inset;
        let anchor = (spec.style.position == Position::Absolute).then(|| {
            Vec2::new(
                if inset.left.is_auto() {
                    1.
                } else {
                    spec.anchor_shift.x
                },
                if inset.top.is_auto() {
                    1.
                } else {
                    spec.anchor_shift.y
                },
            )
        });
        Some((parent, anchor))
    }

    /// Queue a screen for a dedicated preview viewport with an otherwise empty stack.
    /// Measure at device resolution, before fitting the result into the editor.
    pub fn preview_screen(
        &mut self,
        id: ScreenId,
        size: [u32; 2],
        safe: SafeArea,
        tile: Rect,
    ) -> (String, Vec<String>) {
        self.inspect_preview(id, size, safe, tile, |_| {})
    }

    /// Inspect native device coordinates before the preview layout is discarded.
    pub fn inspect_preview(
        &mut self,
        id: ScreenId,
        size: [u32; 2],
        safe: SafeArea,
        tile: Rect,
        inspect: impl FnOnce(&Self),
    ) -> (String, Vec<String>) {
        let old = (
            self.viewport(),
            self.safe_area(),
            self.scale_policy(),
            self.scale_factor(),
        );
        self.set_scale_factor(1.);
        self.set_scale_policy(UiScale::Auto);
        self.set_safe_area(safe);
        let stack = std::mem::replace(&mut self.stack, vec![id]);
        let mut queued = std::mem::take(&mut self.previews);
        self.layout(size);
        self.paint(Mat4::IDENTITY);
        inspect(self);
        let mut warnings = Vec::new();
        let class = self.size_class(id).unwrap_or("base").to_owned();
        for &p in &self.placed {
            let node = self.instance(p);
            let spec = &self.screen(id).unwrap().doc.nodes[node.def];
            let name = if spec.name.is_empty() {
                &spec.origin.pointer
            } else {
                &spec.name
            };
            if node
                .text_metrics
                .is_some_and(|m| m.truncated || (m.measured - m.available).max_element() > 1.)
            {
                warnings.push(format!("Text overflow · {name}"));
            }
            let bounds = p.rotation.bounds(p.rect);
            let visible = p.clip.intersect(self.safe_rect()).intersect(bounds);
            if (bounds.size - visible.size).max_element() > 1. {
                warnings.push(format!("Clipped · {name}"));
            }
        }
        let scale = (tile.size / Vec2::new(size[0] as f32, size[1] as f32)).min_element();
        let room = crate::draw::MAX_QUADS.saturating_sub(queued.len() + 1024);
        if self.paint.instances.len() > room {
            warnings.push("Preview quad limit reached".into());
        }
        for mut item in self.paint.instances.drain(..).take(room) {
            item.fit_device(tile.min, scale);
            queued.push(item);
        }
        self.previews = queued;
        self.stack = stack;
        self.placed.clear();
        self.set_safe_area(old.1);
        self.set_scale_policy(old.2);
        self.set_scale_factor(old.3);
        self.set_viewport(old.0);
        (class, warnings)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod atlas_readback;

#[cfg(test)]
mod paint_tests {
    use super::*;
    use crate::Kind;

    /// The background and text colours `compose` paints for the node `name`.
    fn colours(ui: &Ui, screen: ScreenId, name: &str) -> (Rgba, Rgba) {
        let rect = ui.node_rect(ui.node(screen, name).unwrap()).unwrap();
        let quads = &ui.paint.instances;
        let background = quads
            .iter()
            .find(|quad| quad.bounds() == rect.bounds())
            .expect("the node paints its background");
        let glyph = quads
            .iter()
            .find(|quad| quad.is_glyph() && rect.contains(Vec2::from_slice(&quad.bounds())))
            .expect("the node paints its text");
        (background.colour(), glyph.colour())
    }

    #[test]
    fn a_selected_node_takes_its_selected_colours_and_the_others_keep_theirs() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let on = ui.model().declare("on", Kind::Bool);
        ui.model().declare("off", Kind::Bool);
        ui.model().set_bool(on, true);
        let hud = ui
            .load_screen(&DataPath::from_bytes(
                "fixture.json",
                &br#"{"screen":"hud", "layer":"hud", "root":{"box":{"children":[
                    {"button":{"id":"picked", "text":"A", "state_bind":"on", "style":{
                        "size":[120, 48], "font":"Inter", "colour":[0.9, 0.9, 0.9, 1],
                        "background":[0.1, 0.1, 0.1, 1],
                        "selected_background":[0.8, 0.6, 0.2, 1], "selected_colour":[0, 0, 0, 1]}}},
                    {"button":{"id":"other", "text":"B", "state_bind":"off", "style":{
                        "size":[120, 48], "font":"Inter", "colour":[0.9, 0.9, 0.9, 1],
                        "background":[0.1, 0.1, 0.1, 1],
                        "selected_background":[0.8, 0.6, 0.2, 1], "selected_colour":[0, 0, 0, 1]}}},
                    {"button":{"id":"pip", "text":"C", "state_bind":"off", "style":{
                        "size":[120, 48], "font":"Inter", "colour":[0.9, 0.9, 0.9, 1],
                        "background":[0.1, 0.1, 0.1, 1], "ready":[0.2, 0.9, 0.7, 1]}}}
                ]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(hud);
        ui.compose([2560, 1440], Mat4::IDENTITY);

        let text = [0.9, 0.9, 0.9, 1.0];
        let background = [0.1, 0.1, 0.1, 1.0];
        assert_eq!(
            colours(&ui, hud, "picked"),
            ([0.8, 0.6, 0.2, 1.0], [0.0, 0.0, 0.0, 1.0])
        );
        assert_eq!(colours(&ui, hud, "other"), (background, text));
        // `ready` keeps its meaning: an unselected node with it is filled in its text colour.
        assert_eq!(colours(&ui, hud, "pip"), (text, text));
    }

    #[test]
    fn a_style_extends_theme_tokens_so_a_variation_gives_only_what_differs() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        ui.screen_assets()
            .load_theme(&DataPath::from_bytes(
                "theme.json",
                &br#"{"colours": {"ink": [0.1, 0.1, 0.1, 1], "red": [0.8, 0.1, 0.1, 1]},
                    "button": {
                        "base": {"size": [120, 48], "colour": [0.9, 0.9, 0.9, 1],
                            "background": "$colours.ink", "states": {"hover": {"tint": [1, 1, 1]}}},
                        "danger": {"extends": "$button.base", "background": "$colours.red",
                            "states": {"pressed": {"tint": [1, 0, 0]}}},
                        "quiet": {"colour": [0.5, 0.5, 0.5, 1], "size": null}}}"#[..],
                0,
            ))
            .unwrap();
        let hud = ui
            .load_screen(&DataPath::from_bytes(
                "fixture.json",
                &br#"{"screen":"hud", "layer":"hud", "root":{"box":{"children":[
                    {"button":{"id":"plain", "text":"A", "style":"$button.base"}},
                    {"button":{"id":"danger", "text":"B", "style":"$button.danger"}},
                    {"button":{"id":"wide", "text":"C",
                        "style":{"extends":"$button.danger", "size":[300, 48]}}},
                    {"button":{"id":"mixed", "text":"D",
                        "style":{"extends":["$button.danger", "$button.quiet"],
                            "size":[150, 40]}}}
                ]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(hud);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        let (ink, red) = ([0.1, 0.1, 0.1, 1.0], [0.8, 0.1, 0.1, 1.0]);
        let (light, grey) = ([0.9, 0.9, 0.9, 1.0], [0.5, 0.5, 0.5, 1.0]);
        assert_eq!(colours(&ui, hud, "plain"), (ink, light));
        assert_eq!(colours(&ui, hud, "danger"), (red, light));
        assert_eq!(colours(&ui, hud, "wide"), (red, light));
        assert_eq!(colours(&ui, hud, "mixed"), (red, grey));
        let size = |name| ui.node_rect(ui.node(hud, name).unwrap()).unwrap().size;
        assert_eq!(size("danger"), Vec2::new(120.0, 48.0));
        assert_eq!(size("wide"), Vec2::new(300.0, 48.0));
        assert_eq!(size("mixed"), Vec2::new(150.0, 40.0));
        // The variation's states merge with the ones it extends.
        let screen = ui.screen(hud).unwrap();
        let danger = screen
            .doc
            .nodes
            .iter()
            .find(|n| n.name == "danger")
            .unwrap();
        assert!(danger.visual.state(State::Hover).is_some());
        assert!(danger.visual.state(State::Pressed).is_some());

        for (style, expected) in [
            (
                r#"{"extends": "$button.nothing"}"#,
                "unknown theme token $button.nothing",
            ),
            (
                r#"{"extends": "$colours.red"}"#,
                "extends $colours.red: not an object",
            ),
            (
                r#"{"extends": "button.base"}"#,
                "extends takes theme tokens",
            ),
            (r#"{"extends": 4}"#, "extends takes theme tokens"),
        ] {
            let doc = format!(
                r#"{{"screen":"bad", "layer":"hud", "root":{{"box":{{"style":{style}}}}}}}"#
            );
            let error = ui
                .load_screen(&DataPath::from_bytes("bad.json", doc.into_bytes(), 0))
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{style}: {error}");
        }
    }

    #[test]
    fn unchanged_repeats_match_each_row_in_its_own_slot() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, MAX_ROWS);
        for i in 0..MAX_ROWS {
            ui.model().item(rows, i).set_key(i as u64);
        }
        let json = br#"{"screen":"menu","layer":"menu","root":{"repeat":{
            "list":"rows","item":{"box":{}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        let first = ui.instance(ui.placed[1]).id;
        let last = ui.instance(ui.placed[MAX_ROWS]).id;
        ui.layout([2560, 1440]);
        assert_eq!(ui.screen(menu).unwrap().dom.direct_matches, MAX_ROWS);
        assert_eq!(ui.stats.layout_passes, 0);
        assert!(ui.model().swap_items(rows, 0, MAX_ROWS - 1));
        ui.layout([2560, 1440]);
        assert_eq!(ui.instance(ui.placed[1]).id, last);
        assert_eq!(ui.instance(ui.placed[MAX_ROWS]).id, first);
        ui.layout([2560, 1440]);
        assert_eq!(ui.screen(menu).unwrap().dom.direct_matches, 2 * MAX_ROWS);
    }

    #[test]
    fn a_name_finds_its_first_node_through_every_change_of_the_tree() {
        fn load(ui: &mut Ui, children: &str) -> ScreenId {
            let json = format!(
                r#"{{"screen":"menu","layer":"menu",
                "size_classes":[{{"name":"small","max_width":1000}}],
                "root":{{"box":{{"id":"root","children":[{children}]}}}}}}"#
            );
            ui.load_screen(&DataPath::from_bytes("menu.json", json.as_bytes(), 0))
                .unwrap()
        }
        // `Screen::named` compares the index with a walk through the tree on each lookup.
        fn first(ui: &Ui, menu: ScreenId, name: &str) -> Option<usize> {
            let node = ui.node(menu, name)?;
            let instances = &ui.screen(menu).unwrap().dom.instances;
            instances.iter().position(|i| i.id == node)
        }
        fn count(ui: &Ui, menu: ScreenId, name: &str) -> usize {
            ui.screen(menu)
                .unwrap()
                .dom
                .named
                .get(name)
                .map_or(0, Vec::len)
        }
        let list = r#"{"repeat":{"id":"list","list":"rows","item":{"box":{"id":"row",
            "children":[{"box":{"id":"cell"}}]}}}}"#;
        let copies = r#"{"box":{"id":"copy","size_classes":{"small":{"visible":false}}}},
            {"box":{"id":"copy","visible":false,"size_classes":{"small":{"visible":true}}}}"#;
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 2);
        let menu = load(&mut ui, &format!("{list},{copies}"));
        ui.push(menu);
        ui.layout([2560, 1440]);

        // Rows are added, taken away, and come back in another order.
        assert_eq!(count(&ui, menu, "cell"), 2);
        let row = first(&ui, menu, "row");
        for (len, key) in [(5, 0), (1, 0), (5, 7), (0, 0), (3, 2)] {
            ui.model().set_len(rows, len);
            for i in 0..len {
                ui.model().item(rows, i).set_key((len - i) as u64 + key);
            }
            ui.layout([2560, 1440]);
            assert_eq!(first(&ui, menu, "row"), row);
            assert!(first(&ui, menu, "cell") > row);
        }
        assert!(count(&ui, menu, "cell") >= 5);

        // The window picks between two nodes of one name.
        let wide = first(&ui, menu, "copy").unwrap();
        ui.layout([800, 600]);
        assert_eq!(first(&ui, menu, "copy"), Some(wide + 1));
        ui.layout([2560, 1440]);
        assert_eq!(first(&ui, menu, "copy"), Some(wide));

        // The screen loads again: one node is gone, one has another name, one is new.
        let old = ui.node(menu, "list");
        let again = load(
            &mut ui,
            &format!(
                r#"{{"box":{{"id":"new"}}}},{},{{"box":{{"id":"renamed"}}}}"#,
                list
            ),
        );
        assert_eq!(again, menu);
        ui.layout([2560, 1440]);
        assert_eq!(first(&ui, menu, "copy"), None);
        assert_eq!(first(&ui, menu, "new"), Some(1));
        assert!(first(&ui, menu, "renamed").is_some());
        assert!(ui.node(menu, "list").is_some() && ui.node(menu, "list") != old);
        assert_eq!(ui.node(menu, "never there"), None);
    }

    #[test]
    fn rows_with_the_same_key_keep_their_identity() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 3);
        for i in 0..3 {
            ui.model().item(rows, i).set_key(i as u64);
        }
        let json = br#"{"screen":"menu","layer":"menu","root":{"repeat":{
            "list":"rows","item":{"box":{}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        // The first row takes over the slot that has this key, the second another one.
        ui.model().item(rows, 0).set_key(1);
        ui.layout([2560, 1440]);
        let ids = [1, 2, 3].map(|i| ui.instance(ui.placed[i]).id);
        assert_ne!(ids[0], ids[1]);
        ui.layout([2560, 1440]);
        assert_eq!([1, 2, 3].map(|i| ui.instance(ui.placed[i]).id), ids);
        // A new row does not swap them either.
        ui.model().set_len(rows, 4);
        ui.model().item(rows, 3).set_key(9);
        ui.layout([2560, 1440]);
        assert_eq!([1, 2, 3].map(|i| ui.instance(ui.placed[i]).id), ids);
    }

    #[test]
    fn tiny_row_heights_bound_the_visible_count_before_overscan() {
        for height in [1.0e-8, f32::MIN_POSITIVE] {
            assert_eq!(virtual_rows(40, height, 100., 0.), 0..40);
            assert_eq!(virtual_rows(40, height, 100., height), 0..40);
            assert_eq!(virtual_rows(40, height, 100., 2. * height), 1..40);
            assert_eq!(virtual_rows(0, height, 100., 0.), 0..0);
        }
    }

    fn button_list(count: usize) -> (Ui, crate::SlotId) {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, count);
        for i in 0..count {
            ui.model().item(rows, i).set_key(i as u64);
        }
        let json = br#"{"screen":"menu","layer":"menu","root":{"list":{
            "bind":"rows","row_height":50,"style":{"size":[300,100]},
            "item":{"button":{"on":{"activate":"pick"}}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        (ui, rows)
    }

    #[test]
    fn virtual_lists_reach_items_beyond_the_retained_row_limit() {
        let (mut ui, _) = button_list(MAX_ROWS + 1);
        let point = ui.placed[0].rect.min + Vec2::new(20., 75.);
        ui.input(UiInput::Pointer(point));
        assert!(ui.input(UiInput::Scroll(200_000.)));
        ui.layout([2560, 1440]);
        assert!(ui.input(UiInput::Press));
        assert!(ui.input(UiInput::Release));
        assert_eq!(ui.actions()[0].index, Some(MAX_ROWS));
        assert!(ui.instance(ui.placed[0]).rows.len() <= 4);
        assert_eq!(virtual_rows(MAX_ROWS + 1, 1., 3000., 0.).len(), MAX_ROWS);
    }

    #[test]
    fn moving_up_in_a_virtual_list_reveals_the_previous_row() {
        let (mut ui, _) = button_list(8);
        let point = ui.placed[0].rect.min + Vec2::new(20., 25.);
        let first = ui.hit(point).unwrap();
        ui.input(UiInput::Pointer(point));
        assert!(ui.input(UiInput::Scroll(50.)));
        ui.layout([2560, 1440]);
        let second = ui.hit(point).unwrap();
        assert_ne!(second, first);
        ui.focus(second);
        assert!(ui.input(UiInput::Move(Direction::Up)));
        ui.layout([2560, 1440]);
        assert_eq!(ui.instance(ui.focused().unwrap()).id, first);
        assert_eq!(ui.hit(point), Some(first));
    }

    #[test]
    fn tab_follows_virtual_rows_in_model_order_after_a_swap() {
        let (mut ui, rows) = button_list(4);
        let first = ui.instance(ui.placed[1]).id;
        let second = ui.instance(ui.placed[2]).id;
        assert!(ui.model().swap_items(rows, 0, 1));
        ui.layout([2560, 1440]);
        ui.focus(second);
        assert!(ui.input(UiInput::Tab { backwards: false }));
        assert_eq!(ui.instance(ui.focused().unwrap()).id, first);
        assert!(ui.input(UiInput::Tab { backwards: true }));
        assert_eq!(ui.instance(ui.focused().unwrap()).id, second);
    }

    #[test]
    fn removed_rows_cannot_write_root_bindings_before_layout() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        let enabled = ui.model().declare("enabled", Kind::Bool);
        let label = ui.model().declare("label", Kind::Text);
        ui.model().set_len(rows, 2);
        ui.model().item(rows, 0).set_key(10);
        ui.model().item(rows, 1).set_key(20);
        let json = br#"{"screen":"menu","layer":"menu","root":{"repeat":{
            "list":"rows","item":{"box":{"children":[
                {"toggle":{"id":"toggle","bind":"enabled","on":{"change":"toggle"},"style":{"size":[120,40]}}},
                {"text_input":{"id":"field","bind":"label","on":{"change":"edit"},"style":{"size":[120,40]}}}
            ]}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        let toggle = ui.node(menu, "toggle").unwrap();
        let field = ui.node(menu, "field").unwrap();
        ui.focus(toggle);
        assert!(ui.model().swap_items(rows, 0, 1));
        ui.model().set_len(rows, 1);
        assert!(ui.input(UiInput::Accept));
        ui.focus(field);
        assert!(ui.is_editing());
        ui.edit(ImeEdit::Commit("x"));
        ui.fill_text(field, "y");
        assert_eq!(ui.edit_value().unwrap().0, "");
        assert_eq!(ui.values().bool(enabled), Some(false));
        assert_eq!(ui.values().text(label), Some(""));
        assert!(ui.actions().is_empty());
    }

    #[test]
    fn a_percentage_list_fills_the_root_in_one_pass() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 50);
        let json = br#"{"screen":"menu","layer":"menu","root":{"list":{
            "bind":"rows","row_height":40,"style":{"size":[300,"100%"]},
            "item":{"button":{}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        let point = Vec2::new(20., 1420.);
        let last = ui.hit_placed(point).unwrap();
        assert_eq!(ui.instance(last).repeated, Some(35));
        assert_eq!(ui.stats.layout_passes, 1);
        ui.input(UiInput::Pointer(point));
        assert!(ui.input(UiInput::Scroll(40.)));
        ui.layout([2560, 1440]);
        assert_eq!(ui.stats.layout_passes, 1);
        assert_eq!(
            ui.instance(ui.hit_placed(point).unwrap()).repeated,
            Some(36)
        );
        ui.layout([2560, 1440]);
        assert_eq!(ui.stats.layout_passes, 0);
    }

    #[test]
    fn a_percentage_list_fills_its_parent_as_soon_as_it_grows() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 50);
        let height = ui.model().declare("height", Kind::Float);
        ui.model().set_f32(height, 80.);
        let json = br#"{"screen":"menu","layer":"menu","root":{"box":{
            "style":{"size":[300,80]},"position_bind":{"height":"height"},
            "children":[{"list":{"bind":"rows","row_height":40,
                "style":{"size":[300,"100%"]},"item":{"button":{}}}}]}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("rows.json", &json[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        let point = Vec2::new(20., 780.);
        assert!(ui.hit(point).is_none());
        ui.model().set_f32(height, 800.);
        ui.layout([2560, 1440]);
        assert_eq!(
            ui.instance(ui.hit_placed(point).unwrap()).repeated,
            Some(19)
        );
        ui.layout([2560, 1440]);
        assert_eq!(ui.stats.layout_passes, 0);
    }

    #[test]
    fn a_taller_size_class_fills_the_list_on_the_first_frame() {
        let mut ui = Ui::default();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 30);
        let json = br#"{"screen":"hud","layer":"hud",
            "size_classes":[{"name":"narrow","max_width":1000}],
            "root":{"list":{"bind":"rows","row_height":20,"style":{"size":[100,40]},
                "size_classes":{"narrow":{"style":{"size":[100,200]}}},
                "item":{"box":{"style":{"size":[100,20]}}}}}}"#;
        let hud = ui
            .load_screen(&DataPath::from_bytes("list.json", &json[..], 0))
            .unwrap();
        ui.push(hud);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        ui.set_scale_factor(4.);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert!(ui.placed.len() >= 11, "expected the list and ten rows");
    }

    fn field_copies(password: bool, other: &str) -> Ui {
        let mut ui = Ui::default();
        ui.model().declare("value", Kind::Text);
        ui.model().declare("other", Kind::Text);
        let source = r#"{"screen":"menu","layer":"menu","default_focus":"entry",
            "size_classes":[{"name":"small","max_width":1000}],
            "root":{"box":{"children":[
                {"text_input":{"id":"entry","bind":"value","password":MASK,
                    "size_classes":{"small":{"visible":false}}}},
                {"text_input":{"id":"entry","bind":"OTHER","visible":false,
                    "size_classes":{"small":{"visible":true}}}}
            ]}}}"#
            .replace("MASK", &password.to_string())
            .replace("OTHER", other);
        let menu = ui
            .load_screen(&DataPath::from_bytes("menu.json", source.into_bytes(), 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        ui
    }

    #[test]
    fn field_copies_share_the_active_edit_across_size_classes() {
        let mut ui = field_copies(false, "value");
        let slot = ui.model().find("value").unwrap();
        assert!(ui.edit(ImeEdit::Commit("A")));
        ui.layout([800, 600]);
        assert!(ui.edit(ImeEdit::Commit("B")));
        ui.layout([2560, 1440]);
        assert!(ui.edit(ImeEdit::Commit("C")));
        ui.layout([2560, 1440]);
        assert_eq!(ui.model().text(slot), Some("ABC"));
        assert_eq!(ui.edit_value(), Some(("ABC", 3..3)));
        assert_eq!(ui.instance(ui.focused().unwrap()).run.text, "ABC");

        ui.edit(ImeEdit::Move {
            direction: Direction::Left,
            extend: true,
        });
        ui.edit(ImeEdit::Preedit("xy", Some(1)));
        ui.layout([800, 600]);
        assert_eq!(ui.edit_value(), Some(("ABC", 2..3)));
        let field = ui.instance(ui.focused().unwrap());
        assert_eq!(field.run.text, "ABxyC");
        assert_eq!(field.edit.as_ref().unwrap().composition_cursor, Some(1));
        ui.edit(ImeEdit::Commit("D"));
        ui.layout([2560, 1440]);
        assert_eq!(ui.edit_value(), Some(("ABD", 3..3)));
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("ABC", 2..3)));
        ui.layout([800, 600]);
        ui.undo_edit(true);
        assert_eq!(ui.edit_value(), Some(("ABD", 3..3)));

        ui.model().replace_text(slot, "new");
        ui.layout([2560, 1440]);
        assert_eq!(ui.edit_value(), Some(("new", 3..3)));
    }

    #[test]
    fn a_field_copy_keeps_the_edit_in_its_own_row() {
        let mut ui = Ui::default();
        let list = ui.model().declare("items", Kind::List);
        ui.model().set_len(list, 2);
        for i in 0..2 {
            ui.model().item(list, i).declare("name", Kind::Text);
        }
        let source = br#"{"screen":"menu","layer":"menu","size_classes":[{"name":"small","max_width":1000}],
            "root":{"repeat":{"list":"items","item":{"box":{"children":[
                {"text_input":{"id":"entry","bind":"name","size_classes":{"small":{"visible":false}}}},
                {"text_input":{"id":"entry","bind":"name","visible":false,"size_classes":{"small":{"visible":true}}}}
            ]}}}}}"#;
        let menu = ui
            .load_screen(&DataPath::from_bytes("menu.json", &source[..], 0))
            .unwrap();
        ui.push(menu);
        ui.layout([2560, 1440]);
        let second = ui
            .placed
            .iter()
            .copied()
            .find(|&p| ui.instance(p).repeated == Some(1) && ui.spec(p).name == "entry")
            .unwrap();
        ui.focus(ui.instance(second).id);
        assert!(ui.edit(ImeEdit::Commit("A")));
        ui.layout([800, 600]);
        assert_eq!(ui.instance(ui.focused().unwrap()).repeated, Some(1));
        assert_eq!(ui.edit_value(), Some(("A", 1..1)));
    }

    #[test]
    fn password_copies_stay_masked_and_never_transfer_to_another_binding() {
        let mut ui = field_copies(true, "value");
        ui.edit(ImeEdit::Commit("pin"));
        ui.edit(ImeEdit::Preedit("x", None));
        ui.layout([800, 600]);
        assert!(ui.editing_password());
        assert_eq!(ui.instance(ui.focused().unwrap()).run.text, "••••");

        let mut ui = field_copies(true, "other");
        ui.edit(ImeEdit::Commit("pin"));
        ui.edit(ImeEdit::Preedit("x", None));
        ui.layout([800, 600]);
        assert!(!ui.editing_password());
        assert_eq!(ui.edit_value(), Some(("", 0..0)));
        assert!(ui.instance(ui.focused().unwrap()).run.text.is_empty());
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("", 0..0)));
    }

    #[test]
    fn a_size_class_repaints_its_nodes_and_switching_classes_keeps_the_tree() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let rows = ui.model().declare("rows", Kind::List);
        ui.model().set_len(rows, 3);
        let hud = ui
            .load_screen(&DataPath::from_bytes(
                "fixture.json",
                &br#"{"screen":"hud", "layer":"hud",
                    "size_classes":[{"name":"narrow", "max_width":1000}],
                    "root":{"box":{"children":[
                    {"button":{"id":"go", "text":"A", "style":{"size":[120, 48],
                        "colour":[0.9, 0.9, 0.9, 1], "background":[0.1, 0.1, 0.1, 1]},
                        "size_classes":{"narrow":{"style":{
                            "colour":[0, 0, 0, 1], "background":[0.8, 0.6, 0.2, 1]}}}}},
                    {"list":{"id":"rows", "bind":"rows", "row_height":20, "style":{"size":[100, 40]},
                        "size_classes":{"narrow":{"style":{"size":[100, 60]}}},
                        "item":{"box":{"style":{"size":[100, 20]}}}}}
                ]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(hud);
        let own = ([0.1, 0.1, 0.1, 1.0], [0.9, 0.9, 0.9, 1.0]);
        let narrow = ([0.8, 0.6, 0.2, 1.0], [0.0, 0.0, 0.0, 1.0]);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert_eq!(colours(&ui, hud, "go"), own);
        // The same window at four physical pixels a point is 640 points wide.
        ui.set_scale_factor(4.0);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert_eq!(colours(&ui, hud, "go"), narrow);

        let height = |ui: &Ui| ui.node_rect(ui.node(hud, "rows").unwrap()).unwrap().size.y;
        assert_eq!(height(&ui), 60.0);
        let screen = ui.screen(hud).unwrap();
        let size = (
            screen.dom.instances.len(),
            screen.dom.tree.total_node_count(),
        );
        let shown = |ui: &Ui| ui.placed.iter().filter(|p| p.screen == hud).count();
        let narrow_shown = shown(&ui);
        for factor in [1.0, 4.0].repeat(8) {
            ui.set_scale_factor(factor);
            ui.compose([2560, 1440], Mat4::IDENTITY);
        }
        let screen = ui.screen(hud).unwrap();
        assert_eq!(
            (
                screen.dom.instances.len(),
                screen.dom.tree.total_node_count()
            ),
            size
        );
        assert_eq!(colours(&ui, hud, "go"), narrow);
        assert_eq!((height(&ui), shown(&ui)), (60.0, narrow_shown));
        ui.set_scale_factor(1.0);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert_eq!(colours(&ui, hud, "go"), own);
        assert_eq!(height(&ui), 40.0);
    }
}

#[cfg(test)]
mod skin_tests {
    use super::*;
    use crate::{Kind, UiInput};

    use crate::test_font as font;

    #[test]
    fn hud_feedback_tracks_changes_and_settles() {
        let mut ui = Ui::default();
        ui.load_font(&font("Inter-Regular.ttf")).unwrap();
        let hp = ui.model().declare("hp", Kind::Float);
        let score = ui.model().declare("score", Kind::Int);
        let json = br#"{
    "screen":"hud","layer":"hud","root":{"box":{"style":{"size":[1000,600],"align":"center","justify":"center"},"children":[
    {"text":{"id":"score","bind":"score","style":{"size":[100,50],"colour":[0,1,0,1]},"pop":{"scale":1.5,"seconds":0.25,"flash":[1,0,0,1]}}},
    {"bar":{"id":"hp","bind":"hp","style":{"size":[200,20]},"drain":{"delay":0.25,"seconds":0.5,"colour":[1,1,0,1]},"shake":{"pixels":8,"seconds":0.2}}},
    {"bar":{"id":"plain","bind":"hp","style":{"size":[200,20]}}}
    ]}}}"#;
        let screen = ui
            .load_screen(&DataPath::from_bytes("feedback.json", &json[..], 0))
            .unwrap();
        ui.push(screen);
        ui.model().set_f32(hp, 1.);
        frame(&mut ui, 0.);
        let base = rect(&ui, screen, "hp");
        let plain = rect(&ui, screen, "plain");
        let ghost = |ui: &Ui| {
            ui.paint
                .instances
                .iter()
                .find(|q| q.colour() == [1., 1., 0., 1.])
                .map(|q| {
                    let [x, _, right, _] = q.bounds();
                    right - x
                })
        };
        let digit = |ui: &Ui| {
            ui.paint
                .instances
                .iter()
                .find(|q| q.is_glyph())
                .unwrap()
                .colour()
        };
        assert_eq!(ghost(&ui), None);
        assert_eq!(digit(&ui), [0., 1., 0., 1.]);
        ui.model().set_f32(hp, 0.5);
        ui.model().set_i64(score, 7);
        frame(&mut ui, 1.);
        assert_eq!(digit(&ui), [1., 0., 0., 1.]);
        assert_eq!(rect(&ui, screen, "score").size.x, 150.);
        assert_eq!(rect(&ui, screen, "hp").min.x, base.min.x + 1.);
        assert_eq!(rect(&ui, screen, "plain").bounds(), plain.bounds());
        assert_eq!(ghost(&ui), Some(100.));
        frame(&mut ui, 1.25);
        assert_eq!(ghost(&ui), Some(100.));
        assert_eq!(digit(&ui), [0., 1., 0., 1.]);
        assert_eq!(rect(&ui, screen, "score").size.x, 100.);
        frame(&mut ui, 1.5);
        assert_eq!(ghost(&ui), Some(50.));
        ui.model().set_f32(hp, 0.25);
        frame(&mut ui, 1.5);
        assert_eq!(ghost(&ui), Some(100.));
        frame(&mut ui, 2.5);
        assert_eq!(ghost(&ui), None);
        assert!(ui.shake(ui.node(screen, "hp").unwrap()));
        assert!(!ui.shake(ui.node(screen, "plain").unwrap()));
        frame(&mut ui, 2.5);
        assert_eq!(rect(&ui, screen, "hp").min.x, base.min.x + 1.);
        ui.set_screen_shake(crate::ScreenShake::Full);
        frame(&mut ui, 2.5);
        assert_eq!(rect(&ui, screen, "hp").min.x, base.min.x + 2.);
        ui.set_screen_shake(crate::ScreenShake::Off);
        frame(&mut ui, 2.51);
        assert_eq!(rect(&ui, screen, "hp").min, base.min);
        ui.set_reduce_motion(true);
        ui.model().set_i64(score, 12);
        ui.model().set_f32(hp, 0.);
        frame(&mut ui, 2.55);
        assert_eq!(ghost(&ui), None);
        assert_eq!(digit(&ui), [0., 1., 0., 1.]);
        assert_eq!(rect(&ui, screen, "hp").bounds(), base.bounds());
    }

    /// A UI at the reference size with the screen `root` on it. Inter is the display face
    /// and the default; Noto Sans Arabic is the body face.
    #[test]
    fn stack_motion() {
        let (mut ui, id) = fixture(
            r#"{"box":{"enter":{"fade":true,"duration":1,"delay":0.25},"exit":{"slide":"left","duration":1,"input":"allow"}}}"#,
        );
        frame(&mut ui, 0.75);
        assert!((ui.placed[0].opacity - 0.5).abs() < 0.001);
        assert!(ui.pointer_captured());
        ui.pop(LayerName::Hud);
        frame(&mut ui, 1.25);
        assert!(ui.placed[0].rect.min.x < 0.);
        assert!(!ui.pointer_captured());
        assert!(!ui.transition_done(id));
        frame(&mut ui, 1.75);
        assert!(ui.transition_done(id) && ui.placed.is_empty());
        let (mut plain, id) = fixture(r#"{"box":{}}"#);
        plain.replace(id);
        assert!(plain.transition_done(id));
        plain.pop(LayerName::Hud);
        assert!(plain.stack.is_empty());
    }

    #[test]
    fn a_delayed_entry_and_a_tween_count_as_animation_until_they_end() {
        let (mut ui, id) =
            fixture(r#"{"box":{"id":"a","enter":{"fade":true,"duration":1,"delay":5}}}"#);
        frame(&mut ui, 1.);
        assert!(ui.is_animating(), "it waits for its delay");
        frame(&mut ui, 7.);
        assert!(!ui.is_animating());
        let node = ui.node(id, "a").unwrap();
        assert!(ui.tween(node, Motion::default(), 2., Easing::Linear));
        frame(&mut ui, 8.);
        assert!(ui.is_animating());
        frame(&mut ui, 10.);
        assert!(!ui.is_animating());
    }

    #[test]
    fn a_full_quad_buffer_still_leaves_room_for_the_active_modal() {
        struct Full;
        impl Widget for Full {
            fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
                Vec2::splat(10.)
            }
            fn draw(&self, _: &NodeView<'_>, _: &Model, draw: &mut Draw2d<'_>) {
                draw.quads.resize(
                    crate::draw::MAX_QUADS,
                    Quad {
                        at: Vec2::ZERO,
                        size: Vec2::ONE,
                        color: [1.; 3],
                    },
                );
            }
        }

        let mut ui = Ui::default();
        ui.register_widget("full", Box::new(Full));
        let hud = ui
            .load_screen(&DataPath::from_bytes(
                "hud.json",
                &br#"{"screen":"hud","layer":"hud","root":{"custom":{"widget":"full"}}}"#[..],
                0,
            ))
            .unwrap();
        let dialog = ui
            .load_screen(&DataPath::from_bytes(
                "dialog.json",
                &br#"{"screen":"dialog","layer":"modal",
                "root":{"box":{"style":{"size":[100,50],"background":[1,0,0,1]},
                "children":[{"tooltip":{"text":"Help"}}]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(hud);
        ui.push(dialog);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert_eq!(ui.paint.instances.len(), crate::draw::MAX_QUADS + 1);
        assert_eq!(
            ui.paint.instances.last().unwrap().colour(),
            [1., 0., 0., 1.]
        );
        // The tooltip of the modal comes after every screen.
        let owner = ui.placed.iter().find(|p| p.screen == dialog).unwrap();
        ui.pointer = Some(owner.rect.min + owner.rect.size * 0.5);
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert!(ui.paint.instances.len() > crate::draw::MAX_QUADS + 1);
        ui.pointer = None;
        ui.compose([2560, 1440], Mat4::IDENTITY);
        assert_eq!(ui.paint.instances.len(), crate::draw::MAX_QUADS + 1);
    }

    #[test]
    fn screen_stagger_and_replace() {
        let (mut ui, old) = fixture(r#"{"box":{"exit":{"fade":true,"duration":1}}}"#);
        let next = ui
            .load_screen(&DataPath::from_bytes(
                "next.json",
                &br#"{
            "screen":"next","layer":"hud",
            "enter":{"duration":1,"scale":0.5,"stagger":0.5},
            "root":{"box":{"children":[{"box":{}},{"box":{}}]}}
        }"#[..],
                0,
            ))
            .unwrap();
        ui.replace(next);
        frame(&mut ui, 0.5);
        assert_eq!(ui.top(LayerName::Hud), Some(next));
        assert_eq!(ui.placed[2].scale, 0.75);
        assert_eq!(ui.placed[3].scale, 0.5);
        frame(&mut ui, 1.0);
        assert!(ui.transition_done(old));
        assert!(!ui.transition_done(next));
        frame(&mut ui, 1.5);
        assert!(ui.transition_done(next));
    }

    #[test]
    fn focus_style() {
        let (mut ui, id) = fixture(
            r#"{"button":{"id":"row","style":{"size":[180,60],"background":[0,0,0],"transition":{"seconds":1},"states":{"focused":{"background":[1,0,0]}}}}}"#,
        );
        frame(&mut ui, 0.);
        ui.focus(ui.node(id, "row").unwrap());
        frame(&mut ui, 1.);
        frame(&mut ui, 1.5);
        assert_eq!(background(&ui, id, "row").colour()[0], 0.5);
        let (mut plain, id) =
            fixture(r#"{"button":{"id":"row","style":{"size":[180,60],"background":[0,0,0]}}}"#);
        frame(&mut plain, 0.);
        plain.focus(plain.node(id, "row").unwrap());
        frame(&mut plain, 1.);
        assert_eq!(background(&plain, id, "row").colour()[0], 0.);
    }

    #[test]
    fn blocked_entry_tracks_pointer_without_pressing() {
        let (mut ui, id) = fixture(
            r#"{"button":{"id":"go","enter":{"duration":1,"fade":true},"style":{"size":[200,100]}}}"#,
        );
        frame(&mut ui, 0.5);
        assert!(ui.input(UiInput::Pointer(rect(&ui, id, "go").center())));
        assert!(ui.input(UiInput::Press));
        assert!(ui.pressed.is_none());
        frame(&mut ui, 1.1);
        assert!(ui.input(UiInput::Press));
        assert_eq!(ui.pressed, ui.node(id, "go"));
        ui.push(id);
        assert!(ui.input(UiInput::PointerLeft));
        frame(&mut ui, 2.2);
        assert!(!ui.input(UiInput::Press));
    }

    #[test]
    fn a_wheel_over_a_list_with_nothing_to_scroll_moves_the_page_around_it() {
        let page = |inner: u32| {
            format!(
                r#"{{"scroll":{{"id":"page","style":{{"size":[200,200]}},"children":[
{{"scroll":{{"id":"list","style":{{"size":[200,100],"shrink":0}},"children":[
{{"box":{{"id":"row","style":{{"size":[200,{inner}],"shrink":0}}}}}}]}}}},
{{"box":{{"style":{{"size":[200,600],"shrink":0}}}}}}]}}}}"#
            )
        };
        let turn = |ui: &mut Ui| {
            ui.input(UiInput::Pointer(Vec2::splat(20.)));
            assert!(ui.input(UiInput::Scroll(30.)));
            frame(ui, 0.1);
        };
        let (mut ui, id) = fixture(&page(50));
        frame(&mut ui, 0.);
        turn(&mut ui);
        assert_eq!(rect(&ui, id, "list").min.y, -30.);
        // A list that can move takes the wheel, also at its end, and the page stays.
        let (mut ui, id) = fixture(&page(140));
        frame(&mut ui, 0.);
        for shown in [-30., -40., -40.] {
            turn(&mut ui);
            assert_eq!(rect(&ui, id, "row").min.y, shown);
            assert_eq!(rect(&ui, id, "list").min.y, 0.);
        }
    }

    #[test]
    fn a_direction_whose_named_control_cannot_take_focus_goes_to_the_nearest() {
        let (mut ui, id) = fixture(
            r#"{"box":{"style":{"flex":"row"},"children":[
{"button":{"id":"a","nav":{"right":"play"},"style":{"size":[100,50]}}},
{"button":{"id":"b","style":{"size":[100,50]}}},
{"button":{"id":"play","enabled":"can","style":{"size":[100,50]}}}]}}"#,
        );
        frame(&mut ui, 0.);
        for (enabled, target) in [(false, "b"), (true, "play")] {
            let can = ui.model().declare("can", Kind::Bool);
            ui.model().set_bool(can, enabled);
            frame(&mut ui, 0.);
            ui.focus(ui.node(id, "a").unwrap());
            assert!(ui.input(UiInput::Move(Direction::Right)));
            assert_eq!(ui.screen(id).unwrap().focus, ui.node(id, target));
        }
    }

    #[test]
    fn a_disabled_override_does_not_trap_focus_on_a_slider() {
        let (mut ui, id) = fixture(
            r#"{"box":{"style":{"flex":"row"},"children":[
{"button":{"id":"a","nav":{"right":"play"},"style":{"size":[100,50]}}},
{"slider":{"id":"level","style":{"size":[100,50]}}},
{"button":{"id":"play","enabled":false,"style":{"size":[100,50]}}},
{"button":{"id":"b","nav":{"left":"play"},"style":{"size":[100,50]}}}]}}"#,
        );
        frame(&mut ui, 0.);
        ui.focus(ui.node(id, "a").unwrap());
        for (direction, target) in [(Direction::Right, "b"), (Direction::Left, "a")] {
            assert!(ui.input(UiInput::Move(direction)));
            assert_eq!(
                ui.instance(ui.focused().unwrap()).id,
                ui.node(id, target).unwrap()
            );
        }
        // A slider focused directly still takes Left at its lower limit.
        let level = ui.node(id, "level").unwrap();
        ui.focus(level);
        assert!(ui.input(UiInput::Move(Direction::Left)));
        assert_eq!(ui.instance(ui.focused().unwrap()).id, level);
        assert!(ui.input(UiInput::Move(Direction::Right)));
        assert_eq!(ui.instance(ui.focused().unwrap()).value, 0.05);
    }

    #[test]
    fn a_screen_pushed_over_another_takes_focus_before_its_first_layout() {
        let (mut ui, _) = fixture(r#"{"button":{"id":"open","style":{"size":[200,80]}}}"#);
        frame(&mut ui, 0.);
        let json =
            br#"{"screen":"ask","layer":"modal","default_focus":"no","root":{"box":{"children":[
            {"button":{"id":"no","style":{"size":[100,50]}}},
            {"button":{"id":"yes","style":{"size":[100,50]}}}]}}}"#;
        let ask = ui
            .load_screen(&DataPath::from_bytes("ask.json", &json[..], 0))
            .unwrap();
        ui.push(ask);
        let yes = ui.node(ask, "yes").unwrap();
        ui.focus(yes);
        frame(&mut ui, 0.1);
        assert_eq!(ui.instance(ui.focused().unwrap()).id, yes);
    }

    #[test]
    fn a_pushed_modal_reveals_the_requested_button_on_its_first_layout() {
        let (mut ui, _) = fixture(r#"{"button":{"id":"open","style":{"size":[200,80]}}}"#);
        frame(&mut ui, 0.);
        let json = br#"{"screen":"ask","layer":"modal","default_focus":"no",
            "root":{"scroll":{"style":{"size":[200,100]},"children":[
            {"button":{"id":"no","style":{"size":[100,50],"shrink":0}}},
            {"box":{"style":{"size":[100,200],"shrink":0}}},
            {"button":{"id":"yes","on":{"activate":"confirm"},"style":{"size":[100,50],"shrink":0}}}
            ]}}}"#;
        let ask = ui
            .load_screen(&DataPath::from_bytes("ask.json", &json[..], 0))
            .unwrap();
        ui.push(ask);
        let yes = ui.node(ask, "yes").unwrap();
        ui.focus(yes);
        ui.layout([2560, 1440]);
        assert_eq!(ui.hit(Vec2::new(50., 75.)), Some(yes));
        assert!(ui.input(UiInput::Accept));
        assert_eq!(ui.actions()[0].node, yes);
        // The request is consumed once, so subsequent scrolling can move away.
        ui.input(UiInput::Pointer(Vec2::new(50., 75.)));
        assert!(ui.input(UiInput::Scroll(-200.)));
        ui.layout([2560, 1440]);
        assert_eq!(ui.hit(Vec2::new(50., 25.)), ui.node(ask, "no"));
    }

    #[test]
    fn the_first_layout_reveals_focus_even_when_a_screen_fades_in() {
        let (mut ui, id) = fixture(
            r#"{"scroll":{"enter":{"fade":true,"duration":1},"style":{"size":[200,100]},"children":[
                {"box":{"style":{"size":[100,200],"shrink":0}}},
                {"button":{"id":"end","style":{"size":[100,50],"shrink":0}}}]}}"#,
        );
        let end = ui.node(id, "end").unwrap();
        ui.focus(end);
        frame(&mut ui, 0.);
        assert_eq!(rect(&ui, id, "end").max().y, 100.);
        frame(&mut ui, 1.1);
        assert_eq!(ui.hit(Vec2::new(50., 75.)), Some(end));
    }

    #[test]
    fn a_window_without_a_size_keeps_nothing_for_later() {
        let (mut ui, _) = fixture(r#"{"box":{}}"#);
        let mut text = crate::RichText::new("news", "body", 20);
        for _ in 0..3 {
            ui.immediate().quads.push(Quad {
                at: Vec2::ZERO,
                size: Vec2::ONE,
                color: [1.; 3],
            });
            ui.rich_text(&mut text, Rect::new(Vec2::ZERO, Vec2::splat(200.)), 0.);
            ui.compose([0, 0], Mat4::IDENTITY);
        }
        frame(&mut ui, 0.);
        assert_eq!(ui.stats().quads, 0);
    }

    #[test]
    fn a_wrapped_text_breaks_at_the_width_of_its_box() {
        let words = "word ".repeat(80);
        let words = words.trim_end();
        let fits = |ui: &Ui, node: NodeRef| {
            let p = ui.placed_node(node).unwrap();
            let run = &ui.instance(p).run;
            assert!(run.size.x > p.rect.size.x * 0.7, "{:?}", run.size);
            assert!(
                run.size.x <= p.rect.size.x + 1.,
                "{:?} {:?}",
                run.size,
                p.rect
            );
            assert!(
                run.size.y <= p.rect.size.y + 1.,
                "{:?} {:?}",
                run.size,
                p.rect
            );
        };
        // The bundled subtitles on a desktop, turned to a phone and back.
        let mut ui = Ui::default();
        ui.load_font(&font("Inter-Regular.ttf")).unwrap();
        let captions = crate::prefabs::Captions::load(&mut ui).unwrap();
        for (name, kind) in [
            ("caption_text", Kind::Text),
            ("caption_visible", Kind::Bool),
        ] {
            let slot = ui.model().declare(name, kind);
            ui.model().set_text(slot, words);
            ui.model().set_bool(slot, true);
        }
        ui.push(captions.screen);
        let text = ui.node(captions.screen, "subtitles").unwrap();
        for size in [[1280, 720], [390, 844], [1280, 720]] {
            ui.compose(size, Mat4::IDENTITY);
            fits(&ui, text);
            assert!(ui.node_rect(text).unwrap().max().x <= size[0] as f32);
            // The width stays, so nothing is laid out again.
            ui.compose(size, Mat4::IDENTITY);
            assert_eq!(ui.stats.layout_passes, 0);
        }

        let (mut ui, id) = fixture(&format!(
            r#"{{"box":{{"style":{{"size":[300,"auto"],"align":"stretch"}},"children":[
{{"text":{{"id":"percent","text":"{words}","style":{{"size":["100%","auto"],"wrap":true}}}}}},
{{"text":{{"id":"stretched","text":"{words}","style":{{"wrap":true}}}}}},
{{"text":{{"id":"last","text":"end"}}}}]}}}}"#
        ));
        frame(&mut ui, 0.);
        for name in ["percent", "stretched"] {
            fits(&ui, ui.node(id, name).unwrap());
            assert_eq!(rect(&ui, id, name).size.x, 300.);
        }
        assert!(rect(&ui, id, "last").min.y >= rect(&ui, id, "stretched").max().y);

        // A box as wide as its text gives no width: it must not shrink from frame to frame.
        let (mut ui, id) = fixture(
            r#"{"box":{"children":[{"box":{"children":[
{"text":{"id":"own","text":"some words","style":{"size":["100%","auto"],"wrap":true}}}]}}]}}"#,
        );
        frame(&mut ui, 0.);
        let first = rect(&ui, id, "own");
        for now in 1..4 {
            ui.screen_mut(id).dom.dirty = true;
            frame(&mut ui, f64::from(now));
            assert_eq!(rect(&ui, id, "own"), first);
        }
    }

    #[test]
    fn enabling_reduced_motion_stops_a_fling() {
        let (mut ui, id) = fixture(
            r#"{"scroll":{"momentum":true,"style":{"size":[200,100]},"children":[{"box":{"id":"long","style":{"size":[200,600]}}}]}}"#,
        );
        frame(&mut ui, 0.);
        ui.input(UiInput::Pointer(Vec2::splat(10.)));
        ui.input(UiInput::Scroll(40.));
        ui.set_reduce_motion(true);
        frame(&mut ui, 0.1);
        assert_eq!(rect(&ui, id, "long").min.y, -40.);
    }

    #[test]
    fn layout_kit() {
        let (mut ui, id) = fixture(
            r#"{"box":{"style":{"size":[200,500]},"children":[
{"box":{"style":{"wrap_grid":true,"size":[200,100]},"children":[
{"button":{"tab":0,"id":"one","style":{"size":[120,40]}}},
{"button":{"tab":1,"id":"two","style":{"size":[120,40]}}}]}},
{"text":{"panel":0,"id":"a","text":"First"}},
{"text":{"panel":1,"id":"b","text":"Second"}},
{"scroll":{"id":"s","momentum":true,"scrollbar":true,"style":{"size":[200,100]},"children":[{"box":{"id":"long","style":{"size":[200,600]}}}]}}
]}}"#,
        );
        frame(&mut ui, 0.);
        assert!(rect(&ui, id, "two").min.y > rect(&ui, id, "one").min.y);
        assert!(ui.node_rect(ui.node(id, "b").unwrap()).is_none());
        ui.focus(ui.node(id, "two").unwrap());
        ui.input(UiInput::Accept);
        frame(&mut ui, 0.1);
        assert!(ui.node_rect(ui.node(id, "a").unwrap()).is_none());
        ui.input(UiInput::Pointer(rect(&ui, id, "s").center()));
        ui.input(UiInput::Scroll(40.));
        frame(&mut ui, 0.15);
        let y = rect(&ui, id, "long").min.y;
        frame(&mut ui, 0.2);
        assert!(rect(&ui, id, "long").min.y < y);
        let (mut plain, id) = fixture(
            r#"{"scroll":{"style":{"size":[200,100]},"children":[{"box":{"id":"long","style":{"size":[200,600]}}}]}}"#,
        );
        frame(&mut plain, 0.);
        plain.input(UiInput::Pointer(Vec2::splat(10.)));
        plain.input(UiInput::Scroll(40.));
        frame(&mut plain, 0.1);
        frame(&mut plain, 0.2);
        assert_eq!(rect(&plain, id, "long").min.y, -40.);
    }

    #[test]
    fn scrollbars_lie_over_their_list_and_under_what_comes_later() {
        // An outer list that starts with an inner one, then a panel over both.
        let (mut ui, _) = fixture(
            r#"{"box":{"style":{"size":[400,300]},"children":[
{"scroll":{"scrollbar":true,"style":{"size":[200,100],"colour":[1,0,0,1]},"children":[
{"scroll":{"scrollbar":true,"style":{"size":[100,50],"shrink":0,"colour":[0,0,1,1]},"children":[
{"box":{"style":{"size":[90,200],"shrink":0,"background":[0,1,1,1]}}}]}},
{"box":{"style":{"size":[150,600],"shrink":0,"background":[0,1,0,1]}}}]}},
{"box":{"style":{"position":"absolute","left":0,"top":0,"size":[400,300],"background":[1,1,1,1]}}}]}}"#,
        );
        frame(&mut ui, 0.);
        let order: Vec<_> = ui
            .paint
            .instances
            .iter()
            .map(|quad| quad.colour().map(|part| part > 0.5))
            .collect();
        let at = |r, g, b| {
            let found: Vec<_> = (0..order.len())
                .filter(|&i| order[i][..3] == [r, g, b])
                .collect();
            assert_eq!(found.len(), 1, "{order:?}");
            found[0]
        };
        let painted = [
            at(false, true, true),
            at(false, false, true),
            at(false, true, false),
            at(true, false, false),
            at(true, true, true),
        ];
        assert!(painted.is_sorted(), "{painted:?}");
        assert!(ui.scrollbars.is_empty());
    }

    #[test]
    fn bundled_dialog_traps_and_returns_focus() {
        let (mut ui, hud) = fixture(r#"{"button":{"id":"open","style":{"size":[200,80]}}}"#);
        frame(&mut ui, 0.);
        ui.focus(ui.node(hud, "open").unwrap());
        let dialog = ui
            .load_screen(&DataPath::from_bytes(
                "dialog.json",
                crate::DIALOG_SCREEN,
                0,
            ))
            .unwrap();
        ui.push(dialog);
        frame(&mut ui, 1.);
        for _ in 0..5 {
            ui.input(UiInput::Tab { backwards: false });
            assert_eq!(ui.focused().unwrap().screen, dialog);
        }
        ui.pop(LayerName::Modal);
        assert_eq!(ui.focused().unwrap().screen, hud);
    }

    #[test]
    fn text_fit_rules() {
        let (mut ui, _) =
            fixture(r#"{"text":{"text":"old","style":{"size":[4,10],"overflow":"clip"}}}"#);
        frame(&mut ui, 0.);
        assert_eq!(ui.text_violations().count(), 0);
        let id=ui.load_screen(&DataPath::from_bytes("fit.json",&br#"{"screen":"fit","layer":"menu","min_text_px":30,"no_truncation":true,"root":{"box":{"children":[
{"text":{"text":"small","style":{"font_size":22}}},
{"text":{"text":"too long","style":{"font_size":36,"size":[24,48],"overflow":"ellipsis"}}}
]}}}"#[..],0)).unwrap();
        ui.push(id);
        frame(&mut ui, 1.);
        let errors: Vec<_> = ui.text_violations().collect();
        assert_eq!(errors.len(), 2);
        assert!(errors[0].below_floor && errors[0].origin.pointer.contains("children/0"));
        assert!(errors[1].truncated && !errors[1].below_floor);
    }

    fn fixture(root: &str) -> (Ui, ScreenId) {
        let mut ui = Ui::default();
        ui.load_font_as("display", &font("Inter-Regular.ttf"))
            .unwrap();
        ui.load_font_as("body", &font("NotoSansArabic.ttf"))
            .unwrap();
        for (name, shade) in [("tile", 40), ("tile.hover", 80), ("tile.pressed", 120)] {
            ui.register_image(name, [16, 16], &[shade; 16 * 16 * 4])
                .unwrap();
        }
        ui.model().declare("on", Kind::Bool);
        ui.model().declare("can", Kind::Bool);
        ui.model().declare("hue", Kind::Text);
        let doc = format!(r#"{{"screen":"hud", "layer":"hud", "root":{root}}}"#);
        let screen = ui
            .load_screen(&DataPath::from_bytes("skin.json", doc.into_bytes(), 0))
            .unwrap();
        ui.push(screen);
        (ui, screen)
    }

    #[cfg(feature = "dev")]
    #[test]
    fn dev_overlay_draws_registered_thumbnail() {
        let (mut ui, _) = fixture(r#"{"box":{}}"#);
        let tile = Rect::new(Vec2::new(30., 42.), Vec2::splat(48.));
        let mut overlay = crate::DevOverlay::default();
        overlay.images.push((tile, "tile".into()));
        ui.dev_overlay(overlay);
        frame(&mut ui, 0.);
        assert!(
            ui.paint
                .instances
                .iter()
                .any(|q| q.is_image() && q.bounds() == tile.bounds())
        );
        frame(&mut ui, 1.);
        assert!(!ui.paint.instances.iter().any(|q| q.is_image()));
    }

    #[test]
    fn five_hundred_nameplates_share_one_draw() {
        use glam::Vec3;
        let (mut ui, _) = fixture(r#"{"box":{}}"#);
        let name = ui.world().register_text("unit", "Unit");
        let style = ui
            .world()
            .register_label_style("tag", "display", 22, [1.; 4]);
        let bar = crate::Bar {
            fill: 0.5,
            trail: 0.7,
            overlay: 0.,
            color: [1.; 3],
        };
        let mut samples = [0u128; 101];
        for (i, sample) in samples.iter_mut().enumerate() {
            for j in 0..500 {
                let pos = Vec3::new(
                    (j % 25) as f32 * 0.08 - 0.96,
                    (j / 25) as f32 * 0.1 - 0.95,
                    0.5,
                );
                ui.world()
                    .nameplate(pos, &bar, name, style, Vec3::ZERO, 0.0..2.0);
            }
            frame(&mut ui, i as f64);
            *sample = ui.stats.cpu.as_micros();
            assert_eq!(ui.stats.draws, 1);
            assert_eq!(ui.world_range.end, 500 * (3 + 4));
        }
        samples[1..].sort_unstable();
        eprintln!(
            "500 plates CPU median {} us p95 {} us",
            samples[50], samples[95]
        );
        for x in [2., 0.] {
            ui.world().nameplate(
                Vec3::new(x, 0., 0.5),
                &bar,
                name,
                style,
                Vec3::ZERO,
                0.0..1.0,
            );
        }
        ui.world()
            .nameplate(Vec3::ZERO, &bar, name, style, Vec3::Z, 0.0..1.0);
        frame(&mut ui, 102.);
        assert_eq!(ui.world_range.end, 7);
        assert_eq!(ui.paint.instances[0].colour()[3], 0.48);
        let (mut ui, _) = fixture(r#"{"box":{"style":{"size":[2560,1440],"background":[1,1,1]}}}"#);
        let name = ui.world().register_text("unit", "Unit");
        let style = ui
            .world()
            .register_label_style("tag", "display", 22, [1.; 4]);
        ui.world()
            .nameplate(Vec3::ZERO, &bar, name, style, Vec3::ZERO, 0.0..1.0);
        ui.world().bar(Vec3::ZERO, &bar);
        frame(&mut ui, 103.);
        assert_eq!(ui.world_range.end, 3);
        assert_eq!(ui.paint.instances[0].colour()[3], 0.96);
        assert!(ui.reads_scene_depth());
        for instance in &mut ui.paint.instances {
            instance.show_through_scene();
        }
        assert!(!ui.reads_scene_depth(), "nothing in the scene hides it");
        frame(&mut ui, 104.);
        assert!(!ui.reads_scene_depth(), "no world UI");
    }

    #[test]
    fn themed_numbers_draw_the_selected_face_size_and_layers() {
        let mut ui = Ui::default();
        ui.load_font_as("display", &font("Inter-Regular.ttf"))
            .unwrap();
        ui.load_font_as("body", &font("NotoSansArabic.ttf"))
            .unwrap();
        let draw = |ui: &mut Ui| {
            ui.world().number(
                glam::Vec3::ZERO,
                &crate::Number {
                    value: 8,
                    color: [0., 1., 0.],
                    scale: 1.,
                },
            );
            frame(ui, 0.);
            let face = ui.paint.instances.last().unwrap();
            let [x, y, r, b] = face.bounds();
            (
                r - x,
                b - y,
                face.uv(),
                face.colour(),
                ui.paint.instances.len(),
            )
        };
        let default = draw(&mut ui);
        let theme = |ui: &mut Ui, family: &str, size: u16| {
            let json = serde_json::json!({"number_style":"styles.hit","styles":{"hit":{
                "font":family,"font_size":size,"weight":400,"colour":[255,0,0],
                "text_outline":{"width":1,"colour":[0,0,0]},
                "text_shadow":{"offset":[2,3],"colour":[0,0,0]}
            }}});
            ui.screen_assets()
                .load_theme(&DataPath::from_bytes(
                    "numbers.json",
                    json.to_string().into_bytes(),
                    0,
                ))
                .unwrap();
        };
        theme(&mut ui, "display", 40);
        let inter = draw(&mut ui);
        theme(&mut ui, "body", 40);
        let noto = draw(&mut ui);
        assert_ne!(inter.2, noto.2);
        assert_ne!((inter.0, inter.1), (noto.0, noto.1));
        theme(&mut ui, "body", 80);
        let large = draw(&mut ui);
        assert!(large.1 > noto.1);
        assert_eq!(large.3, [1., 0., 0., 1.]);
        assert_eq!(large.4, 3);
        let id = ui
            .world()
            .register_label_style("override", "display", 32, [1.; 4]);
        ui.world().set_number_style(id);
        assert_eq!(draw(&mut ui), default);
    }

    #[test]
    fn numbers_rise_and_shrink_unless_motion_is_reduced_and_always_fade() {
        let mut ui = Ui::default();
        ui.load_font_as("display", &font("Inter-Regular.ttf"))
            .unwrap();
        let mut draw = |reduce: bool| {
            ui.set_reduce_motion(reduce);
            [0., 0.5, 0.9].map(|age| {
                ui.world().number_with(
                    glam::Vec3::ZERO,
                    &crate::Number {
                        value: 8,
                        color: [1.; 3],
                        scale: 1.,
                    },
                    crate::NumberOptions {
                        age: Some(age),
                        ..Default::default()
                    },
                );
                frame(&mut ui, 0.);
                assert_eq!(ui.paint.instances.len(), 1);
                let digit = &ui.paint.instances[0];
                (digit.bounds(), digit.colour()[3])
            })
        };
        let [start, middle, end] = draw(false);
        let width = |[left, _, right, _]: [f32; 4]| right - left;
        assert!(width(start.0) > width(middle.0), "it pops at first");
        assert!(
            start.0[3] > middle.0[3] && middle.0[3] > end.0[3],
            "it rises"
        );
        assert!(middle.1 > end.1, "it fades");

        let [start, middle, end] = draw(true);
        assert_eq!(start.0, middle.0);
        assert_eq!(middle.0, end.0);
        assert!(middle.1 > end.1, "it still fades");
    }

    #[test]
    fn screen_and_numbers_share_a_theme_text_style() {
        let mut ui = Ui::default();
        ui.load_font_as("display", &font("Inter-Regular.ttf"))
            .unwrap();
        ui.load_font_as("body", &font("NotoSansArabic.ttf"))
            .unwrap();
        ui.screen_assets()
            .load_theme(&DataPath::from_bytes(
                "shared.json",
                br#"{
            "font_fallbacks":{"display":["body"]},
            "number_style":"hit",
            "hit":{"font":"display","weight":600,"tabular":true,"features":{"tnum":1,"kern":0}}
        }"#
                .to_vec(),
                0,
            ))
            .unwrap();
        ui.load_screen(&DataPath::from_bytes(
            "hud.json",
            br#"{"screen":"hud","layer":"hud",
            "root":{"text":{"text":"11","style":"$hit"}}}"#
                .to_vec(),
            0,
        ))
        .unwrap();
        let style = &ui.assets.number_style.as_ref().unwrap().font;
        assert_eq!(style.weight, Some(600));
        assert_eq!(style.fallbacks, ["body"]);
        assert_eq!(style.features.features.len(), 2);
        assert!(ui.fonts.contains_key(style));
    }

    #[test]
    fn invalid_text_options_report_file_and_field() {
        let mut ui = Ui::default();
        ui.load_font_as("display", &font("Inter-Regular.ttf"))
            .unwrap();
        for features in [
            r#"{"zzzz":1}"#,
            r#"{"bad":1}"#,
            r#"{"ss21":1}"#,
            r#"{"kern":-1}"#,
            r#"{"liga":0.5}"#,
            "[]",
            "false",
        ] {
            let doc = format!(
                r#"{{"screen":"hud","layer":"hud","root":{{"text":{{"text":"AV","style":{{"features":{features}}}}}}}}}"#
            );
            let error = ui
                .load_screen(&DataPath::from_bytes(
                    "bad-screen.json",
                    doc.into_bytes(),
                    0,
                ))
                .err()
                .unwrap()
                .to_string();
            assert!(
                error.contains("features") && error.contains("bad-screen.json"),
                "{error}"
            );
        }
        for (field, doc) in [
            (
                "font_fallbacks",
                r#"{"font_fallbacks":{"display":["missing"]}}"#,
            ),
            (
                "font_fallbacks",
                r#"{"font_fallbacks":{"unknown":["display"]}}"#,
            ),
            (
                "font_fallbacks",
                r#"{"font_fallbacks":{"display":"display"}}"#,
            ),
            ("number_style", r#"{"number_style":"missing"}"#),
            (
                "number_style",
                r#"{"number_style":"hit","hit":{"weight":1001}}"#,
            ),
            (
                "number_style",
                r#"{"number_style":"hit","hit":{"font_size":0}}"#,
            ),
            (
                "number_style",
                r#"{"number_style":"hit","hit":{"outline":{"width":10,"colour":[1,1,1]}}}"#,
            ),
        ] {
            let error = ui
                .screen_assets()
                .load_theme(&DataPath::from_bytes(
                    "bad-theme.json",
                    doc.as_bytes().to_vec(),
                    0,
                ))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(field) && error.contains("bad-theme.json"),
                "{error}"
            );
        }
    }

    /// Composes the frame at `now` seconds on the UI clock.
    fn frame(ui: &mut Ui, now: f64) {
        let time = FrameTime {
            now,
            ..FrameTime::default()
        };
        struct NoRigs;
        impl Sockets for NoRigs {
            fn socket(
                &self,
                _: amper_client_core::RigId,
                _: amper_client_core::SocketId,
            ) -> Option<glam::Affine3A> {
                None
            }
            fn root(&self, _: amper_client_core::RigId) -> Option<glam::Affine3A> {
                None
            }
        }
        ui.update(time, &NoRigs, Mat4::IDENTITY);
        ui.compose([2560, 1440], Mat4::IDENTITY);
    }

    fn rect(ui: &Ui, screen: ScreenId, name: &str) -> Rect {
        ui.node_rect(ui.node(screen, name).unwrap()).unwrap()
    }

    #[test]
    fn a_child_turns_about_its_own_pivot_inside_the_parent_turn() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[{"box":{"style":{"anchor":"top_left","left":300,"top":300,"size":[200,100],"rotate":90,"pivot":[0,0]},"children":[{"button":{"id":"slip","on":{"activate":"tap"},"style":{"size":[160,40]}}}]}}]}}"#,
        );
        frame(&mut ui, 0.0);
        let node = ui.node(screen, "slip").unwrap();
        let layout = ui.node_rect(node).unwrap();
        assert!(ui.tween(
            node,
            Motion::default().with_rotation(180.0),
            2.0,
            Easing::Linear
        ));
        // Parent turns the child's centre (380,320) to (280,380).
        for (now, inside, outside) in [
            (0.0, Vec2::new(280., 445.), Vec2::new(345., 380.)),
            (1.0, Vec2::new(345., 380.), Vec2::new(280., 445.)),
            (2.0, Vec2::new(280., 445.), Vec2::new(345., 380.)),
        ] {
            frame(&mut ui, now);
            assert_eq!(ui.node_rect(node), Some(layout));
            assert_eq!(ui.hit(inside), Some(node));
            assert_eq!(ui.hit(outside), None);
        }
        let unrotated_corner = layout.min + Vec2::new(150., 5.);
        assert!(!ui.captures_pointer(unrotated_corner));
        assert!(ui.input(UiInput::Pointer(Vec2::new(280., 445.))));
        assert!(ui.input(UiInput::Press));
        assert!(ui.input(UiInput::Release));
        assert_eq!(ui.actions().last().unwrap().node, node);
    }

    #[test]
    fn actions_that_do_not_fit_the_buffer_are_counted() {
        let (mut ui, screen) =
            fixture(r#"{"button":{"id":"tap","on":{"activate":"tap"},"style":{"size":[100,40]}}}"#);
        frame(&mut ui, 0.0);
        let node = ui.node(screen, "tap").unwrap();
        ui.focus(node);
        let room = 2 * MAX_ACTIONS;
        for _ in 0..room {
            ui.input(UiInput::Accept);
        }
        assert_eq!((ui.actions().len(), ui.dropped_actions()), (room, 0));
        for _ in 0..3 {
            ui.input(UiInput::Accept);
        }
        assert_eq!((ui.actions().len(), ui.dropped_actions()), (room, 3));
        ui.clear_actions();
        ui.input(UiInput::Accept);
        assert_eq!((ui.actions().len(), ui.dropped_actions()), (1, 3));
    }

    #[test]
    fn logical_floor_precedes_wrapping_and_zero_restores_reference_sizes() {
        let mut ui = Ui::default();
        ui.load_font(&font("Inter-Regular.ttf")).unwrap();
        ui.screen_assets()
            .load_theme(&DataPath::from_bytes(
                "theme.json",
                br#"{"min_text_px":16}"#.to_vec(),
                0,
            ))
            .unwrap();
        let doc = br#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
            {"text":{"id":"raised","text":"WWWWWWWWWWWW","style":{"size":[300,5000],"wrap":true}}},
            {"text":{"id":"off","text":"WWWWWWWWWWWW","style":{"size":[300,5000],"wrap":true,"min_text_px":0}}},
            {"text":{"id":"large","text":"A","style":{"font_size":400}}},
            {"text":{"id":"override","text":"A","style":{"min_text_px":18.25}}}
        ]}}}"#;
        let screen = ui
            .load_screen(&DataPath::from_bytes("floor.json", doc.to_vec(), 0))
            .unwrap();
        ui.push(screen);
        for (viewport, factor, base, large) in [
            ([390, 844], 1., 3., 61.),
            ([390, 844], 2., 3., 61.),
            ([390, 844], 3., 3., 61.),
            ([1280, 720], 1., 11., 200.),
        ] {
            ui.compose(viewport, Mat4::IDENTITY);
            ui.set_scale_factor(factor);
            ui.compose(viewport, Mat4::IDENTITY);
            let metrics = |name| ui.text_metrics(ui.node(screen, name).unwrap()).unwrap();
            let raised = metrics("raised");
            assert_eq!(raised.font_size, 16.);
            assert!(raised.measured.y > 20.);
            assert!(raised.measured.x <= raised.available.x);
            assert_eq!(metrics("off").font_size, base / factor);
            assert_eq!(metrics("off").measured.y, (base * 1.2).ceil() / factor);
            assert_eq!(metrics("large").font_size, large / factor);
            assert_eq!(
                metrics("override").font_size,
                (18.25 * factor).ceil() / factor
            );
        }
        ui.set_scale(0.8);
        ui.compose([1280, 720], Mat4::IDENTITY);
        assert_eq!(
            ui.text_metrics(ui.node(screen, "raised").unwrap())
                .unwrap()
                .font_size,
            16.
        );
    }

    #[test]
    fn default_text_matches_the_original_pixel_sizes() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"text":{"id":"default","text":"Sample"}},
            {"text":{"id":"explicit","text":"Sample","style":{"line_height":1.2}}}
        ]}}"#,
        );
        for (viewport, factor, physical) in [
            ([390, 844], 1., 3.),
            ([390, 844], 2., 3.),
            ([390, 844], 3., 3.),
            ([1280, 720], 1., 11.),
            ([2560, 1440], 1., 22.),
        ] {
            ui.set_scale_factor(factor);
            ui.compose(viewport, Mat4::IDENTITY);
            let metrics = |name| ui.text_metrics(ui.node(screen, name).unwrap()).unwrap();
            let m = metrics("default");
            assert_eq!(m.font_size, physical / factor);
            assert_eq!(m.measured.y, (physical * 1.2).ceil() / factor);
            assert_eq!(m, metrics("explicit"));
        }
    }

    #[test]
    fn metrics_describe_the_final_box_and_truncation() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"id":"root","children":[
            {"text":{"id":"fits","text":"Hi","style":{"font_size":30,"size":[100,60],"overflow":"ellipsis"}}},
            {"text":{"id":"wrap","text":"WWW","style":{"font_size":30,"size":[35,140],"wrap":true,"line_height":1.5,"overflow":"ellipsis"}}},
            {"text":{"id":"short","text":"WWW","style":{"font_size":30,"size":[35,90],"wrap":true,"line_height":1.5,"overflow":"ellipsis"}}},
            {"text":{"id":"clip","text":"WWW","style":{"font_size":30,"size":[35,90],"overflow":"clip"}}}
        ]}}"#,
        );
        ui.set_scale_factor(2.);
        ui.layout([2560, 1440]);
        assert!(ui.text_metrics(ui.node(screen, "fits").unwrap()).is_none());
        for _ in 0..2 {
            ui.compose([2560, 1440], Mat4::IDENTITY);
            assert!(ui.text_metrics(ui.node(screen, "root").unwrap()).is_none());
            let metrics = |name| ui.text_metrics(ui.node(screen, name).unwrap()).unwrap();
            let fits = metrics("fits");
            assert_eq!(fits.font_size, 15.);
            assert_eq!(fits.available, Vec2::new(50., 30.));
            assert_eq!(fits.measured.y, 18.);
            assert!(fits.measured.x > 0. && fits.measured.x < 50. && !fits.truncated);
            let wrapped = metrics("wrap");
            assert_eq!(wrapped.measured.y, 67.5);
            assert!(!wrapped.truncated);
            let short = metrics("short");
            assert_eq!(short.available, Vec2::new(17.5, 45.));
            assert_eq!(short.measured.y, 45.);
            assert!(short.measured.x <= short.available.x && short.truncated);
            let clip = metrics("clip");
            assert!(clip.measured.x > clip.available.x && clip.truncated);
        }
    }

    #[test]
    fn text_stays_whole_while_its_screen_grows() {
        // A line, a paragraph as high as its lines, and a label that never fits its box.
        let (mut ui, screen) = fixture(
            r#"{"box":{"enter":{"scale":0.9,"duration":0.25},"children":[
                {"text":{"id":"line","text":"Continue","style":{
                    "anchor":"top_left","left":101,"top":53,"overflow":"ellipsis"}}},
                {"text":{"id":"wrapped","text":"WWWW WWWW WWWW","style":{
                    "anchor":"top_left","left":77,"top":211,"size":[140,"auto"],"font_size":32,
                    "wrap":true,"overflow":"ellipsis"}}},
                {"text":{"id":"cut","text":"WWWWWWWW","style":{
                    "anchor":"top_left","left":303,"top":407,"size":[89,64],"font_size":32,
                    "overflow":"ellipsis"}}}
            ]}}"#,
        );
        // The letters as their places in the atlas, in drawing order.
        let letters = |ui: &Ui| {
            let glyphs = ui.paint.instances.iter().filter(|quad| quad.is_glyph());
            glyphs.map(|quad| quad.uv()).collect::<Vec<_>>()
        };
        frame(&mut ui, 0.);
        let first = letters(&ui);
        assert!(first.len() > "Continue".len() + 12);
        let laid_out = ui.text.laid_out;
        for step in 1..=16 {
            frame(&mut ui, f64::from(step) / 60.);
            assert_eq!(ui.transition_done(screen), step > 14, "step {step}");
            assert_eq!(letters(&ui), first, "step {step}");
            for (name, truncated) in [("line", false), ("wrapped", false), ("cut", true)] {
                let metrics = ui.text_metrics(ui.node(screen, name).unwrap()).unwrap();
                assert_eq!(metrics.truncated, truncated, "{name} in step {step}");
            }
        }
        assert_eq!(ui.text.laid_out, laid_out);
    }

    #[test]
    fn undoing_a_deletion_returns_the_caret_without_a_selection() {
        let (mut ui, screen) = fixture(r#"{"text_input":{"id":"entry","bind":"hue"}}"#);
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        for c in ["a", "b", "c"] {
            ui.edit(ImeEdit::Commit(c));
        }
        ui.edit(ImeEdit::Delete { backwards: true });
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("abc", 3..3)));
        ui.edit(ImeEdit::Commit("d"));
        assert_eq!(ui.edit_value(), Some(("abcd", 4..4)));

        ui.edit(ImeEdit::Move {
            direction: Direction::Up,
            extend: false,
        });
        ui.edit(ImeEdit::Delete { backwards: false });
        ui.edit(ImeEdit::Delete { backwards: false });
        assert_eq!(ui.edit_value(), Some(("cd", 0..0)));
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("abcd", 0..0)));
        // A selection the player made comes back.
        ui.edit(ImeEdit::SelectAll);
        ui.edit(ImeEdit::Delete { backwards: true });
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("abcd", 0..4)));
    }

    #[test]
    fn a_field_the_game_clears_forgets_its_text() {
        let (mut ui, screen) =
            fixture(r#"{"text_input":{"id":"entry","bind":"hue","password":true}}"#);
        let slot = ui.model().find("hue").unwrap();
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        let empty_it = |ui: &mut Ui| {
            ui.edit(ImeEdit::Commit("secret"));
            ui.edit(ImeEdit::SelectAll);
            ui.edit(ImeEdit::Delete { backwards: true });
        };
        empty_it(&mut ui);
        frame(&mut ui, 1.);
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("secret", 0..6)));
        ui.edit(ImeEdit::Delete { backwards: true });
        // The field is empty already, so the value does not change.
        ui.model().replace_text(slot, "");
        frame(&mut ui, 2.);
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("", 0..0)));

        // A game that writes an ordinary field's current value back every frame keeps the history.
        let (mut ui, screen) = fixture(r#"{"text_input":{"id":"entry","bind":"hue"}}"#);
        let slot = ui.model().find("hue").unwrap();
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        let echo = |ui: &mut Ui, seconds| {
            let value = ui.edit_value().unwrap().0.to_owned();
            ui.model().replace_text(slot, &value);
            frame(ui, seconds);
        };
        echo(&mut ui, 3.);
        empty_it(&mut ui);
        echo(&mut ui, 4.);
        echo(&mut ui, 5.);
        ui.undo_edit(false);
        echo(&mut ui, 6.);
        assert_eq!(ui.edit_value(), Some(("secret", 0..6)));
    }

    #[test]
    fn password_writes_and_explicit_resets_forget_both_stacks() {
        for (masked, before_layout) in [(true, false), (true, true), (false, false), (false, true)]
        {
            let (mut ui, screen) = fixture(&format!(
                r#"{{"text_input":{{"id":"entry","bind":"hue","password":{masked}}}}}"#
            ));
            let slot = ui.model().find("hue").unwrap();
            ui.model().replace_text(slot, "secret");
            frame(&mut ui, 0.);
            ui.focus(ui.node(screen, "entry").unwrap());
            ui.edit(ImeEdit::SelectAll);
            ui.edit(ImeEdit::Delete { backwards: true });
            ui.edit(ImeEdit::Commit("new"));
            ui.undo_edit(false);
            assert_eq!(ui.edit_value(), Some(("", 0..0)));
            if masked {
                ui.model().replace_text(slot, "");
            } else {
                ui.model().reset_text(slot, "");
            }
            if before_layout {
                ui.undo_edit(false);
                assert_eq!(ui.edit_value(), Some(("", 0..0)));
            }
            frame(&mut ui, 1.);
            ui.undo_edit(false);
            assert_eq!(ui.edit_value(), Some(("", 0..0)));
            ui.undo_edit(true);
            assert_eq!(ui.edit_value(), Some(("", 0..0)));
        }
    }

    #[test]
    fn browser_deletion_remembers_the_original_caret() {
        let (mut ui, screen) = fixture(r#"{"text_input":{"id":"entry","bind":"hue"}}"#);
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        ui.edit(ImeEdit::Commit("a界b"));
        for caret in [4, 1] {
            let mut batch = BrowserBatch::default();
            ui.browser_input(&mut batch, "a界b", "a界b", (caret, caret), false);
            ui.browser_input(&mut batch, "a界b", "ab", (1, 1), true);
            assert_eq!(ui.edit_value(), Some(("ab", 1..1)));
            ui.undo_edit(false);
            assert_eq!(ui.edit_value(), Some(("a界b", caret..caret)));
        }
        // An actual selection still comes back.
        let mut batch = BrowserBatch::default();
        ui.browser_input(&mut batch, "a界b", "a界b", (1, 4), false);
        ui.browser_input(&mut batch, "a界b", "ab", (1, 1), true);
        ui.undo_edit(false);
        assert_eq!(ui.edit_value(), Some(("a界b", 1..4)));
    }

    #[test]
    fn browser_edits_preserve_the_unselected_suffix() {
        let (mut ui, screen) = fixture(r#"{"text_input":{"id":"entry","bind":"hue"}}"#);
        let slot = ui.model().find("hue").unwrap();
        let original = format!("{}ABCD", "界".repeat(340));
        ui.model().set_text(slot, &original);
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        ui.browser_input(
            &mut BrowserBatch::default(),
            &original,
            &format!("界{original}"),
            (3, 3),
            true,
        );
        assert!(ui.take_edit_rejected());
        assert_eq!(ui.edit_value(), Some((original.as_str(), 0..0)));
        ui.model().replace_text(slot, "a\r\n😀\nbc");
        frame(&mut ui, 1.);
        let mut batch = BrowserBatch::default();
        ui.browser_input(&mut batch, "a  😀 bc", "a  😀 bc", (8, 9), false);
        ui.edit(ImeEdit::Preedit("字", None));
        ui.browser_input(&mut batch, "a  😀 bc", "a  😀 字c", (11, 11), true);
        assert_eq!(ui.edit_value(), Some(("a\r\n😀\n字c", 11..11)));
        assert!(!ui.take_edit_rejected());
    }

    #[test]
    fn input_stays_single_line() {
        let mut ui = Ui::default();
        ui.set_scale_factor(2.);
        let doc = r#"{"screen":"hud","layer":"hud","root":{"text_input":{"text":"Latin عرب Latin عرب","style":{"size":[85,60],"wrap":true}}}}"#;
        let error = ui
            .load_screen(&DataPath::from_bytes(
                "wrapped.json",
                doc.as_bytes().to_vec(),
                0,
            ))
            .unwrap_err();
        assert!(error.to_string().contains("wrap"));

        let (mut ui, screen) = fixture(
            r#"{"text_input":{"id":"entry","bind":"hue","style":{"size":[85,60],"font_size":30,"line_height":1.5}}}"#,
        );
        ui.set_scale_factor(2.);
        let slot = ui.model().find("hue").unwrap();
        ui.model().set_text(slot, "Latin\nعرب Latin عرب");
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        ui.edit(ImeEdit::SelectAll);
        frame(&mut ui, 1.);
        let caret = ui.caret_rect().unwrap();
        assert_eq!(caret.size.y, 45. * ui.layout_scale());
        let highlight = ui
            .paint
            .instances
            .iter()
            .find(|quad| quad.colour() == [0.36, 0.45, 0.7, 0.65])
            .expect("selected text")
            .bounds();
        assert_eq!(highlight[1], caret.min.y);
        assert_eq!(highlight[3] - highlight[1], caret.size.y);
    }

    #[test]
    fn input_moves_by_unicode_words() {
        let (mut ui, screen) = fixture(r#"{"text_input":{"id":"entry","bind":"hue"}}"#);
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        ui.edit(ImeEdit::SelectAll);
        ui.edit(ImeEdit::Commit("café, κόσμος"));
        ui.edit(ImeEdit::MoveWord {
            backwards: true,
            extend: true,
        });
        assert_eq!(
            ui.edit_value().unwrap().1,
            "café, ".len().."café, κόσμος".len()
        );
        ui.edit(ImeEdit::MoveWord {
            backwards: true,
            extend: false,
        });
        ui.edit(ImeEdit::MoveWord {
            backwards: false,
            extend: false,
        });
        assert_eq!(ui.edit_value().unwrap().1, 5..5);
    }

    #[test]
    fn input_caret_follows_line_height() {
        let (mut ui, screen) = fixture(
            r#"{"text_input":{"id":"entry","bind":"hue","style":{"font_size":30,"line_height":1.5}}}"#,
        );
        frame(&mut ui, 0.);
        ui.focus(ui.node(screen, "entry").unwrap());
        frame(&mut ui, 1.);
        assert_eq!(ui.caret_rect().unwrap().size.y, 45.);
    }

    #[test]
    fn invalid_text_settings_name_file_and_field() {
        for (field, values) in [
            ("min_text_px", ["-1", "257", "1e100", r#""NaN""#]),
            ("line_height", ["0.49", "4.01", "1e100", "null"]),
        ] {
            for value in values {
                let style = format!(r#"{{"{field}":{value}}}"#);
                let mut ui = Ui::default();
                if field == "min_text_px" {
                    let error = ui
                        .screen_assets()
                        .load_theme(&DataPath::from_bytes(
                            "bad-theme.json",
                            style.clone().into_bytes(),
                            0,
                        ))
                        .unwrap_err()
                        .to_string();
                    assert!(
                        error.contains("bad-theme.json") && error.contains(field),
                        "{error}"
                    );
                }
                let doc = format!(
                    r#"{{"screen":"hud","layer":"hud","root":{{"text":{{"text":"Hi","style":{style}}}}}}}"#
                );
                let error = ui
                    .load_screen(&DataPath::from_bytes(
                        "bad-screen.json",
                        doc.into_bytes(),
                        0,
                    ))
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("bad-screen.json") && error.contains(field),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn ime_caret_follows_the_turn_of_a_letter_spaced_input() {
        let (mut ui, screen) = fixture(
            r#"{"text_input":{"id":"entry","bind":"hue","style":{"anchor":"top_left",
                "left":300,"top":300,"size":[220,60],"font_size":28,"letter_spacing":7}}}"#,
        );
        let value = ui.model().find("hue").unwrap();
        ui.model().set_text(value, "Wide");
        frame(&mut ui, 0.0);
        let entry = ui.node(screen, "entry").unwrap();
        ui.focus(entry);
        assert!(ui.edit(ImeEdit::Preedit("A", Some(1))));
        frame(&mut ui, 1.0);
        let pivot = rect(&ui, screen, "entry").min;
        let original = ui.caret_rect().unwrap();

        assert!(ui.set_rotation(entry, 90.0, Some(Vec2::ZERO)));
        frame(&mut ui, 2.0);
        let turned = ui.caret_rect().unwrap();
        let offset = original.min - pivot;
        let expected_min = pivot + Vec2::new(-offset.y - original.size.y, offset.x);
        assert!(turned.min.abs_diff_eq(expected_min, 0.01), "{turned:?}");
        assert!(
            turned
                .size
                .abs_diff_eq(Vec2::new(original.size.y, original.size.x), 0.01)
        );
    }

    #[test]
    fn feedback_inherits_theme_per_event() {
        let mut ui = Ui::default();
        ui.screen_assets().load_theme(&DataPath::from_bytes("theme.json", &br#"{"ui_sounds":{"open":{"sound":"start"},"close":{"sound":"end"},"error":{"sound":"fallback"}}}"#[..],0)).unwrap();
        let id=ui.load_screen(&DataPath::from_bytes("hud.json",&br#"{"screen":"hud","layer":"hud","sounds":{"error":{"sound":"blocked"}},"root":{"button":{"id":"tap","enabled":false,"style":{"size":[200,80]}}}}"#[..],0)).unwrap();
        ui.push(id);
        frame(&mut ui, 0.);
        ui.input(UiInput::Pointer(rect(&ui, id, "tap").min + Vec2::splat(2.)));
        ui.input(UiInput::Press);
        ui.pop(LayerName::Hud);
        let mut names = Vec::new();
        ui.drain_sounds(1., |name, _, _, _| names.push(name.to_owned()));
        assert_eq!(names, ["start", "blocked", "end"]);
    }
    #[test]
    fn replace_queues_close_once_before_open_even_during_an_exit() {
        for duration in [0, 1] {
            let (mut ui, old) = fixture(&format!(
                r#"{{"box":{{"sounds":{{"close":{{"sound":"end"}}}},"exit":{{"duration":{duration}}}}}}}"#
            ));
            let next = ui
                .load_screen(&DataPath::from_bytes(
                    "next.json",
                    &br#"{"screen":"next","layer":"hud","sounds":{"open":{"sound":"start"}},
                    "enter":{"duration":1},"root":{"box":{}}}"#[..],
                    0,
                ))
                .unwrap();
            ui.replace(next);
            assert_eq!(ui.transition_done(old), duration == 0);
            let mut names = Vec::new();
            ui.drain_sounds(0., |name, _, _, _| names.push(name.to_owned()));
            assert_eq!(names, ["end", "start"]);
            frame(&mut ui, 1.);
            assert!(ui.transition_done(old));
            ui.drain_sounds(1., |name, _, _, _| names.push(name.to_owned()));
            assert_eq!(names, ["end", "start"]);
        }
    }

    #[test]
    fn sound_edges_and_silent_default() {
        for declared in [false, true] {
            let sounds = if declared {
                r#""sounds":{"hover":{"sound":"over"},"press":{"sound":"click","volume":0.4,"pitch_jitter":0.1,"min_interval":0.5}},"#
            } else {
                ""
            };
            let (mut ui, screen) = fixture(&format!(
                r#"{{"button":{{{sounds}"id":"tap","style":{{"size":[200,80]}}}}}}"#
            ));
            frame(&mut ui, 0.);
            let point = rect(&ui, screen, "tap").min + Vec2::splat(5.);
            let mut played = Vec::new();
            for t in [0., 0.25, 0.5] {
                ui.input(UiInput::Pointer(point));
                ui.input(UiInput::Press);
                ui.input(UiInput::Release);
                ui.drain_sounds(t, |name, volume, pitch, _| {
                    if name == "click" {
                        assert_eq!(volume, 0.4);
                        assert!((0.9..=1.1).contains(&pitch));
                    }
                    played.push(name.to_owned());
                });
            }
            if declared {
                assert_eq!(played, ["over", "click", "click"]);
            } else {
                assert!(played.is_empty());
            }
        }
    }
    #[test]
    fn a_control_rotated_into_view_can_receive_focus() {
        let (mut ui, screen) = fixture(
            r#"{"text_input":{"id":"entry","bind":"hue","style":{"anchor":"top_left",
                "left":2600,"top":200,"size":[200,40],"rotate":180,"pivot":[0,0]}}}"#,
        );
        frame(&mut ui, 0.0);
        let entry = ui.node(screen, "entry").unwrap();
        assert_eq!(ui.hit(Vec2::new(2500.0, 180.0)), Some(entry));
        ui.focus(entry);
        assert_eq!(ui.editing_node(), Some(entry));
    }

    #[test]
    fn a_finger_between_frames_finds_the_field_its_press_will_edit() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"style":{"size":["100%","100%"]},"children":[
                {"text_input":{"id":"name","bind":"hue","style":{"anchor":"top_left","left":0,"top":0,"size":[200,40]}}},
                {"text_input":{"id":"pin","password":true,"style":{"anchor":"top_left","left":0,"top":100,"size":[200,40]}}},
                {"button":{"id":"clear","style":{"anchor":"top_left","left":160,"top":0,"size":[40,40]}}}]}}"#,
        );
        frame(&mut ui, 0.0);
        for (id, text) in [("name", "Ada\nLovelace"), ("pin", "42")] {
            ui.focus(ui.node(screen, id).unwrap());
            ui.edit(ImeEdit::Commit(text));
        }
        ui.end_editing();
        let mut targets = Vec::new();
        ui.touch_targets(&mut targets);
        for (point, field) in [
            (Vec2::new(20., 20.), Some(("name", false, "Ada Lovelace"))),
            (Vec2::new(20., 120.), Some(("pin", true, "42"))),
            (Vec2::new(180., 20.), None),
            (Vec2::new(20., 70.), None),
        ] {
            let field = field.map(|(id, password, text)| TouchField {
                node: ui.node(screen, id).unwrap(),
                password,
                text: text.to_owned(),
            });
            assert_eq!(
                TouchTarget::field_at(&targets, point),
                field.as_ref(),
                "{point}"
            );
            // The next frame's press agrees.
            ui.end_editing();
            ui.input(UiInput::Pointer(point));
            ui.input(UiInput::Press);
            ui.input(UiInput::Release);
            assert_eq!(ui.editing_node(), field.map(|field| field.node), "{point}");
        }

        let start = Vec2::new(20., 20.);
        for (by, dragged) in [(Vec2::new(6., -8.), false), (Vec2::new(0., -11.), true)] {
            assert_eq!(TouchTarget::dragged(start, start + by), dragged, "{by}");
        }

        ui.pop(LayerName::Hud);
        frame(&mut ui, 0.0);
        ui.touch_targets(&mut targets);
        assert!(targets.is_empty(), "no field, nothing to keep");
    }

    /// The quads painted inside the node `name`, in paint order.
    fn quads<'a>(ui: &'a Ui, screen: ScreenId, name: &str) -> Vec<&'a crate::draw::Instance> {
        let rect = rect(ui, screen, name);
        ui.paint
            .instances
            .iter()
            .filter(|quad| {
                let [left, top, right, bottom] = quad.bounds();
                left >= rect.min.x - 8.0
                    && top >= rect.min.y - 8.0
                    && right <= rect.max().x + 8.0
                    && bottom <= rect.max().y + 8.0
            })
            .collect()
    }

    /// The node's background quad: the one that covers it exactly.
    fn background<'a>(ui: &'a Ui, screen: ScreenId, name: &str) -> &'a crate::draw::Instance {
        let bounds = rect(ui, screen, name).bounds();
        ui.paint
            .instances
            .iter()
            .find(|quad| quad.bounds() == bounds && !quad.is_image())
            .expect("the node paints its background")
    }

    /// The registered image the node's skin quads sample, by the shade it was filled with.
    fn skins(ui: &Ui, screen: ScreenId, name: &str) -> Vec<(&'static str, f32)> {
        let mut seen: Vec<(&'static str, f32)> = Vec::new();
        for quad in quads(ui, screen, name).into_iter().filter(|q| q.is_image()) {
            let which = ["tile", "tile.hover", "tile.pressed"]
                .into_iter()
                .find(|image| {
                    let region = ui.images.region(image).expect("a registered image");
                    let [u, v, ..] = quad.uv();
                    u >= region[0] && u <= region[2] && v >= region[1] && v <= region[3]
                })
                .expect("a skin quad samples a registered image");
            if seen.last().is_none_or(|(last, _)| *last != which) {
                seen.push((which, quad.colour()[3]));
            }
        }
        seen
    }

    fn close(a: Rgba, b: Rgba) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
    }

    #[test]
    fn the_crowded_row_draws_an_ellipsis_and_wrapped_text_marks_its_last_visible_line() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
                {"box":{"style":{"size":[1600,100],"flex":"row","gap":4},"children":[
                    {"box":{"id":"left","style":{"size":[300,60]}}},
                    {"text":{"id":"middle","text":"WWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWWW",
                        "style":{"font_size":64,"shrink":1,"overflow":"ellipsis"}}},
                    {"box":{"id":"right","style":{"size":[300,60]}}}
                ]}},
                {"text":{"id":"clip","text":"WWWWWWWW","style":{"size":[89,64],"font_size":32,"overflow":"clip"}}},
                {"text":{"id":"wrapped","text":"WWWW WWWW WWWW WWWW","style":{
                    "size":[140,80],"font_size":32,"wrap":true,"overflow":"ellipsis"}}},
                {"text":{"id":"legacy","text":"WWWWWWWW","style":{"size":[89,64],"font_size":32}}},
                {"text":{"id":"marker","text":"…","style":{"font_size":64}}},
                {"text":{"id":"small_marker","text":"…","style":{"font_size":32}}}
            ]}}"#,
        );
        for scale in [1.0, 1.1] {
            ui.set_scale(scale);
            ui.compose([1280, 720], Mat4::IDENTITY);
            let middle = rect(&ui, screen, "middle");
            assert!(middle.max().x < rect(&ui, screen, "right").min.x);
            let glyphs = |name| {
                let node = rect(&ui, screen, name);
                ui.paint.instances.iter().filter(move |q| {
                    q.is_glyph() && q.bounds()[1] >= node.min.y && q.bounds()[1] < node.max().y
                })
            };
            // A subpixel offset can shift the rasterized glyph's width by one pixel.
            // The ellipsis has three low dots, distinct from the tall W glyphs.
            let last_glyph_size = |name| {
                let [left, top, right, bottom] = glyphs(name).next_back().unwrap().bounds();
                Vec2::new(right - left, bottom - top)
            };
            for (name, marker) in [("middle", "marker"), ("wrapped", "small_marker")] {
                let difference = (last_glyph_size(name) - last_glyph_size(marker)).abs();
                assert!(
                    difference.x <= 1.0 && difference.y == 0.0,
                    "{name}: {difference}"
                );
            }
            assert!(last_glyph_size("clip").y > last_glyph_size("small_marker").y);
            assert!(glyphs("clip").count() < glyphs("legacy").count());
            assert_eq!(glyphs("legacy").count(), 8);
        }
    }

    #[test]
    fn a_style_picks_a_registered_face_and_an_unknown_one_falls_back() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"text":{"id":"title", "text":"12:48 +50%", "style":{"font":"display", "font_size":40}}},
            {"text":{"id":"body", "text":"12:48 +50%", "style":{"font":"body", "font_size":40}}},
            {"text":{"id":"family", "text":"12:48 +50%", "style":{"font":"Noto Sans Arabic", "font_size":40}}},
            {"text":{"id":"missing", "text":"12:48 +50%", "style":{"font":"Cinzel", "font_size":40}}},
            {"text":{"id":"plain", "text":"12:48 +50%", "style":{"font_size":40}}},
            {"text":{"id":"mixed", "text":"سلام", "style":{"font":"display", "font_size":40}}}
        ]}}"#,
        );
        frame(&mut ui, 0.0);
        let width = |name: &str| rect(&ui, screen, name).size.x;
        // Two faces set the same figures to different widths.
        assert!((width("title") - width("body")).abs() > 4.0);
        // A role is the file it was registered with; the family name still works.
        assert_eq!(width("body"), width("family"));
        // A face nobody loaded, and no face at all, are the first font loaded.
        assert_eq!(width("missing"), width("title"));
        assert_eq!(width("plain"), width("title"));
        // The display face has no Arabic: the glyphs come from the font that does.
        assert!(width("mixed") > 20.0);
        assert!(quads(&ui, screen, "mixed").iter().any(|q| q.is_glyph()));

        // Repointing a role changes the text laid out with it.
        let before = width("title");
        ui.load_font_as("display", &font("NotoSansArabic.ttf"))
            .unwrap();
        frame(&mut ui, 0.1);
        assert_ne!(rect(&ui, screen, "title").size.x, before);
        assert!(ui.load_font_as("", &font("Inter-Regular.ttf")).is_err());
    }

    #[test]
    fn letter_spacing_reuses_digit_metrics_and_follows_the_class_font() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let screen = ui.load_screen(&DataPath::from_bytes(
            "spacing.json",
            &br#"{"screen":"hud","layer":"hud","size_classes":[{"name":"wide","min_width":3000}],
                "root":{"text":{"id":"score","text":"123","style":{"font_size":24},
                    "size_classes":{"wide":{"style":{"font_size":48}}}}}}"#[..],
            0,
        )).unwrap();
        ui.push(screen);
        ui.layout([2560, 1440]);
        let score = ui.node(screen, "score").unwrap();
        let styles = ui.fonts.len();
        let bytes = ui.text.cpu_font_bytes();
        for i in 1..=10_000 {
            assert!(ui.set_letter_spacing(score, i as f32 / 2500.));
            ui.layout([2560, 1440]);
        }
        assert_eq!(ui.fonts.len(), styles);
        assert_eq!(ui.text.cpu_font_bytes(), bytes);

        ui.compose([3200, 1440], Mat4::IDENTITY);
        let spaced = ui.text_metrics(score).unwrap();
        assert_eq!(spaced.font_size, 48.);
        assert!(ui.set_letter_spacing(score, 0.));
        ui.compose([3200, 1440], Mat4::IDENTITY);
        assert_eq!(
            spaced.measured.x,
            ui.text_metrics(score).unwrap().measured.x + 8.
        );
    }

    #[test]
    fn tabular_digits_keep_a_counter_the_same_width_in_running_text() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"text":{"id":"ones", "text":"Gold 1111 x", "style":{"font":"display", "font_size":40, "tabular":true}}},
            {"text":{"id":"eights", "text":"Gold 8888 x", "style":{"font":"display", "font_size":40, "tabular":true}}},
            {"text":{"id":"loose_ones", "text":"Gold 1111 x", "style":{"font":"display", "font_size":40}}},
            {"text":{"id":"loose_eights", "text":"Gold 8888 x", "style":{"font":"display", "font_size":40}}},
            {"text":{"id":"number", "text":"1111", "style":{"font":"display", "font_size":40}}},
            {"text":{"id":"number_eights", "text":"8888", "style":{"font":"display", "font_size":40}}}
        ]}}"#,
        );
        frame(&mut ui, 0.0);
        let width = |name: &str| rect(&ui, screen, name).size.x;
        assert_ne!(width("loose_ones"), width("loose_eights"));
        assert_eq!(width("ones"), width("eights"));
        // What follows the number stays where it was: the last letter does not move.
        let last = |name: &str| {
            let glyphs = quads(&ui, screen, name);
            let letter = glyphs.iter().rfind(|q| q.is_glyph()).unwrap();
            letter.bounds()[0] - rect(&ui, screen, name).min.x
        };
        assert_eq!(last("ones"), last("eights"));
        assert_ne!(last("loose_ones"), last("loose_eights"));
        // A string of digits alone was already fixed-advance.
        assert_eq!(width("number"), width("number_eights"));
    }

    #[test]
    fn a_gradient_fills_the_node_from_one_colour_to_the_other() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"box":{"id":"panel", "style":{"size":[300, 80], "radius":6,
                "gradient":{"from":[0.2, 0.1, 0.0, 1], "to":[0.0, 0.1, 0.4, 1], "angle":90}}}},
            {"box":{"id":"down", "style":{"size":[300, 80],
                "gradient":{"from":[255, 0, 0], "to":[0, 0, 255]}}}}
        ]}}"#,
        );
        frame(&mut ui, 0.0);
        let panel = background(&ui, screen, "panel");
        assert_eq!(panel.colour(), [0.2, 0.1, 0.0, 1.0]);
        let (to, angle) = panel.gradient().expect("a gradient quad");
        assert_eq!(to, [0.0, 0.1, 0.4, 1.0]);
        assert!((angle - 90.0).abs() < 0.01);
        let down = background(&ui, screen, "down");
        let (to, angle) = down.gradient().unwrap();
        assert_eq!(
            (down.colour(), to),
            ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0])
        );
        assert!((angle - 180.0).abs() < 0.01, "top to bottom by default");
    }

    #[test]
    fn soft_shadow_falls_off_beyond_hard_shadow() {
        let render = |softness| {
            let (mut ui,_) = fixture(&r#"{"text":{"text":"H","style":{"font_size":48,"text_shadow":{"colour":[0,0,0],"offset":[3,4],"softness":N}}}}"#.replace('N',softness));
            frame(&mut ui, 0.);
            let q = &ui.paint.instances[0];
            q.glyph_pixels(&ui.text.atlas_pixels().collect::<Vec<_>>())
        };
        let hard = render("0");
        let soft = render("6");
        let covered = |pixels: &[Vec<f32>]| pixels.iter().flatten().filter(|&&a| a > 0.).count();
        assert!(covered(&soft) > covered(&hard));
        let row = &soft[soft.len() / 2];
        let edge = row.iter().position(|&a| a > 0.).unwrap();
        assert!(row[edge] < row[edge + 1] && row[edge + 1] < row[edge + 2]);
    }

    #[test]
    fn glow_stops_at_equal_distances_from_both_edges() {
        let (mut ui, _) = fixture(
            r#"{"text":{"text":"H","style":{"font_size":48,"text_glow":{"colour":[1,0,0],"radius":5}}}}"#,
        );
        frame(&mut ui, 0.);
        let pages = ui.text.atlas_pixels().collect::<Vec<_>>();
        let glow = ui.paint.instances[0].glyph_pixels(&pages);
        let hard = ui.paint.instances[1].glyph_pixels(&pages);
        let row = &glow[glow.len() / 2];
        let ink = &hard[hard.len() / 2];
        let pad = (row.len() - ink.len()) / 2;
        let left = pad + ink.iter().position(|&a| a >= 0.5).unwrap();
        let right = pad + ink.iter().rposition(|&a| a >= 0.5).unwrap();
        for d in 1..=6 {
            assert_eq!(row[left - d], row[right + d]);
            assert_eq!(row[left - d] > 0., d <= 5);
        }
    }

    #[test]
    fn gradient_restarts_on_wrapped_ink_rows() {
        let (mut ui, _) = fixture(
            r#"{"text":{"text":"WW","style":{"size":[44,150],"font_size":40,"line_height":1.7,"wrap":true,"colour":[0.5,1,1,0.8],"text_gradient":{"top":[1,0,0],"bottom":[0,0,1,0.5]}}}}"#,
        );
        frame(&mut ui, 0.);
        let quads = &ui.paint.instances;
        assert_eq!(quads.len(), 2);
        assert!(quads[0].bounds()[3] < quads[1].bounds()[1]);
        for q in quads {
            let half = 0.5 / (q.bounds()[3] - q.bounds()[1]);
            for (y, expected) in [(half, [0.5, 0., 0., 0.8]), (1. - half, [0., 0., 1., 0.4])] {
                for (a, b) in q.ink_at(y).into_iter().zip(expected) {
                    assert!((a - b).abs() < 1e-5);
                }
            }
        }
    }

    #[test]
    fn text_layers_share_rotated_clip_mask_and_opacity() {
        let (mut ui, _) = fixture(
            r#"{"box":{"style":{"size":[200,200],"rotate":25,"opacity":0.5,"mask":"tile"},"children":[
            {"text":{"text":"H","style":{"size":[60,40],"overflow":"clip","font_size":48,
            "text_glow":{"colour":[1,0,0],"radius":5},"text_shadow":{"colour":[0,1,0],"softness":3},
            "text_outline":{"colour":[0,0,1]},"text_gradient":{"top":[1,1,1],"bottom":[1,0,1]}}}}]}}"#,
        );
        frame(&mut ui, 0.);
        let q = &ui.paint.instances;
        assert_eq!(q.len(), 11);
        assert_eq!(q[0].colour(), [1., 0., 0., 0.5]);
        assert_eq!(q[1].colour(), [0., 1., 0., 0.5]);
        assert_eq!(q[0].uv(), q[1].uv());
        for layer in q {
            layer.assert_same_text_space(&q[10]);
            assert_eq!(layer.colour()[3], 0.5);
        }
        q[10].ink_at(0.);
    }

    #[test]
    fn changing_text_reuses_fields_after_warmup() {
        let (mut ui, _) = fixture(
            r#"{"text_input":{"bind":"hue","style":{"size":[500,80],"font_size":48,
            "text_glow":{"colour":[1,0,0],"radius":16},"text_shadow":{"colour":[0,1,0],"softness":4},
            "text_gradient":{"top":[1,1,1],"bottom":[1,0,1]}}}}"#,
        );
        let slot = ui.model().find("hue").unwrap();
        let mut warm = 0;
        for n in 0..300 {
            ui.model().set_text(slot, &format!("{n:03}"));
            frame(&mut ui, n as f64);
            assert!(ui.paint.instances.iter().filter(|q| q.is_glyph()).count() >= 9);
            if n == 99 {
                warm = ui.text.cpu_atlas_bytes();
            }
            if n >= 100 {
                assert_eq!(ui.text.cpu_atlas_bytes(), warm);
            }
        }
    }

    #[test]
    fn invalid_text_looks_name_file_and_nested_field() {
        for (key, field) in [
            ("text_glow", "radius"),
            ("text_glow", "colour"),
            ("text_shadow", "softness"),
            ("text_gradient", "top"),
            ("text_gradient", "bottom"),
        ] {
            let channel = matches!(field, "colour" | "top" | "bottom");
            let above_limit = if channel { "256" } else { "16.01" };
            for bad in ["-1", "1e100", r#""NaN""#, "null", above_limit] {
                let mut style = serde_json::json!({"text_shadow":{"colour":[0,0,0]},"text_glow":{"colour":[1,1,1],"radius":5},"text_gradient":{"top":[1,1,1],"bottom":[0,0,0]}});
                let value: serde_json::Value = serde_json::from_str(bad).unwrap();
                style[key][field] = if channel {
                    serde_json::json!([1, 1, value])
                } else {
                    value
                };
                let doc = serde_json::json!({"screen":"hud","layer":"hud","root":{"text":{"text":"Hi","style":style}}});
                let error = Ui::default()
                    .load_screen(&DataPath::from_bytes(
                        "looks.json",
                        doc.to_string().into_bytes(),
                        0,
                    ))
                    .unwrap_err()
                    .to_string();
                assert!(
                    error.contains("looks.json") && error.contains(&format!("{key}.{field}")),
                    "{error}"
                );
            }
        }
    }

    #[cfg(feature = "dev")]
    #[test]
    fn glyph_report_uses_shaping_effects_cached_runs_and_actual_scale_changes() {
        let (mut ui, _) = fixture(
            r#"{"box":{"children":[
            {"text":{"text":"1","style":{"font":"display","font_size":40}}},
            {"text":{"text":"1","style":{"font":"display","font_size":40,"features":{"tnum":1},
              "text_glow":{"colour":[1,0,0],"radius":5},"text_outline":{"colour":[1,0,0]}}}},
            {"text":{"text":"ب","style":{"font":"body","font_size":40}}}
        ]}}"#,
        );
        frame(&mut ui, 0.);
        let report = ui.measure_glyph_pages(|ui| {
            frame(ui, 1.);
            frame(ui, 2.);
            ui.set_scale(1.5);
            frame(ui, 3.);
        });
        assert_eq!(report.pages, 1, "{report}");
        assert_eq!(report.oversized, 0);
        assert_eq!(report.fonts.len(), 4, "{report}");
        for size in [40, 60] {
            let mut tiles: Vec<_> = report
                .fonts
                .iter()
                .filter(|row| row.size == size)
                .map(|row| row.tiles)
                .collect();
            tiles.sort_unstable();
            assert_eq!(tiles, [1, 3], "{report}");
        }
        assert_eq!(ui.measure_glyph_pages(|_| {}).pages, 0);
    }

    #[test]
    fn outlined_text_looks_up_each_letter_once() {
        let (mut ui, _) = fixture(
            r#"{"text":{"text":"ABCDEFGHIJ","style":{"font_size":40,"text_outline":{"colour":[1,0,0]}}}}"#,
        );
        // Exclude font warming from the draw count.
        ui.layout([2560, 1440]);
        ui.text.tile_lookups = 0;
        frame(&mut ui, 0.);
        assert_eq!(ui.text.tile_lookups, 10);
        assert_eq!(ui.paint.instances.len(), 90);
    }

    #[test]
    fn legacy_text_bytes() {
        let (mut ui, _) = fixture(
            r#"{"text":{"text":"Hi","style":{"font_size":40,"text_shadow":{"colour":[0,0,0]},"text_outline":{"colour":[1,0,0]}}}}"#,
        );
        frame(&mut ui, 0.0);
        // FNV-1a over the release draw list and each complete CPU page at 9d44bfc.
        let hash = |bytes: &[u8]| {
            bytes.iter().fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
            })
        };
        let list = hash(bytemuck::cast_slice(&ui.paint.instances));
        let pages: Vec<_> = ui.text.atlas_pixels().map(hash).collect();
        assert_eq!(
            (list, pages),
            (
                8507896786886477641,
                vec![
                    7797944183531951407,
                    14695981039346656037,
                    14695981039346656037,
                    14695981039346656037
                ]
            )
        );
    }

    #[test]
    fn text_draws_its_outline_and_its_shadow_under_itself() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"text":{"id":"plain", "text":"Hi", "style":{"font_size":40, "colour":[1, 1, 1, 1]}}},
            {"text":{"id":"shadowed", "text":"Hi", "style":{"font_size":40, "colour":[1, 1, 1, 1],
                "text_shadow":{"colour":[0, 0, 0, 0.5], "offset":[3, 4]}}}},
            {"text":{"id":"outlined", "text":"Hi", "style":{"font_size":40, "colour":[1, 1, 1, 1],
                "text_outline":{"colour":[0.2, 0, 0, 1], "width":2}}}}
        ]}}"#,
        );
        frame(&mut ui, 0.0);
        let glyphs = |name: &str| -> Vec<(Rgba, [f32; 4])> {
            quads(&ui, screen, name)
                .into_iter()
                .filter(|q| q.is_glyph())
                .map(|q| (q.colour(), q.bounds()))
                .collect()
        };
        let white = [1.0; 4];
        assert_eq!(glyphs("plain").len(), 2);

        let shadowed = glyphs("shadowed");
        assert_eq!(shadowed.len(), 4);
        // The shadow first, so the text covers it; each glyph 3 right and 4 down.
        assert_eq!(
            [shadowed[0].0, shadowed[2].0],
            [[0.0, 0.0, 0.0, 0.5], white]
        );
        assert_eq!(shadowed[0].1[0] - shadowed[2].1[0], 3.0);
        assert_eq!(shadowed[0].1[1] - shadowed[2].1[1], 4.0);

        let outlined = glyphs("outlined");
        assert_eq!(outlined.len(), 2 * 9);
        let (ring, text) = outlined.split_at(16);
        assert!(
            ring.iter()
                .all(|(colour, _)| *colour == [0.2, 0.0, 0.0, 1.0])
        );
        assert!(text.iter().all(|(colour, _)| *colour == white));
        // Two pixels out on every side of the first letter.
        let reach = |edge: usize| {
            let steps = ring
                .iter()
                .step_by(2)
                .map(|(_, bounds)| bounds[edge] - text[0].1[edge]);
            steps.fold((f32::MAX, f32::MIN), |(low, high), d| {
                (low.min(d), high.max(d))
            })
        };
        assert_eq!((reach(0), reach(1)), ((-2.0, 2.0), (-2.0, 2.0)));
    }

    const TILE: &str = r#"{"box":{"children":[
        {"button":{"id":"build", "text":"Build", "state_bind":"on", "enabled":"can", "style":{
            "size":[200, 80], "slice":4, "image":"tile", "colour":[0.9, 0.9, 0.9, 1],
            "background":[0, 0, 0, 0],
            "states":{
                "hover":{"image":"tile.hover", "colour":[1, 1, 1, 1]},
                "pressed":{"image":"tile.pressed"},
                "selected":{"background":[0.8, 0.6, 0.2, 1], "border":[1, 0.9, 0.5, 1]},
                "disabled":{"tint":[0.4, 0.4, 0.4, 1], "colour":[0.5, 0.5, 0.5, 1]}}}}},
        {"button":{"id":"plain", "text":"Plain", "style":{
            "size":[200, 80], "background":[0.1, 0.1, 0.1, 1], "colour":[0.9, 0.9, 0.9, 1]}}}
    ]}}"#;

    #[test]
    fn invalid_image_and_text_styles_report_the_property() {
        for (kind, style, property) in [
            ("box", r#""tile":true,"slice":2"#, "nine-slice"),
            ("nine", r#""tile":true"#, "nine-slice"),
            ("image", r#""tile":true,"tile_scale":0"#, "tile_scale"),
            ("box", r#""blend":"unknown""#, "blend"),
            ("text", r#""letter_spacing":1e100"#, "letter_spacing"),
        ] {
            let doc = format!(
                r#"{{"screen":"hud","layer":"hud","root":{{"{kind}":{{"style":{{{style}}}}}}}}}"#
            );
            let error = Ui::default()
                .load_screen(&DataPath::from_bytes("hud.json", doc.into_bytes(), 0))
                .unwrap_err();
            assert!(error.to_string().contains(property), "{error}");
        }
    }

    #[test]
    fn hud_rejects_non_finite_fixed_box_dimensions() {
        for property in ["size", "min_size", "max_size"] {
            let doc = format!(
                r#"{{"screen":"hud","layer":"hud","root":{{"box":{{"style":{{"{property}":[1e100,20]}}}}}}}}"#
            );
            assert!(
                Ui::default()
                    .load_screen(&DataPath::from_bytes("hud.json", doc.into_bytes(), 0))
                    .is_err(),
                "{property} accepted an infinite pixel length"
            );
        }
    }

    #[test]
    fn sheet_frames_follow_screen_clock_and_keep_corners() {
        let (mut ui, screen) = fixture(
            r#"{"nine":{"id":"a","image":"tile","style":{"size":[80,40],"slice":2,"sheet":{"columns":2,"rows":2,"frames":3,"fps":2,"loop":true,"ping_pong":true}}}}"#,
        );
        let [u, v, r, b] = ui.images.region("tile").unwrap();
        for (step, cell) in [0, 1, 2, 1, 0, 1].into_iter().enumerate() {
            frame(&mut ui, 10.0 + step as f64 / 2.0);
            let q = quads(&ui, screen, "a");
            assert_eq!(q.len(), 9);
            assert_eq!(q[0].bounds()[2] - q[0].bounds()[0], 2.);
            assert_eq!(q[0].uv()[0], u + (cell % 2) as f32 * (r - u) / 2.);
            assert_eq!(q[0].uv()[1], v + (cell / 2) as f32 * (b - v) / 2.);
        }
        ui.push(screen);
        frame(&mut ui, 13.);
        assert_eq!(quads(&ui, screen, "a")[0].uv()[..2], [u, v]);
        let (mut ui, screen) = fixture(
            r#"{"image":{"id":"a","image":"tile","style":{"size":[80,40],"sheet":{"columns":2,"rows":1,"frames":2,"fps":2}}}}"#,
        );
        frame(&mut ui, 0.);
        let node = ui.node(screen, "a").unwrap();
        assert!(!ui.set_image_tile(node, Some(1.)));
        frame(&mut ui, 1.);
        assert_eq!(quads(&ui, screen, "a")[0].uv(), [(u + r) / 2., v, r, b]);
        assert!(!ui.is_animating(), "a sheet that played once has ended");
        let (mut ui, _) = fixture(
            r#"{"image":{"id":"a","image":"tile","style":{"size":[80,40],"sheet":{"columns":2,"rows":1,"frames":2,"fps":0.25,"loop":true}}}}"#,
        );
        frame(&mut ui, 0.);
        frame(&mut ui, 3.);
        assert!(ui.is_animating(), "a slow sheet runs between its steps");
        let (mut ui, screen) =
            fixture(r#"{"image":{"id":"a","image":"tile","style":{"size":[80,40]}}}"#);
        frame(&mut ui, 99.);
        assert_eq!(
            quads(&ui, screen, "a")[0].uv(),
            ui.images.region("tile").unwrap()
        );
    }

    #[test]
    fn a_button_swaps_its_nine_slice_and_colours_by_state() {
        let (mut ui, screen) = fixture(TILE);
        let can = ui.model().find("can").unwrap();
        let on = ui.model().find("on").unwrap();
        ui.model().set_bool(can, true);
        frame(&mut ui, 0.0);
        let text = |ui: &Ui| {
            let glyphs = quads(ui, screen, "build");
            glyphs.iter().find(|q| q.is_glyph()).unwrap().colour()
        };
        assert_eq!(skins(&ui, screen, "build"), [("tile", 1.0)]);
        assert_eq!(text(&ui), [0.9, 0.9, 0.9, 1.0]);
        // Nine quads: the corners keep their size and the middle stretches.
        let slices = quads(&ui, screen, "build");
        let slices: Vec<_> = slices.iter().filter(|q| q.is_image()).collect();
        assert_eq!(slices.len(), 9);
        assert_eq!(slices[0].bounds()[2] - slices[0].bounds()[0], 4.0);
        assert_eq!(slices[4].bounds()[2] - slices[4].bounds()[0], 192.0);

        let at = rect(&ui, screen, "build").center();
        ui.input(UiInput::Pointer(at));
        frame(&mut ui, 0.1);
        assert_eq!(skins(&ui, screen, "build"), [("tile.hover", 1.0)]);
        assert_eq!(text(&ui), [1.0; 4]);

        ui.input(UiInput::Press);
        frame(&mut ui, 0.2);
        assert_eq!(skins(&ui, screen, "build"), [("tile.pressed", 1.0)]);
        // Pressed gives no text colour of its own: the node's stays.
        assert_eq!(text(&ui), [0.9, 0.9, 0.9, 1.0]);
        ui.input(UiInput::Release);
        ui.input(UiInput::PointerLeft);

        // Selected keeps the base skin and takes its own fill and border.
        ui.model().set_bool(on, true);
        frame(&mut ui, 0.3);
        assert_eq!(skins(&ui, screen, "build"), [("tile", 1.0)]);
        assert_eq!(
            background(&ui, screen, "build").colour(),
            [0.8, 0.6, 0.2, 1.0]
        );
        // Hovering a selected tile is still a hover.
        ui.input(UiInput::Pointer(at));
        frame(&mut ui, 0.4);
        assert_eq!(skins(&ui, screen, "build"), [("tile.hover", 1.0)]);
        ui.input(UiInput::PointerLeft);

        // Disabled wins over the rest, tints the skin and is not dimmed on top.
        ui.model().set_bool(can, false);
        frame(&mut ui, 0.5);
        assert_eq!(skins(&ui, screen, "build"), [("tile", 1.0)]);
        let skin = quads(&ui, screen, "build");
        let skin = skin.iter().find(|q| q.is_image()).unwrap();
        assert_eq!(skin.colour(), [0.4, 0.4, 0.4, 1.0]);
        assert_eq!(text(&ui), [0.5, 0.5, 0.5, 1.0]);

        // A control with no states keeps the built-in shading under the pointer.
        let rest = background(&ui, screen, "plain").colour();
        ui.input(UiInput::Pointer(rect(&ui, screen, "plain").center()));
        frame(&mut ui, 0.6);
        let hovered = background(&ui, screen, "plain").colour();
        assert!(hovered[0] > rest[0], "{rest:?} then {hovered:?}");
    }

    #[test]
    fn a_picture_takes_its_style_tint_and_a_bound_colour() {
        let mut theme = ScreenAssets::default();
        theme
            .load_theme(&DataPath::from_bytes(
                "theme.json",
                &br#"{"colours":{"gold":[1.0, 0.8, 0.2, 1.0]}}"#[..],
                0,
            ))
            .unwrap();
        let (mut ui, _) = fixture(r#"{"box":{}}"#);
        *ui.screen_assets() = theme;
        let screen = ui
            .load_screen(&DataPath::from_bytes(
                "tint.json",
                &br#"{"screen":"tint", "layer":"menu", "root":{"box":{"children":[
                    {"image":{"id":"plain", "image":"tile", "style":{"size":[64, 64]}}},
                    {"icon":{"id":"tinted", "image":"tile", "style":{"size":[64, 64], "tint":[0.5, 1, 0.5, 0.8]}}},
                    {"nine":{"id":"bound", "image":"tile", "colour_bind":"hue", "style":{"size":[64, 64], "slice":4}}}
                ]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(screen);
        let hue = ui.model().find("hue").unwrap();
        ui.model().set_text(hue, "gold");
        frame(&mut ui, 0.0);
        let tint = |name: &str| {
            let picture = quads(&ui, screen, name);
            picture.iter().find(|q| q.is_image()).unwrap().colour()
        };
        assert_eq!(tint("plain"), [1.0; 4]);
        assert_eq!(tint("tinted"), [0.5, 1.0, 0.5, 0.8]);
        assert_eq!(tint("bound"), [1.0, 0.8, 0.2, 1.0]);
        assert_eq!(
            quads(&ui, screen, "bound")
                .iter()
                .filter(|q| q.is_image())
                .count(),
            9
        );
    }

    #[test]
    fn a_transition_blends_a_change_of_state_over_its_seconds_on_the_ui_clock() {
        let (mut ui, screen) = fixture(
            r#"{"box":{"children":[
            {"button":{"id":"go", "text":"Go", "style":{
                "size":[200, 80], "slice":4, "image":"tile",
                "background":[0, 0, 0, 1], "colour":[0, 0, 0, 1],
                "transition":{"seconds":0.2, "ease":"linear"},
                "states":{"hover":{"background":[1, 0.5, 0, 1], "colour":[1, 1, 1, 1],
                                   "image":"tile.hover"}}}}}
        ]}}"#,
        );
        frame(&mut ui, 10.0);
        let fill = |ui: &Ui| background(ui, screen, "go").colour();
        assert_eq!(
            fill(&ui),
            [0.0, 0.0, 0.0, 1.0],
            "no blend into the first look"
        );

        ui.input(UiInput::Pointer(rect(&ui, screen, "go").center()));
        // The frame the state changes on still shows the old look.
        frame(&mut ui, 10.0);
        assert_eq!(fill(&ui), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(skins(&ui, screen, "go"), [("tile", 1.0)]);
        frame(&mut ui, 10.05);
        assert!(close(fill(&ui), [0.25, 0.125, 0.0, 1.0]), "{:?}", fill(&ui));
        // The skins cross-fade: the old one going, the new one over it.
        let fading = skins(&ui, screen, "go");
        assert_eq!([fading[0].0, fading[1].0], ["tile", "tile.hover"]);
        assert!((fading[0].1 - 0.75).abs() < 1e-4 && (fading[1].1 - 0.25).abs() < 1e-4);

        // Leaving half way turns round from where the blend had got to.
        frame(&mut ui, 10.1);
        assert!(close(fill(&ui), [0.5, 0.25, 0.0, 1.0]));
        ui.input(UiInput::PointerLeft);
        frame(&mut ui, 10.1);
        assert!(close(fill(&ui), [0.5, 0.25, 0.0, 1.0]));
        frame(&mut ui, 10.2);
        assert!(close(fill(&ui), [0.25, 0.125, 0.0, 1.0]));
        frame(&mut ui, 10.3);
        assert_eq!(fill(&ui), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(skins(&ui, screen, "go"), [("tile", 1.0)]);

        // The same inputs at the same times paint the same frames.
        let replay = |times: &[f64]| {
            let (mut ui, screen) = fixture(
                r#"{"button":{"id":"go", "text":"Go", "style":{
                "size":[200, 80], "background":[0, 0, 0, 1],
                "transition":{"seconds":0.2, "ease":"ease_out"},
                "states":{"hover":{"background":[1, 0.5, 0, 1]}}}}}"#,
            );
            frame(&mut ui, 0.0);
            ui.input(UiInput::Pointer(rect(&ui, screen, "go").center()));
            times
                .iter()
                .map(|&now| {
                    frame(&mut ui, now);
                    background(&ui, screen, "go").colour()
                })
                .collect::<Vec<_>>()
        };
        let times = [0.0, 0.016, 0.05, 0.131, 0.2, 0.4];
        let first = replay(&times);
        assert_eq!(first, replay(&times));
        assert!(
            first[2][0] > 0.25,
            "ease-out is ahead of linear early: {first:?}"
        );
        assert_eq!(first[5], [1.0, 0.5, 0.0, 1.0]);

        // Reduced motion keeps the change, in a twentieth of a second at most.
        ui.set_reduce_motion(true);
        ui.input(UiInput::Pointer(rect(&ui, screen, "go").center()));
        frame(&mut ui, 11.0);
        frame(&mut ui, 11.05);
        assert_eq!(fill(&ui), [1.0, 0.5, 0.0, 1.0]);
    }

    #[test]
    fn the_ui_shader_is_valid_wgsl() {
        let source = include_str!("ui.wgsl");
        let module = naga::front::wgsl::parse_str(source)
            .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(source)));
    }
}

#[cfg(test)]
mod heap_tests {
    use super::*;

    fn font() -> DataPath {
        crate::test_font("Inter-Regular.ttf")
    }

    #[test]
    fn cpu_atlas_bytes_include_image_and_glyph_pages() {
        let mut ui = Ui::default();
        let empty = ui.cpu_atlas_bytes();
        ui.register_image("image", [1, 1], &[255; 4]).unwrap();
        let image = ui.cpu_atlas_bytes();
        assert!(image > empty + 4);
        ui.load_font(&font()).unwrap();
        ui.text.prepare_number_font("Inter");
        assert!(ui.cpu_atlas_bytes() > image);
    }

    #[test]
    fn cpu_font_bytes_grow_when_loading_a_font() {
        let mut ui = Ui::default();
        let empty = ui.cpu_font_bytes();
        let font = font();
        let size = font.read().unwrap().len();
        ui.load_font(&font).unwrap();
        assert!(ui.cpu_font_bytes() >= empty + size);
        let loaded = ui.cpu_font_bytes();
        ui.text.prepare_number_font("Inter");
        assert!(ui.cpu_font_bytes() > loaded);
    }
}

#[path = "accessibility.rs"]
pub mod accessibility;
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
pub type PanelDraft = std::sync::Arc<std::sync::Mutex<PanelText>>;
#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
#[derive(Default, Clone)]
pub struct PanelText {
    pub value: String,
    pub display: String,
    pub composing: bool,
}

#[cfg(all(test, feature = "dev", not(target_arch = "wasm32")))]
#[test]
fn panel_edits_use_native_composition_and_clusters() {
    let mut ui = Ui::default();
    let draft: PanelDraft = Default::default();
    let rect = Rect::new(Vec2::ONE, Vec2::splat(25.));
    ui.panel_edit(Some((draft.clone(), rect)));
    assert!(ui.caret_rect().is_some());
    ui.edit(ImeEdit::Preedit("中", Some(3)));
    assert_eq!(draft.lock().unwrap().display, "中|");
    ui.edit(ImeEdit::Commit("中文e\u{301}"));
    ui.edit(ImeEdit::Delete { backwards: true });
    assert_eq!(ui.edit_value().unwrap().0, "中文");
    ui.edit(ImeEdit::SelectAll);
    ui.edit(ImeEdit::Commit("ב"));
    assert_eq!(draft.lock().unwrap().value, "ב");
    ui.panel_edit(None);
    assert!(!ui.is_editing());
}

#[test]
fn mixed_selection_and_preedit_leave_a_visual_gap() {
    let mut text = Text::default();
    text.load_font_as(
        "display",
        &DataPath::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ),
    )
    .unwrap();
    text.load_font_as("body", &crate::test_font("NotoSansArabic.ttf"))
        .unwrap();
    let style = FontStyle {
        family: "display".into(),
        fallbacks: vec!["body".into()],
        size: 40,
        ..Default::default()
    };
    let mut run = Run::default();
    text.layout(0, &style, 1., None, "A عرب", &mut run);
    for edit in [
        Edit {
            value: "A عرب".into(),
            cursor: "A ع".len(),
            ..Default::default()
        },
        Edit {
            value: "رب".into(),
            preedit: "A ع".into(),
            ..Default::default()
        },
    ] {
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::splat(500.)),
            ..Default::default()
        };
        paint_edit(&mut paint, &run, &edit, Vec2::ZERO, 1., [1.; 4], false);
        assert_eq!(paint.instances.len(), 3, "two spans and caret");
        let first = paint.instances[0].bounds();
        let second = paint.instances[1].bounds();
        assert!(first[2] < second[0]);
        assert!((second[0] - run.caret("A ع".len())).abs() < 0.01);
        assert!((second[2] - run.caret("A ".len())).abs() < 0.01);
        let height = if edit.preedit.is_empty() {
            run.size.y
        } else {
            1.
        };
        assert_eq!(first[3] - first[1], height);
        assert_eq!(second[3] - second[1], height);
        if let Ok(path) = std::env::var("AMPER_SPAN_CAPTURE") {
            let mut svg = String::from(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="100"><rect width="320" height="100" fill="white"/>"#,
            );
            for instance in &paint.instances {
                let [x, y, r, b] = instance.bounds();
                write!(
                    svg,
                    r#"<rect x="{}" y="{}" width="{}" height="{}" fill="royalblue"/>"#,
                    x + 10.,
                    y + 10.,
                    r - x,
                    b - y
                )
                .unwrap();
            }
            svg.push_str("</svg>");
            std::fs::write(format!("{path}-{height}.svg"), svg).unwrap();
        }
    }
}
