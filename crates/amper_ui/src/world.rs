use crate::{
    Rgba, StyleId, TextRef,
    data::FontStyle,
    draw::{Brush, Paint, Rect, alpha, opaque},
    text::{Run, Text},
};
use amper_client_core::{IdMap, Observer, Rgb};
use arrayvec::{ArrayString, ArrayVec};
use glam::{Mat4, Vec2, Vec3};
use std::fmt::Write;

/// Calls reserved up front. A frame that submits more grows the buffers once, and they keep
/// that size, so a frame that submits no more than an earlier one allocates nothing.
const RESERVED_CALLS: usize = 1024;

/// A world label outline, measured in reference pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelOutline {
    /// Outline width in reference pixels.
    pub width: f32,
    /// Linear RGBA outline colour.
    pub colour: Rgba,
}

/// A world label shadow, with offset and softness in reference pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LabelShadow {
    /// Horizontal and vertical displacement in reference pixels.
    pub offset: [f32; 2],
    /// Linear RGBA shadow colour. Zero alpha hides the shadow.
    pub colour: Rgba,
    /// Softening radius in reference pixels, zero for a hard edge.
    pub softness: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
/// Optional label layers, both absent by default.
pub struct LabelEffects {
    /// Stroke drawn behind the glyphs.
    pub outline: Option<LabelOutline>,
    /// Shadow drawn behind the stroke.
    pub shadow: Option<LabelShadow>,
}

#[derive(Clone, Copy)]
pub(crate) enum TextEffect {
    Shadow(LabelShadow),
    Outline(LabelOutline),
}

impl LabelEffects {
    /// Paint behind the face, in compositing order.
    pub(crate) fn layers(self) -> impl Iterator<Item = TextEffect> + Clone {
        [
            self.shadow
                .filter(|shadow| shadow.colour[3] > 0.0)
                .map(TextEffect::Shadow),
            self.outline
                .filter(|outline| outline.width > 0.0 && outline.colour[3] > 0.0)
                .map(TextEffect::Outline),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn valid(self) -> bool {
        let colour = |rgba: Rgba| rgba.into_iter().all(|v| (0.0..=1.0).contains(&v));
        self.outline
            .is_none_or(|outline| (0.0..=4.0).contains(&outline.width) && colour(outline.colour))
            && self.shadow.is_none_or(|shadow| {
                (0.0..=4.0).contains(&shadow.softness)
                    && shadow.offset.into_iter().all(f32::is_finite)
                    && colour(shadow.colour)
            })
    }
}

/// One bar drawn over the 3D view: a primary fill from the left, a trail drawn under it that
/// shows past the fill, and a secondary layer drawn over the space the fill leaves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// Primary fraction, clamped to 0–1. NaN counts as zero for all three fractions.
    pub fill: f32,
    /// Trailing edge, clamped between the fill and 1.
    pub trail: f32,
    /// Additional fraction after the fill, capped at the unfilled width.
    pub overlay: f32,
    /// Opaque primary fill in linear RGB.
    pub color: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// World bar presentation. By default only scene occlusion is enabled.
pub struct BarOptions {
    /// Zero (default) or one draws no separators. The inner pixel width caps the count.
    /// Number of equal-value segments, including the last segment.
    pub segments: u16,
    /// Chooses the first free position instead of the asked one when true.
    pub avoid_overlap: bool,
    /// A current and maximum value drawn below the bar.
    pub current_max: Option<(u32, u32)>,
    /// Width and height in reference pixels. `None` draws [`DEFAULT_BAR_SIZE`].
    pub size: Option<[f32; 2]>,
    /// Hide fragments behind opaque scene geometry.
    pub occlude: bool,
}

impl Default for BarOptions {
    fn default() -> Self {
        Self {
            segments: 0,
            avoid_overlap: false,
            current_max: None,
            size: None,
            occlude: true,
        }
    }
}

/// The bar a [`BarOptions`] without a size draws, in reference pixels. The default is 172 by
/// 13, which suits a small overhead bar; games draw whatever size they need.
pub const DEFAULT_BAR_SIZE: Vec2 = Vec2::new(172.0, 13.0);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Number {
    pub value: i64,
    pub color: Rgb,
    pub scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberOptions {
    pub plus: bool,
    pub opacity: f32,
    /// Normalized age for the rise, pop and fade animation, when the kit owns motion.
    pub age: Option<f32>,
    /// Hide fragments behind opaque scene geometry. Defaults to false.
    pub occlude: bool,
}

impl Default for NumberOptions {
    fn default() -> Self {
        Self {
            plus: false,
            opacity: 1.0,
            age: None,
            occlude: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marker {
    pub style: StyleId,
    pub color: Rgb,
    pub size: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MarkerStyle {
    Pin,
    Ring,
    Diamond,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WorldUiCall {
    Bar(Vec3, Bar),
    Number(Vec3, Number),
    Label(Vec3, TextRef, StyleId),
    Marker(Vec3, Marker),
}

#[derive(Clone, Copy)]
enum Call {
    Plate(Vec3, Bar, TextRef, StyleId, f32),
    Label(Vec3, TextRef, StyleId, bool),
    Marker(Vec3, Marker, bool),
    Bar(Vec3, Bar, BarOptions),
    Number(Vec3, Number, NumberOptions),
}

struct ProjectedCall {
    order: usize,
    anchor: Vec2,
    depth: f32,
    bar_rect: Option<Rect>,
}

#[derive(Clone)]
pub(crate) struct LabelStyle {
    pub(crate) font: FontStyle,
    pub(crate) colour: Rgba,
    pub(crate) effects: LabelEffects,
}

struct LabelText {
    value: String,
    run: Run,
}

/// Font sizes of themed numbers grow by this factor.
const NUMBER_STEP: f32 = 1.25;

/// The scale a themed number is laid out at: its own, or the next larger of a few steps, so that
/// a game that scales numbers freely does not fill the atlas with a set of digits for each pixel
/// size. The quads shrink by the rest, to four fifths at most.
fn number_step(scale: f32) -> f32 {
    let steps = scale.ln() / NUMBER_STEP.ln();
    // A step itself stays on its step in spite of rounding.
    let step = NUMBER_STEP.powi((steps - 0.001).ceil() as i32);
    if step.is_finite() { step } else { scale }
}

/// The runs of the themed numbers on screen, so that a number is laid out once and not in every
/// frame. Equal numbers share one.
#[derive(Default)]
struct NumberRuns {
    /// By value, plus sign, font pixels and spacing, with the frame that last drew it.
    shown: IdMap<(i64, bool, u16, u32), (Run, u64)>,
    /// Buffers of numbers that are gone, never more than numbers are shown.
    spare: Vec<Run>,
    frame: u64,
}

impl NumberRuns {
    fn get(&mut self, value: i64, plus: bool, font: u16, spacing: f32) -> &mut Run {
        let spare = &mut self.spare;
        let (run, frame) = self
            .shown
            .entry((value, plus, font, spacing.to_bits()))
            .or_insert_with(|| (spare.pop().unwrap_or_default(), 0));
        *frame = self.frame;
        run.digits_only = true;
        run
    }

    /// Lets go of the numbers that this frame did not draw.
    fn end_frame(&mut self) {
        let (spare, current) = (&mut self.spare, self.frame);
        self.shown.retain(|_, (run, frame)| {
            let drawn = *frame == current;
            if !drawn {
                spare.push(std::mem::take(run));
            }
            drawn
        });
        spare.truncate(self.shown.len());
        self.frame = current.wrapping_add(1);
    }

    fn cpu_bytes(&self) -> usize {
        let shown = self.shown.values().map(|(run, _)| run);
        shown.chain(&self.spare).map(Run::cpu_bytes).sum()
    }
}

/// The world-space overlay pass: segmented bars, floating numbers and world markers drawn at
/// projected world positions, with optional occlusion behind scene geometry.
/// The built-in marker style, a pin, registered first so it is always `StyleId(0)`.
pub const DEFAULT_MARKER: &str = "pin";

pub struct WorldUi {
    pub observer: Observer<WorldUiCall>,
    pending: Vec<Call>,
    visible: Vec<Call>,
    projected: Vec<ProjectedCall>,
    hud_bounds: Vec<Rect>,
    #[cfg(test)]
    hud_tests: usize,
    plates: Vec<std::ops::Range<usize>>,
    strings: IdMap<String, LabelText>,
    markers: IdMap<String, MarkerStyle>,
    layout: BarLayout,
    run: Run,
    numbers: NumberRuns,
    label_styles: IdMap<String, (LabelStyle, usize)>,
    label_fonts: IdMap<FontStyle, ()>,
    number_style: StyleId,
    theme_number: Option<(LabelStyle, usize)>,
}

impl Default for WorldUi {
    fn default() -> Self {
        amper_client_core::heap_scope!(Ui);
        Self {
            observer: Observer::default(),
            pending: Vec::with_capacity(RESERVED_CALLS),
            visible: Vec::with_capacity(RESERVED_CALLS),
            hud_bounds: Vec::new(),
            #[cfg(test)]
            hud_tests: 0,
            plates: Vec::new(),
            projected: Vec::with_capacity(RESERVED_CALLS),
            strings: IdMap::new(),
            // One built-in style, `StyleId(0)`: a pin, named "pin". Games register more by name.
            markers: IdMap::from([(DEFAULT_MARKER.into(), MarkerStyle::Pin)]),
            layout: BarLayout::with_capacity(RESERVED_CALLS),
            run: Run::default(),
            numbers: NumberRuns::default(),
            label_styles: IdMap::new(),
            label_fonts: IdMap::new(),
            number_style: StyleId(0),
            theme_number: None,
        }
    }
}

impl WorldUi {
    pub(crate) fn cpu_font_bytes(&self) -> usize {
        self.run.cpu_bytes()
            + self.numbers.cpu_bytes()
            + self
                .strings
                .values()
                .map(|label| label.run.cpu_bytes())
                .sum::<usize>()
    }

    fn submit(&mut self, observed: WorldUiCall, call: Call) {
        self.observer.emit(observed);
        self.pending.push(call);
    }

    /// Submit a depth-tested health bar and name, fading over camera distances in world units.
    /// A screen UI intersection hides the whole plate. Invalid fade intervals submit nothing.
    pub fn nameplate(
        &mut self,
        at: Vec3,
        bar: &Bar,
        name: TextRef,
        style: StyleId,
        eye: Vec3,
        fade: std::ops::Range<f32>,
    ) {
        amper_client_core::heap_scope!(Ui);
        let distance = eye.distance(at);
        if !distance.is_finite()
            || !fade.end.is_finite()
            || !(0.0..fade.end).contains(&fade.start)
            || distance >= fade.end
        {
            return;
        }
        let opacity = ((fade.end - distance) / (fade.end - fade.start)).min(1.);
        self.submit(
            WorldUiCall::Bar(at, *bar),
            Call::Plate(at, *bar, name, style, opacity),
        );
    }

    /// Compact only the world prefix. Screen indices (including target switches) stay stable.
    pub(crate) fn exclude_hud(&mut self, paint: &mut Paint, end: u32) -> u32 {
        if self.plates.is_empty() || end as usize == paint.instances.len() {
            return end;
        }
        let (world, hud) = paint.instances.split_at_mut(end as usize);
        // One bit per cell. Include both endpoints and fold off-screen coordinates into
        // the edge cells so the grid can only add candidates, never discard a hit.
        let mut occupied = [0u32; 18];
        let scale = Vec2::new(32., 18.) / paint.clip.size.max(Vec2::ONE);
        let cells = |rect: Rect| {
            let min = rect.min * scale;
            let max = rect.max() * scale;
            let rows = (min.y as usize).min(17)..=(max.y as usize).min(17);
            let columns =
                (u32::MAX << (min.x as u32).min(31)) & (u32::MAX >> (31 - (max.x as u32).min(31)));
            (rows, columns)
        };
        self.hud_bounds.clear();
        self.hud_bounds.extend(hud.iter().map(|quad| {
            let bounds = quad.visible_bounds();
            let (rows, columns) = cells(bounds);
            for row in rows {
                occupied[row] |= columns;
            }
            bounds
        }));
        let mut read = 0;
        let mut write = 0;
        for plate in &self.plates {
            let Some(bounds) = world[plate.clone()]
                .iter()
                .map(crate::draw::Instance::visible_bounds)
                .reduce(|a, b| {
                    let min = a.min.min(b.min);
                    Rect::new(min, a.max().max(b.max()) - min)
                })
            else {
                continue;
            };
            let (mut rows, columns) = cells(bounds);
            if !rows.any(|row| occupied[row] & columns != 0) {
                continue;
            }
            if self.hud_bounds.iter().any(|&item| {
                #[cfg(test)]
                {
                    self.hud_tests += 1;
                }
                bounds.intersects(item)
            }) {
                world.copy_within(read..plate.start, write);
                write += plate.start - read;
                read = plate.end;
            }
        }
        world.copy_within(read.., write);
        (write + world.len() - read) as u32
    }

    /// Draw a depth-tested 172 × 13 reference-pixel bar at a world position.
    pub fn bar(&mut self, at: Vec3, bar: &Bar) {
        self.bar_with(at, bar, BarOptions::default());
    }

    /// Submit a bar at a world position with explicit size, placement and depth options.
    pub fn bar_with(&mut self, at: Vec3, bar: &Bar, options: BarOptions) {
        amper_client_core::heap_scope!(Ui);
        self.submit(WorldUiCall::Bar(at, *bar), Call::Bar(at, *bar, options));
    }

    pub fn number(&mut self, at: Vec3, number: &Number) {
        self.number_with(at, number, NumberOptions::default());
    }

    pub fn number_with(&mut self, at: Vec3, number: &Number, options: NumberOptions) {
        amper_client_core::heap_scope!(Ui);
        self.submit(
            WorldUiCall::Number(at, *number),
            Call::Number(at, *number, options),
        );
    }

    /// Register a label once, then update its value with `set_text` if necessary.
    pub fn register_text(&mut self, name: &str, text: &str) -> TextRef {
        amper_client_core::heap_scope!(Ui);
        if let Some((index, _, value)) = self.strings.get_full_mut(name) {
            value.value.clear();
            value.value.push_str(text);
            return TextRef(index as u32);
        }
        let mut value = String::with_capacity(text.len().max(128));
        value.push_str(text);
        TextRef(
            self.strings
                .insert_full(
                    name.to_owned(),
                    LabelText {
                        value,
                        run: Run::default(),
                    },
                )
                .0 as u32,
        )
    }

    pub fn set_text(&mut self, text: TextRef, value: &str) {
        amper_client_core::heap_scope!(Ui);
        if let Some((_, s)) = self.strings.get_index_mut(text.0 as usize) {
            s.value.clear();
            s.value.push_str(value);
        }
    }

    pub fn register_label_style(
        &mut self,
        name: &str,
        family: &str,
        size: u16,
        colour: Rgba,
    ) -> StyleId {
        amper_client_core::heap_scope!(Ui);
        self.insert_label_style(
            name.to_owned(),
            LabelStyle {
                font: FontStyle {
                    family: family.to_owned(),
                    size: size.max(22),
                    ..Default::default()
                },
                colour,
                effects: LabelEffects::default(),
            },
        )
    }

    pub(crate) fn insert_label_style(&mut self, name: String, style: LabelStyle) -> StyleId {
        // Layout caches key on a font index. Keep it stable across styles that
        // share a font, and change it when a reload replaces the font.
        let font = self.label_fonts.insert_full(style.font.clone(), ()).0 + 1;
        StyleId(self.label_styles.insert_full(name, (style, font)).0 as u32 + 1)
    }

    /// Look up a registered label style, including styles declared in a loaded HUD.
    pub fn label_style(&self, name: &str) -> Option<StyleId> {
        self.label_styles
            .get_index_of(name)
            .map(|i| StyleId(i as u32 + 1))
    }

    /// Set effects on a registered style. Width and softness must be in [0, 4].
    pub fn set_label_effects(&mut self, style: StyleId, effects: LabelEffects) -> bool {
        if !effects.valid() {
            return false;
        }
        let Some((_, (style, _))) = style
            .0
            .checked_sub(1)
            .and_then(|i| self.label_styles.get_index_mut(i as usize))
        else {
            return false;
        };
        style.effects = effects;
        true
    }

    pub(crate) fn set_theme_number(&mut self, style: Option<LabelStyle>) {
        self.theme_number = style.map(|style| {
            let index = self.label_fonts.insert_full(style.font.clone(), ()).0 + 1;
            (style, index)
        });
    }

    /// Use the font family of a registered label style for floating numbers,
    /// overriding the theme and retaining the per-call colour and default size.
    pub fn set_number_style(&mut self, style: StyleId) {
        self.number_style = style;
    }

    pub fn label(&mut self, at: Vec3, text: TextRef, style: StyleId) {
        self.label_with(at, text, style, true);
    }

    /// Submit a label with optional occlusion by opaque scene geometry.
    pub fn label_with(&mut self, at: Vec3, text: TextRef, style: StyleId, occlude: bool) {
        amper_client_core::heap_scope!(Ui);
        self.submit(
            WorldUiCall::Label(at, text, style),
            Call::Label(at, text, style, occlude),
        );
    }

    pub fn register_marker_style(&mut self, name: &str, style: MarkerStyle) -> StyleId {
        amper_client_core::heap_scope!(Ui);
        StyleId(self.markers.insert_full(name.into(), style).0 as u32)
    }

    /// The style registered under `name`. `"pin"` (the built-in `DEFAULT_MARKER`, always
    /// `StyleId(0)`) is also found by its old name `"ping"`.
    pub fn marker_style(&self, name: &str) -> Option<StyleId> {
        let name = if name == "ping" { DEFAULT_MARKER } else { name };
        self.markers.get_index_of(name).map(|i| StyleId(i as u32))
    }

    pub fn marker(&mut self, at: Vec3, marker: &Marker) {
        self.marker_with(at, marker, false);
    }

    /// Submit a marker with optional occlusion by opaque scene geometry.
    pub fn marker_with(&mut self, at: Vec3, marker: &Marker, occlude: bool) {
        amper_client_core::heap_scope!(Ui);
        self.submit(
            WorldUiCall::Marker(at, *marker),
            Call::Marker(at, *marker, occlude),
        );
    }

    /// Drops what was submitted for this frame. The client calls it in a frame that does not
    /// update the UI, so that nothing piles up until the next one that does.
    pub fn discard_immediate(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn advance(&mut self) {
        std::mem::swap(&mut self.pending, &mut self.visible);
        self.pending.clear();
    }

    pub(crate) fn draw(
        &mut self,
        camera: Mat4,
        viewport: Vec2,
        scale: f32,
        reduce_motion: bool,
        text: &mut Text,
        paint: &mut Paint,
    ) {
        self.layout.clear();
        self.projected.clear();
        self.plates.clear();
        for (order, &call) in self.visible.iter().enumerate() {
            let at = match call {
                Call::Plate(at, ..)
                | Call::Bar(at, ..)
                | Call::Number(at, ..)
                | Call::Label(at, ..)
                | Call::Marker(at, ..) => at,
            };
            let Some((anchor, depth)) = project_depth(camera, viewport, at) else {
                continue;
            };
            if matches!(call, Call::Plate(..)) && !paint.clip.contains(anchor) {
                continue;
            }
            let bar_rect = if let Call::Bar(_, _, options) = call {
                let Some(rect) = place_bar(&mut self.layout, anchor, options, scale, paint.clip)
                else {
                    continue;
                };
                Some(rect)
            } else {
                None
            };
            self.projected.push(ProjectedCall {
                order,
                anchor,
                depth,
                bar_rect,
            });
        }
        // Resolve collisions in submission order before sorting for compositing.
        self.projected.sort_unstable_by(|a, b| {
            b.depth
                .total_cmp(&a.depth)
                .then_with(|| a.order.cmp(&b.order))
        });
        for &ProjectedCall {
            order,
            anchor,
            depth,
            bar_rect,
        } in &self.projected
        {
            let start = paint.instances.len();
            match self.visible[order] {
                Call::Bar(_, bar, options) => {
                    paint.world_depth = options.occlude.then_some(depth);
                    let rect = bar_rect.expect("projected bar has a rectangle");
                    draw_bar(paint, rect, bar, options.segments);
                    if let Some((current, max)) = options.current_max {
                        let mut value = ArrayString::<32>::new();
                        let _ = write!(value, "{current} / {max}");
                        draw_label(
                            text,
                            &mut self.run,
                            &value,
                            &FontStyle::default(),
                            0,
                            scale,
                            Vec2::new(rect.center().x, rect.max().y),
                            [1.0; 4],
                            LabelEffects::default(),
                            paint,
                        );
                    }
                }
                Call::Number(_, number, options) => {
                    paint.world_depth = options.occlude.then_some(depth);
                    let age = options.age.unwrap_or_default().clamp(0.0, 1.0);
                    let motion = if reduce_motion { 0.0 } else { 1.0 };
                    let pop = 1.0
                        + motion
                            * 0.3
                            * (1.0 - age * 5.0).max(0.0)
                            * f32::from(options.age.is_some());
                    let rise = age * motion * 66.0 * scale;
                    let opacity = options.opacity * ((1.0 - age) * 2.5).min(1.0);
                    let mut value = ArrayString::<24>::new();
                    if options.plus && number.value >= 0 {
                        let _ = value.try_push('+');
                    }
                    let _ = write!(value, "{}", number.value);
                    if self.number_style.0 == 0
                        && let Some((style, index)) = &self.theme_number
                    {
                        let wanted = scale * number.scale;
                        if wanted > 0. {
                            let step = scale * number_step(number.scale);
                            let font = text.font_pixels(&style.font, step);
                            let shrink =
                                f32::from(text.font_pixels(&style.font, wanted)) / f32::from(font);
                            // Spacing and effects shrink with the quads, even at the minimum size.
                            let gap = f32::from_bits(style.font.spacing_bits);
                            let mut layout_scale = wanted / shrink;
                            let mut spacing = gap * layout_scale;
                            if !layout_scale.is_finite() || !spacing.is_finite() {
                                // The combined scale or the gap can overflow even though the
                                // font has already reached its pixel limit.
                                layout_scale = f32::from(font) / f32::from(style.font.size);
                                spacing = gap * layout_scale;
                                if !spacing.is_finite() {
                                    spacing = 0.;
                                }
                            }
                            // The pop scales the quads too, so that a number has one font size.
                            let pop = pop * shrink;
                            let run = self.numbers.get(number.value, options.plus, font, spacing);
                            text.layout_pixels(
                                usize::MAX - index,
                                &style.font,
                                (font, spacing),
                                None,
                                &value,
                                run,
                            );
                            let origin = anchor
                                - Vec2::new(run.size.x * 0.5 * pop, rise + run.baseline() * pop);
                            text.draw_label_effects(
                                run,
                                origin.round(),
                                layout_scale,
                                pop,
                                alpha(style.colour, opacity),
                                style.effects,
                                paint,
                            );
                        }
                        continue;
                    }
                    let family = self
                        .number_style
                        .0
                        .checked_sub(1)
                        .and_then(|index| self.label_styles.get_index(index as usize))
                        .map_or("", |(_, (style, _))| style.font.family.as_str());
                    text.prepare_number_font(family);
                    text.number(
                        &value,
                        anchor - Vec2::Y * rise,
                        42.0 * scale * number.scale * pop,
                        alpha(opaque(number.color), opacity),
                        paint,
                    );
                }
                Call::Label(_, id, style, _) | Call::Plate(_, _, id, style, _) => {
                    let anchor = match self.visible[order] {
                        Call::Plate(_, bar, ..) => {
                            paint.world_depth = Some(depth);
                            let size = DEFAULT_BAR_SIZE * scale;
                            let rect = Rect::new(anchor - Vec2::X * size.x * 0.5, size).snapped();
                            draw_bar(paint, rect, bar, 0);
                            Vec2::new(rect.center().x, rect.max().y)
                        }
                        Call::Label(_, _, _, occlude) => {
                            paint.world_depth = occlude.then_some(depth);
                            anchor
                        }
                        _ => unreachable!(),
                    };
                    if let Some((_, label)) = self.strings.get_index_mut(id.0 as usize) {
                        let fallback = FontStyle::default();
                        let (font, font_index, colour, effects) = style
                            .0
                            .checked_sub(1)
                            .and_then(|i| self.label_styles.get_index(i as usize))
                            .map_or(
                                (&fallback, 0, [1.0; 4], LabelEffects::default()),
                                |(_, (style, font_index))| {
                                    (&style.font, *font_index, style.colour, style.effects)
                                },
                            );
                        draw_label(
                            text,
                            &mut label.run,
                            &label.value,
                            font,
                            font_index,
                            scale,
                            anchor,
                            colour,
                            effects,
                            paint,
                        );
                    }
                }
                Call::Marker(_, marker, occlude) => {
                    paint.world_depth = occlude.then_some(depth);
                    let style = self
                        .markers
                        .get_index(marker.style.0 as usize)
                        .map_or(MarkerStyle::Pin, |(_, style)| *style);
                    draw_marker(
                        paint,
                        anchor,
                        26.0 * scale * marker.size,
                        marker.color,
                        style,
                    );
                }
            }
            if let Call::Plate(_, _, _, _, opacity) = self.visible[order] {
                for quad in &mut paint.instances[start..] {
                    quad.fade_plate(opacity);
                }
                self.plates.push(start..paint.instances.len());
            }
        }
        paint.world_depth = None;
        self.numbers.end_frame();
    }
}

fn place_bar(
    bars: &mut BarLayout,
    anchor: Vec2,
    options: BarOptions,
    scale: f32,
    clip: Rect,
) -> Option<Rect> {
    let size = options
        .size
        .map_or(DEFAULT_BAR_SIZE, |size| Vec2::from(size).max(Vec2::ONE));
    let rect = Rect::new(
        (anchor - Vec2::new(size.x * 0.5, 0.0) * scale).round(),
        size * scale,
    )
    .snapped();
    if !options.avoid_overlap {
        return Some(rect);
    }
    let label_offset = if options.current_max.is_some() {
        28.0 * scale
    } else {
        0.0
    };
    let bounds = Rect::new(rect.min, rect.size + Vec2::Y * label_offset);
    let separation = bounds.size.y + 4.0 * scale;
    let candidates = [0.0, -1.0, -2.0, 1.0, -3.0].map(|y| Vec2::Y * (y * separation));
    let slot = bars.place(bounds, &candidates, clip)?;
    Some(Rect::new(slot.min, rect.size))
}

#[allow(clippy::too_many_arguments)]
fn draw_label(
    text: &mut Text,
    run: &mut Run,
    value: &str,
    font: &FontStyle,
    style: usize,
    scale: f32,
    anchor: Vec2,
    colour: Rgba,
    effects: LabelEffects,
    paint: &mut Paint,
) {
    text.layout(usize::MAX - style, font, scale, None, value, run);
    let origin = (anchor - Vec2::X * run.size.x * 0.5).round();
    text.draw_label_effects(run, origin, scale, 1.0, colour, effects, paint);
}

pub fn project(matrix: Mat4, viewport: Vec2, world: Vec3) -> Option<Vec2> {
    project_depth(matrix, viewport, world).map(|(pixel, _)| pixel)
}

fn project_depth(matrix: Mat4, viewport: Vec2, world: Vec3) -> Option<(Vec2, f32)> {
    let clip = matrix * world.extend(1.0);
    if !clip.is_finite() || clip.w <= 0.0 || clip.z < 0.0 || clip.z > clip.w {
        return None;
    }
    let ndc = clip.truncate() / clip.w;
    let pixel = (ndc.truncate() * Vec2::new(0.5, -0.5) + Vec2::splat(0.5)) * viewport;
    Some((pixel, ndc.z))
}

/// Bar placement helper: picks the first free position for a bar. Submit candidates in
/// priority order. Its storage grows past `capacity` when more bars are placed between two
/// `clear` calls, and keeps that size.
pub struct BarLayout {
    placed: Vec<Rect>,
}

impl BarLayout {
    pub fn with_capacity(capacity: usize) -> Self {
        amper_client_core::heap_scope!(Ui);
        Self {
            placed: Vec::with_capacity(capacity),
        }
    }

    pub fn clear(&mut self) {
        self.placed.clear();
    }

    pub fn place(&mut self, desired: Rect, offsets: &[Vec2], bounds: Rect) -> Option<Rect> {
        let free = offsets
            .iter()
            .map(|&offset| Rect::new(desired.min + offset, desired.size))
            .find(|slot| {
                slot.min.cmpge(bounds.min).all()
                    && slot.max().cmple(bounds.max()).all()
                    && !self.placed.iter().any(|placed| placed.intersects(*slot))
            })?;
        self.placed.push(free);
        Some(free)
    }
}

fn draw_bar(paint: &mut Paint, rect: Rect, bar: Bar, segments: u16) {
    paint.add(rect, [0.07, 0.06, 0.09, 0.96], Brush::SOLID);
    let rect = Rect::new(rect.min + 1.0, rect.size - 2.0);
    let fraction = |value: f32| {
        if value.is_nan() {
            0.0
        } else {
            value.clamp(0.0, 1.0)
        }
    };
    let fill = fraction(bar.fill);
    let trail = fraction(bar.trail).max(fill);
    let overlay = fraction(bar.overlay).min(1.0 - fill);
    for (start, fraction, colour) in [
        (0.0, trail, [0.89, 0.37, 0.24, 1.0]),
        (0.0, fill, opaque(bar.color)),
        (fill, overlay, [0.71, 0.88, 1.0, 0.90]),
    ] {
        paint.add(
            Rect::new(
                rect.min + Vec2::X * rect.size.x * start,
                Vec2::new(rect.size.x * fraction, rect.size.y),
            ),
            colour,
            Brush::SOLID,
        );
    }
    let segments = segments.min(rect.size.x.max(0.0) as u16);
    for i in 1..segments {
        let x = (rect.size.x * f32::from(i) / f32::from(segments)).round();
        paint.add(
            Rect::new(rect.min + Vec2::X * x, Vec2::new(1.0, rect.size.y)),
            [0.04, 0.03, 0.06, 0.80],
            Brush::SOLID,
        );
    }
}

fn draw_marker(paint: &mut Paint, at: Vec2, size: f32, colour: Rgb, style: MarkerStyle) {
    let min = at - Vec2::splat(size * 0.5);
    let bounds = Rect::new(min, Vec2::splat(size));
    match style {
        MarkerStyle::Pin | MarkerStyle::Ring => {
            paint.add(
                bounds,
                [0.08, 0.06, 0.10, 0.7],
                Brush::Solid {
                    radius: size,
                    border: opaque(colour),
                    width: (size * 0.13).max(1.0),
                },
            );
            if style == MarkerStyle::Pin {
                paint.add(
                    Rect::new(at - Vec2::splat(size * 0.12), Vec2::splat(size * 0.24)),
                    opaque(colour),
                    Brush::Solid {
                        radius: size,
                        border: [0.0; 4],
                        width: 0.0,
                    },
                );
                paint.add(
                    Rect::new(
                        Vec2::new(at.x - size * 0.06, bounds.max().y),
                        Vec2::new(size * 0.12, size * 0.4),
                    ),
                    opaque(colour),
                    Brush::SOLID,
                );
            }
        }
        MarkerStyle::Diamond => {
            let rows: ArrayVec<_, 7> = (0..7)
                .map(|row: i32| (row, 7 - (row - 3).abs() * 2))
                .collect();
            for (row, columns) in rows {
                let step = size / 7.0;
                let width = columns as f32 * step;
                paint.add(
                    Rect::new(
                        Vec2::new(at.x - width * 0.5, min.y + row as f32 * step),
                        Vec2::new(width, step),
                    ),
                    opaque(colour),
                    Brush::SOLID,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::{Instance, Rotation};

    // Compare the compacted world prefix and the untouched screen suffix byte for byte.
    fn compare_hud_scan(world: &mut WorldUi, paint: &mut Paint, end: usize) -> (usize, usize) {
        let (prefix, hud) = paint.instances.split_at(end);
        let screen = hud.to_vec();
        let bounds: Vec<_> = hud.iter().map(Instance::visible_bounds).collect();
        let mut expected = Vec::new();
        let mut tests = 0;
        let mut read = 0;
        for plate in &world.plates {
            let Some(rect) = prefix[plate.clone()]
                .iter()
                .map(Instance::visible_bounds)
                .reduce(|a, b| {
                    let min = a.min.min(b.min);
                    Rect::new(min, a.max().max(b.max()) - min)
                })
            else {
                continue;
            };
            if bounds.iter().any(|&item| {
                tests += 1;
                rect.intersects(item)
            }) {
                expected.extend_from_slice(&prefix[read..plate.start]);
                read = plate.end;
            }
        }
        expected.extend_from_slice(&prefix[read..]);
        world.hud_tests = 0;
        let kept = world.exclude_hud(paint, end as u32) as usize;
        let bytes = bytemuck::cast_slice::<Instance, u8>;
        assert_eq!(bytes(&paint.instances[..kept]), bytes(&expected));
        assert_eq!(bytes(&paint.instances[end..]), bytes(&screen));
        assert!(world.hud_tests <= tests);
        (world.hud_tests, tests)
    }

    #[test]
    fn hud_grid_matches_a_full_scan_across_clips_rotations_and_screen_edges() {
        let mut world = WorldUi::default();
        let mut paint = Paint::default();
        let mut seed = 17u32;
        let mut random = |limit: u32| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) % limit) as f32
        };
        let rounded = Brush::Solid {
            radius: 6.,
            border: [0.; 4],
            width: 0.,
        };
        for frame in 0..64 {
            paint.clear();
            world.plates.clear();
            let viewport = Rect::new(Vec2::ZERO, Vec2::new(1024., 576.));
            let extended = Rect::new(Vec2::splat(-128.), viewport.size + 256.);
            paint.clip = extended;
            paint.rotation = Rotation::IDENTITY;
            for i in 0..100 {
                // Straddle, touch and miss cell boundaries, including outside the viewport.
                let at = if frame < 4 {
                    Vec2::new((i % 36) as f32 * 32. - 64., (i / 36) as f32 * 288.)
                } else {
                    Vec2::new(random(1200), random(760)) - 96.
                };
                let start = paint.instances.len();
                paint.add(Rect::new(at, Vec2::splat(16.)), [1.; 4], Brush::SOLID);
                if i % 3 == 0 {
                    paint.add(Rect::new(at + 20., Vec2::splat(8.)), [1.; 4], rounded);
                }
                if i % 7 != 0 {
                    world.plates.push(start..paint.instances.len());
                }
            }
            let end = paint.instances.len();
            if frame < 4 {
                let offset = [0., 16., 15.999, 16.001][frame];
                for i in 0..36 {
                    let at = Vec2::new(i as f32 * 32. - 64. + offset, 0.);
                    paint.add(Rect::new(at, Vec2::splat(12.)), [1.; 4], rounded);
                }
            } else {
                for _ in 0..128 {
                    let at = Vec2::new(random(1200), random(760)) - 96.;
                    let rect = Rect::new(at, Vec2::new(random(120), random(80)) + 1.);
                    paint.rotation = Rotation::IDENTITY.about(random(360), rect.center());
                    paint.clip = if random(2) == 0. { extended } else { viewport };
                    paint.clip_text(Rect::new(at + 4., rect.size * 0.7));
                    paint.add(rect, [1.; 4], rounded);
                }
            }
            paint.clip = viewport;
            compare_hud_scan(&mut world, &mut paint, end);
        }
    }

    #[test]
    fn hud_grid_skips_all_exact_tests_for_plates_in_clear_cells() {
        let mut world = WorldUi::default();
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, Vec2::new(1920., 1080.)),
            ..Paint::default()
        };
        for i in 0..200 {
            let at = Vec2::new((i % 10) as f32 * 180., 200. + (i / 10) as f32 * 30.);
            paint.add(Rect::new(at, DEFAULT_BAR_SIZE), [1.; 4], Brush::SOLID);
            world.plates.push(i..i + 1);
        }
        for i in 0..2500 {
            let at = Vec2::new((i % 250) as f32 * 7., (i / 250) as f32 * 8.);
            paint.add(Rect::new(at, Vec2::splat(8.)), [1.; 4], Brush::SOLID);
        }
        assert_eq!(compare_hud_scan(&mut world, &mut paint, 200), (0, 500_000));
    }

    /// The quads one bar at the middle of a 1000 px viewport draws.
    fn bar_quads(options: BarOptions, scale: f32) -> Vec<[f32; 4]> {
        let mut world = WorldUi::default();
        let mut text = Text::default();
        let viewport = Vec2::splat(1000.0);
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, viewport),
            ..Paint::default()
        };
        let bar = Bar {
            fill: 1.0,
            trail: 1.0,
            overlay: 0.0,
            color: [0.2, 0.9, 0.4],
        };
        world.bar_with(Vec3::new(0.0, 0.0, 0.5), &bar, options);
        world.advance();
        world.draw(
            Mat4::IDENTITY,
            viewport,
            scale,
            false,
            &mut text,
            &mut paint,
        );
        paint.instances.iter().map(|quad| quad.bounds()).collect()
    }

    #[test]
    fn a_bar_takes_its_size_from_the_caller_and_defaults_to_the_default_bar_size() {
        let standard = bar_quads(BarOptions::default(), 1.0);
        assert_eq!(standard[0], [414.0, 500.0, 586.0, 513.0]);

        let small = BarOptions {
            size: Some([60.0, 6.0]),
            ..BarOptions::default()
        };
        let sized = bar_quads(small, 1.0);
        assert_eq!(sized[0], [470.0, 500.0, 530.0, 506.0]);
        // The same quads in the same order: only their rectangles differ.
        assert_eq!(sized.len(), standard.len());
        // The size is in reference pixels, so the UI scale applies to it.
        assert_eq!(bar_quads(small, 2.0)[0], [440.0, 500.0, 560.0, 512.0]);
    }

    #[test]
    fn world_bars_paint_far_to_near_and_place_bars_in_submission_order() {
        const NEAR: Rgba = [1.0, 0.0, 0.0, 1.0];
        const FAR: Rgba = [0.0, 1.0, 0.0, 1.0];
        let viewport = Vec2::splat(1000.0);
        let mut world = WorldUi::default();
        let mut text = Text::default();
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, viewport),
            ..Paint::default()
        };

        for avoid_overlap in [false, true] {
            for (depth, colour) in [(0.25, NEAR), (0.75, FAR)] {
                world.bar_with(
                    Vec3::new(0.0, 0.0, depth),
                    &Bar {
                        fill: 1.0,
                        trail: 1.0,
                        overlay: 0.0,
                        color: [colour[0], colour[1], colour[2]],
                    },
                    BarOptions {
                        avoid_overlap,
                        ..BarOptions::default()
                    },
                );
            }
            world.advance();
            paint.clear();
            world.draw(Mat4::IDENTITY, viewport, 1.0, false, &mut text, &mut paint);
            let fills: Vec<_> = paint
                .instances
                .iter()
                .filter(|quad| [NEAR, FAR].contains(&quad.colour()))
                .map(|quad| (quad.colour(), quad.bounds()[1]))
                .collect();
            assert_eq!(
                fills,
                [
                    (FAR, if avoid_overlap { 484.0 } else { 501.0 }),
                    (NEAR, 501.0)
                ]
            );
        }
    }

    #[test]
    fn a_frame_draws_every_bar_past_the_reserved_calls_and_grows_only_once() {
        // 48 by 48 bars, 80 px apart in a 4000 px viewport: none overlaps another.
        const SIDE: usize = 48;
        const { assert!(SIDE * SIDE > 2 * RESERVED_CALLS) };
        let mut world = WorldUi::default();
        let mut text = Text::default();
        let viewport = Vec2::splat(4000.0);
        let bar = Bar {
            fill: 1.0,
            trail: 1.0,
            overlay: 0.0,
            color: [0.2, 0.9, 0.4],
        };
        let mut frame = |world: &mut WorldUi, options: BarOptions| {
            let mut paint = Paint {
                clip: Rect::new(Vec2::ZERO, viewport),
                ..Paint::default()
            };
            for i in 0..SIDE * SIDE {
                let cell = Vec2::new((i % SIDE) as f32, (i / SIDE) as f32);
                let at = (cell + 1.0) / (SIDE + 1) as f32 * 2.0 - 1.0;
                world.bar_with(at.extend(0.5), &bar, options);
            }
            world.advance();
            world.draw(Mat4::IDENTITY, viewport, 1.0, false, &mut text, &mut paint);
            paint.instances.len()
        };
        let one = bar_quads(BarOptions::default(), 1.0).len();
        let small = BarOptions {
            size: Some([40.0, 6.0]),
            ..BarOptions::default()
        };
        assert_eq!(frame(&mut world, small), SIDE * SIDE * one);
        // A bar that avoids overlap is placed, not dropped, past the reserve too.
        let placed = BarOptions {
            avoid_overlap: true,
            ..small
        };
        assert_eq!(frame(&mut world, placed), SIDE * SIDE * one);

        // Both call buffers and the placed bars have now held a full frame.
        let reserved = |world: &WorldUi| {
            [
                world.pending.capacity(),
                world.visible.capacity(),
                world.layout.placed.capacity(),
            ]
        };
        let grown = reserved(&world);
        assert_eq!(frame(&mut world, placed), SIDE * SIDE * one);
        assert_eq!(reserved(&world), grown);
    }

    fn themed(features: serde_json::Value) -> (WorldUi, Text) {
        let mut text = Text::default();
        text.load_font_as("display", &crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let mut world = WorldUi::default();
        world.set_theme_number(Some(LabelStyle {
            font: FontStyle {
                family: "display".into(),
                size: 48,
                features: crate::data::font_features(Some(&features)).unwrap(),
                ..Default::default()
            },
            colour: [1.0; 4],
            effects: LabelEffects {
                outline: Some(LabelOutline {
                    width: 2.0,
                    colour: [0.0, 0.0, 0.0, 1.0],
                }),
                shadow: None,
            },
        }));
        (world, text)
    }

    /// The quads of one frame with `numbers`, each a value, a depth and an age.
    fn number_quads(
        world: &mut WorldUi,
        text: &mut Text,
        numbers: &[(i64, f32, Option<f32>)],
    ) -> Vec<Rect> {
        scaled_quads(world, text, numbers, 1.0)
    }

    fn scaled_quads(
        world: &mut WorldUi,
        text: &mut Text,
        numbers: &[(i64, f32, Option<f32>)],
        scale: f32,
    ) -> Vec<Rect> {
        scaled_quads_at(world, text, numbers, scale, 1.)
    }

    fn scaled_quads_at(
        world: &mut WorldUi,
        text: &mut Text,
        numbers: &[(i64, f32, Option<f32>)],
        scale: f32,
        ui_scale: f32,
    ) -> Vec<Rect> {
        let viewport = Vec2::splat(1000.0);
        let mut paint = Paint {
            clip: Rect::new(Vec2::ZERO, viewport),
            ..Paint::default()
        };
        for &(value, depth, age) in numbers {
            let number = Number {
                value,
                color: [1.0; 3],
                scale,
            };
            let options = NumberOptions {
                age,
                ..Default::default()
            };
            world.number_with(Vec3::new(0.0, 0.0, depth), &number, options);
        }
        world.advance();
        text.begin();
        world.draw(Mat4::IDENTITY, viewport, ui_scale, false, text, &mut paint);
        let bounds = paint.instances.iter().map(|quad| quad.bounds());
        bounds
            .map(|[x, y, right, bottom]| {
                Rect::new(Vec2::new(x, y), Vec2::new(right - x, bottom - y))
            })
            .collect()
    }

    #[test]
    fn a_popping_number_grows_smoothly_from_the_tiles_of_its_digits() {
        let (mut world, mut text) = themed(serde_json::json!({}));
        let rest = number_quads(&mut world, &mut text, &[(10, 0.5, None)]);
        assert_eq!(rest.len(), 4, "an outline and a face for each digit");
        let tiles = text.cached_tiles();
        assert!(tiles <= 4, "{tiles} tiles for two digits");
        let anchor = Vec2::splat(500.0);
        for step in 0..=15 {
            let age = step as f32 / 60.0;
            let pop = 1.0 + 0.3 * (1.0 - age * 5.0).max(0.0);
            let quads = number_quads(&mut world, &mut text, &[(10, 0.5, Some(age))]);
            assert_eq!(quads.len(), rest.len());
            for (quad, rest) in quads.iter().zip(&rest) {
                assert!((quad.size - rest.size * pop).abs().max_element() < 0.01);
                // Whole pixels place the number, so each frame is within one of the exact place.
                let exact = anchor + (rest.min - anchor) * pop - Vec2::Y * age * 66.0;
                assert!(
                    (quad.min - exact).abs().max_element() < 1.2,
                    "step {step}: {} instead of {exact}",
                    quad.min
                );
            }
        }
        assert_eq!(text.cached_tiles(), tiles);
    }

    #[test]
    fn number_spacing_follows_the_requested_scale_at_the_minimum_font_size() {
        let (mut world, mut text) = themed(serde_json::json!({}));
        let font = &mut world.theme_number.as_mut().unwrap().0.font;
        font.size = 22;
        font.min_text_px_bits = 40.0f32.to_bits();
        font.spacing_bits = 8.0f32.to_bits();
        let mut width = |scale| {
            let quads = scaled_quads(&mut world, &mut text, &[(1_111_111_111, 0.5, None)], scale);
            assert_eq!(quads.len(), 20);
            world.numbers.shown.values().next().unwrap().0.size.x
        };
        let start = width(1.);
        assert!((width(1.001) - start).abs() <= 1.);
        // Same font step, but each of the nine gaps has grown by one pixel.
        assert_eq!(width(1.125) - start, 9.);
    }

    #[test]
    fn resized_numbers_without_effects_only_draw_the_face() {
        let (mut world, mut text) = themed(serde_json::json!({}));
        world.theme_number.as_mut().unwrap().0.effects = LabelEffects::default();
        let number = [(1, 0.5, None)];
        let rest = scaled_quads(&mut world, &mut text, &number, 1.);
        assert_eq!(rest.len(), 1);
        assert_eq!(text.cached_tiles(), 1);
        let resized = scaled_quads(&mut world, &mut text, &number, 1.001);
        assert_eq!(resized.len(), 1);
        assert_eq!(
            text.cached_tiles(),
            2,
            "one face per size and no extra field"
        );
        let step = scaled_quads(&mut world, &mut text, &number, 1.25);
        assert_eq!(step.len(), 1);
        assert!((resized[0].size - step[0].size * 0.8).abs().max_element() < 0.001);
    }

    #[test]
    fn numbers_at_any_scale_share_the_digits_of_a_few_sizes() {
        let (mut world, mut text) = themed(serde_json::json!({}));
        let number = [(10, 0.5, None)];
        // From one digit's outline to the next, free of the margin round each field.
        let mut advance = |scale| {
            let quads = scaled_quads(&mut world, &mut text, &number, scale);
            assert_eq!(quads.len(), 4, "an outline and a face for each digit");
            quads[1].min.x - quads[0].min.x
        };
        let one = advance(1.0);
        for step in 1..=50 {
            let scale = 1.0 + step as f32 / 50.0;
            let ratio = advance(scale) / (one * scale);
            assert!((ratio - 1.0).abs() < 0.12, "scale {scale}: {ratio}");
        }
        // Five sizes with a face and a field for each of the two digits.
        let tiles = text.cached_tiles();
        assert!(tiles <= 20, "{tiles} tiles");
    }

    #[test]
    fn the_largest_finite_number_scale_still_draws_at_the_font_limit() {
        assert_eq!(number_step(f32::MAX), f32::MAX);
        let (mut world, mut text) = themed(serde_json::json!({}));
        world.theme_number.as_mut().unwrap().0.effects = LabelEffects::default();
        let number = [(8, 0.5, None)];
        let clamped = scaled_quads(&mut world, &mut text, &number, 16.);
        assert_eq!(clamped.len(), 1);
        assert_eq!(
            scaled_quads(&mut world, &mut text, &number, f32::MAX),
            clamped
        );
    }

    #[test]
    fn numbers_keep_their_clamped_size_when_ui_scale_or_spacing_overflows() {
        let (mut world, mut text) = themed(serde_json::json!({}));
        world.theme_number.as_mut().unwrap().0.effects = LabelEffects::default();
        let number = [(88, 0.5, None)];
        let ui_scale = 2.;
        let limit = 512. / 48. / ui_scale;
        // The combined scale, the spacing alone, or even the clamped spacing can overflow.
        for (scale, gap, expected) in [
            (f32::MAX, 0f32, 0f32),
            (f32::MAX / 2., 8., 8.),
            (f32::MAX, f32::MAX, 0.),
        ] {
            world.theme_number.as_mut().unwrap().0.font.spacing_bits = expected.to_bits();
            let clamped = scaled_quads_at(&mut world, &mut text, &number, limit, ui_scale);
            assert_eq!(clamped.len(), 2);
            world.theme_number.as_mut().unwrap().0.font.spacing_bits = gap.to_bits();
            assert_eq!(
                scaled_quads_at(&mut world, &mut text, &number, scale, ui_scale),
                clamped
            );
        }
    }

    #[test]
    fn a_number_is_laid_out_at_most_a_quarter_larger_than_shown() {
        for scale in [0.8, 1.0, 1.25, 1.5625] {
            assert!((number_step(scale) / scale - 1.0).abs() < 1e-5, "{scale}");
        }
        for i in 1..1000 {
            let scale = i as f32 / 100.0;
            let shrink = scale / number_step(scale);
            assert!((0.7999..1.001).contains(&shrink), "{scale}: {shrink}");
        }
    }

    #[test]
    fn numbers_with_features_are_laid_out_once_and_let_go() {
        let (mut world, mut text) = themed(serde_json::json!({"tnum": 1}));
        let both = [(12, 0.25, Some(0.0)), (345, 0.75, Some(0.5))];
        number_quads(&mut world, &mut text, &both);
        assert_eq!(text.laid_out, 2);
        for frame in 1..10 {
            // They age, and pass each other in depth.
            let age = frame as f32 / 60.0;
            let depth = 0.25 + 0.06 * frame as f32;
            let both = [(12, depth, Some(age)), (345, 1.0 - depth, Some(0.5 + age))];
            number_quads(&mut world, &mut text, &both);
        }
        assert_eq!(text.laid_out, 2);
        let kept = |world: &WorldUi| [world.numbers.shown.len(), world.numbers.spare.len()];
        number_quads(&mut world, &mut text, &both[..1]);
        assert_eq!(kept(&world), [1, 1]);
        number_quads(&mut world, &mut text, &[]);
        assert_eq!(kept(&world), [0, 0]);
    }
}
