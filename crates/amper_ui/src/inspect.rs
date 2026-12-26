//! The UI inspector (`dev`): it picks the node under the pointer, outlines it as it is drawn
//! and lists what it is made of in a panel. It paints through the UI's own paint list and
//! costs nothing while it is off.

use super::{Instance, Placed, Screen, Ui};
use crate::{
    Model, NodeRef, Rect, Rgba, UiInput,
    data::{Binding, Flag, FontStyle, Node, WidgetKind},
    draw::{Brush, Rotation, alpha},
    model::Value,
    text::Run,
};
use glam::Vec2;
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};
use taffy::prelude::*;
use taffy::style::{ExpandedDimension, ExpandedLengthPercentage, ExpandedLengthPercentageAuto};

/// Type size of the inspector panel and the reload notice, in logical pixels.
pub(super) const OVERLAY_TEXT: u16 = 16;
const HOVERED: Rgba = [0.2, 0.85, 1.0, 1.0];
const PINNED: Rgba = [1.0, 0.6, 0.1, 1.0];
const CLIP: Rgba = [0.95, 0.3, 0.9, 1.0];
const PANEL: Rgba = [0.05, 0.06, 0.08, 0.94];
const PANEL_EDGE: Rgba = [0.35, 0.4, 0.5, 1.0];
const PANEL_TEXT: Rgba = [0.92, 0.94, 0.97, 1.0];
/// Space around the panel text and between the panel and the window edge, in logical pixels.
const PANEL_PAD: f32 = 10.0;

pub(in crate::tree) struct Inspector {
    #[cfg(not(target_arch = "wasm32"))]
    draft: Option<(&'static str, super::Edit)>,
    #[cfg(not(target_arch = "wasm32"))]
    status: String,
    font: usize,
    pointer: Option<Vec2>,
    hover: Option<NodeRef>,
    pinned: Option<NodeRef>,
    text: String,
    run: Run,
    /// The ancestor each panel line selects when clicked, by line.
    lines: Vec<Option<NodeRef>>,
    panel: Rect,
    text_at: Vec2,
    line_height: f32,
    /// The working directory when the inspector turned on: files are shown relative to it.
    cwd: Option<PathBuf>,
}

impl Inspector {
    /// The ancestor a press on the panel selects.
    fn line_at(&self, point: Vec2) -> Option<NodeRef> {
        if self.line_height <= 0.0 || point.y < self.text_at.y {
            return None;
        }
        let line = ((point.y - self.text_at.y) / self.line_height) as usize;
        self.lines.get(line).copied().flatten()
    }
}

/// What the inspector shows for one node, as of the last layout.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeInfo {
    /// Handle of the inspected node in the live tree.
    pub node: NodeRef,
    /// The node's `id`; empty when it has none.
    pub name: String,
    /// The widget as a screen file spells it: `box`, `button`, `text_input`.
    pub kind: &'static str,
    /// The name of the screen the node is in.
    pub screen: String,
    /// The size class the screen wears for this window ([`Ui::size_class`]).
    pub size_class: Option<String>,
    /// The file the node is written in: its screen's, or its fragment's (its path, or the
    /// name given with bytes). From [`Ui::node_origin`], as are `pointer` and `via`.
    pub file: String,
    /// A JSON pointer to the node in that file, such as `/root/box/children/2`. Every pass of
    /// a `for` block shares its template's pointer.
    pub pointer: String,
    /// The `for` indices and fragment instances the node was stamped through, outermost
    /// first, such as `row=1 > cell`; empty for a node written directly in its screen.
    pub via: String,
    /// The list row the node is drawn for, when it is part of an item template.
    pub row: Option<usize>,
    /// Physical pixels, before rotation.
    pub rect: Rect,
    /// Clockwise degrees the node is drawn turned by, its ancestors' turns included.
    pub rotation: f32,
    /// What the node is clipped to, in physical pixels: the window, or its scroll containers.
    pub clip: Rect,
    /// The image whose alpha clips the node: its own mask or the nearest ancestor's.
    pub mask: Option<String>,
    /// Its opacity after its ancestors' and its tweens'.
    pub opacity: f32,
    /// Style values after theme tokens are resolved, by style key.
    pub style: Vec<(&'static str, String)>,
    /// Bound properties: the property, the slot or row field it reads, and its value now.
    pub binds: Vec<(&'static str, String, String)>,
    /// Actions the node emits: the event and the action's name.
    pub actions: Vec<(&'static str, String)>,
    /// Its ancestors, nearest first.
    pub parents: Vec<NodeRef>,
}

impl Ui {
    /// Submit before compose. The paint list consumes this frame once.
    pub fn dev_overlay(&mut self, overlay: crate::DevOverlay) {
        self.dev_overlay_scaled(overlay, 1.);
    }
    /// Draw a logical-pixel overlay at the scale used for its input coordinates.
    pub fn dev_overlay_scaled(&mut self, overlay: crate::DevOverlay, scale: f32) {
        self.overlay = Some((Box::new(overlay), scale));
    }
    fn paint_overlay(&mut self) {
        let Some((frame, scale)) = self.overlay.take() else {
            return;
        };
        self.paint.clip = self.viewport_rect();
        if let Some(window) = frame.scene_window {
            let lo = window.min * scale;
            let hi = lo + window.size * scale;
            let end = self.viewport_rect().size;
            let ink = [0.032, 0.041, 0.057, 1.];
            for (a, b) in [
                (glam::Vec2::ZERO, glam::Vec2::new(lo.x, end.y)),
                (glam::Vec2::new(hi.x, 0.), end),
                (glam::Vec2::new(lo.x, 0.), glam::Vec2::new(hi.x, lo.y)),
                (glam::Vec2::new(lo.x, hi.y), glam::Vec2::new(hi.x, end.y)),
            ] {
                if b.cmpgt(a).all() {
                    self.paint.add(
                        Rect::new(a, b - a),
                        ink,
                        Brush::Solid {
                            radius: 0.,
                            border: ink,
                            width: 0.,
                        },
                    );
                }
            }
        }
        for (a, b, width, color) in frame.lines {
            let (a, b, width) = (a * scale, b * scale, width * scale);
            let d = b - a;
            self.paint.rotation = Rotation::IDENTITY.about(d.to_angle().to_degrees(), a);
            self.paint.add(
                Rect::new(
                    a - Vec2::splat(width / 2.),
                    Vec2::new(d.length() + width, width),
                ),
                color,
                Brush::Solid {
                    radius: width / 2.,
                    border: color,
                    width: 0.,
                },
            );
        }
        self.paint.rotation = Rotation::IDENTITY;
        for panel in frame.panels {
            let panel = Rect::new(panel.min * scale, panel.size * scale);
            self.paint.add(
                panel,
                PANEL,
                Brush::Solid {
                    radius: 6.,
                    border: PANEL_EDGE,
                    width: 1.,
                },
            );
        }
        for q in frame.widget_quads {
            self.paint.add(
                Rect::new(q.at, q.size),
                crate::draw::opaque(q.color),
                Brush::SOLID,
            );
        }
        for (rect, key) in frame.images {
            let rect = Rect::new(rect.min * scale, rect.size * scale);
            self.images
                .draw(&key, rect, Default::default(), [1.; 4], &mut self.paint);
        }
        let index = self.overlay_font();
        let font = self.fonts.get_index(index).unwrap().0;
        let mut run = Run::default();
        for (at, text, color, width) in frame.fitted_values {
            self.text.layout(index, font, scale, None, &text, &mut run);
            let ratio = (width * scale / run.size.x.max(1.)).min(1.);
            let at = at * scale + glam::Vec2::Y * (run.size.y * (1. - ratio) * 0.5);
            self.text
                .draw(&mut run, at.round(), ratio, color, &mut self.paint);
        }
        if !frame.code.is_empty() {
            self.text.prepare_code_font();
            let style = FontStyle {
                family: "DejaVu Sans Mono".into(),
                size: 16,
                ..Default::default()
            };
            let code_index = self.fonts.insert_full(style, ()).0;
            let code_font = self.fonts.get_index(code_index).unwrap().0;
            for (at, text, color) in frame.code {
                for (offset, c) in code_cells(&text) {
                    self.text
                        .layout(code_index, code_font, scale, None, c, &mut run);
                    self.text.draw(
                        &mut run,
                        ((at + glam::Vec2::X * offset) * scale).round(),
                        1.,
                        color,
                        &mut self.paint,
                    );
                }
            }
        }
        let font = self.fonts.get_index(index).unwrap().0;
        for (at, text, color) in frame.labels {
            self.text.layout(index, font, scale, None, &text, &mut run);
            self.text
                .draw(&mut run, (at * scale).round(), 1., color, &mut self.paint);
        }
    }
}
impl Ui {
    /// Turns the UI inspector on or off.
    ///
    /// While it is on, the node under the pointer is outlined as drawn and a panel lists its
    /// id, widget, screen and file, rect, rotation, clip, mask, resolved style, binds and
    /// actions, and its parents. The inspector takes the pointer: pointer moves pick a node
    /// instead of hovering controls, and a press pins the picked node (a press on the pinned
    /// node or on nothing lets it go, a press on a parent's line in the panel pins that
    /// parent). Every press and release is the UI's: [`Ui::input`] reports them consumed and
    /// [`Ui::pointer_captured`] and [`Ui::captures_pointer`] are true, so no click reaches the
    /// game. Pointer moves are reported as they would be with the inspector off, so a game
    /// that reads them as "the pointer is over the UI" sees no change. Wheel scrolling, keys
    /// and pads reach the UI as before. Off, it costs nothing.
    pub fn set_inspector(&mut self, on: bool) {
        amper_client_core::heap_scope!(Ui);
        if on == self.inspector.is_some() {
            return;
        }
        if !on {
            self.inspector = None;
            return;
        }
        // The UI's own hover and press would otherwise stay as they were when it turned on.
        self.hover = None;
        self.pressed = None;
        self.scroll_drag = None;
        self.pointer_captured = false;
        self.inspector = Some(Box::new(Inspector {
            #[cfg(not(target_arch = "wasm32"))]
            draft: None,
            #[cfg(not(target_arch = "wasm32"))]
            status: String::new(),
            font: self.overlay_font(),
            pointer: self.pointer,
            hover: None,
            pinned: None,
            text: String::new(),
            run: Run::default(),
            lines: Vec::new(),
            panel: Rect::default(),
            text_at: Vec2::ZERO,
            line_height: 0.0,
            cwd: std::env::current_dir().ok(),
        }));
    }

    /// Whether the inspector is on.
    pub fn inspector(&self) -> bool {
        self.inspector.is_some()
    }

    /// The node the inspector shows: the pinned node, or else the node under the pointer.
    pub fn inspected(&self) -> Option<NodeRef> {
        let inspector = self.inspector.as_deref()?;
        [inspector.pinned, inspector.hover]
            .into_iter()
            .flatten()
            .find(|&node| self.placed_node(node).is_some())
    }

    /// Pins a node in the inspector, or lets the pinned one go with `None`.
    pub fn inspect(&mut self, node: Option<NodeRef>) {
        if let Some(inspector) = self.inspector.as_deref_mut() {
            #[cfg(not(target_arch = "wasm32"))]
            if inspector.pinned != node {
                inspector.draft = None;
                inspector.status.clear();
            }
            inspector.pinned = node;
        }
    }

    /// Pins the parent of the inspected node and returns it.
    pub fn inspect_parent(&mut self) -> Option<NodeRef> {
        let p = self.placed_node(self.inspected()?)?;
        let screen = self.screen(p.screen)?;
        let parent = screen.dom.instances[screen.dom.instances[p.i].parent?].id;
        self.inspect(Some(parent));
        Some(parent)
    }

    /// The topmost node drawn at a point in physical pixels, as of the last layout, whether
    /// or not it takes input: a label or an image as well as a control. It uses the geometry
    /// [`Ui::hit`] uses (rotated boxes, scroll clips and offsets, opacity above zero) and, like
    /// it, does not test a mask image's alpha: a point over a transparent part of a mask still
    /// picks the node. It skips tooltips and ignores a modal's scope.
    pub fn pick(&self, point: Vec2) -> Option<NodeRef> {
        self.pick_placed(point).map(|p| self.instance(p).id)
    }

    fn pick_placed(&self, point: Vec2) -> Option<Placed> {
        self.placed.iter().rev().copied().find(|&p| {
            p.rect.contains(p.rotation.inverse(point))
                && p.clip.contains(point)
                && p.opacity > 0.0
                && self.spec(p).kind != WidgetKind::Tooltip
        })
    }

    /// What the inspector panel shows for a node, while the node is laid out.
    pub fn node_info(&self, node: NodeRef) -> Option<NodeInfo> {
        amper_client_core::heap_scope!(Ui);
        let p = self.placed_node(node)?;
        let (screen_name, screen) = self.screens.get_index(p.screen.0 as usize)?;
        let instance = &screen.dom.instances[p.i];
        let spec = &screen.doc.nodes[instance.def];
        let origin = &spec.origin;
        let turn = p.rotation.inverse(Vec2::X) - p.rotation.inverse(Vec2::ZERO);
        let item = self.item_model(screen, p.i);
        Some(NodeInfo {
            node,
            name: spec.name.clone(),
            kind: kind_key(spec.kind),
            screen: screen_name.clone(),
            size_class: self.size_class(p.screen).map(ToOwned::to_owned),
            file: origin.file.to_string(),
            pointer: origin.pointer.clone(),
            via: origin.via.to_string(),
            row: instance.repeated,
            rect: p.rect,
            rotation: normal_degrees((-turn.y).atan2(turn.x).to_degrees()),
            clip: p.clip,
            mask: mask(screen, p.i),
            opacity: p.opacity,
            style: self.style_values(spec, instance),
            binds: self.binds(spec, item),
            actions: [
                ("activate", spec.activate),
                ("change", spec.change),
                ("submit", spec.submit),
            ]
            .into_iter()
            .filter_map(|(event, name)| Some((event, self.action_name(name?)?.to_owned())))
            .collect(),
            parents: std::iter::successors(instance.parent, |&i| screen.dom.instances[i].parent)
                .map(|i| screen.dom.instances[i].id)
                .collect(),
        })
    }

    /// The model a node's row fields read: its list row's item, or the root model.
    fn item_model<'a>(&'a self, screen: &Screen, i: usize) -> Option<&'a Model> {
        let instances = &screen.dom.instances;
        let mut child = i;
        while let Some(parent) = instances[child].parent {
            if instances[parent].rows.iter().any(|row| row.node == child) {
                let list = screen.doc.nodes[instances[parent].def].list.as_ref()?;
                let outer = self.item_model(screen, parent)?;
                let row = instances[child].repeated?;
                return match list.read(&self.model, outer)? {
                    Value::List { visible, items } => items[..*visible].get(row),
                    _ => None,
                };
            }
            child = parent;
        }
        Some(&self.model)
    }

    fn binds(&self, spec: &Node, item: Option<&Model>) -> Vec<(&'static str, String, String)> {
        let flags = [("visible", &spec.visible), ("enabled", &spec.enabled)];
        let flags = flags.into_iter().filter_map(|(property, flag)| match flag {
            Flag::Bound(binding) => Some((property, binding)),
            Flag::Constant(_) => None,
        });
        let bindings = [
            ("bind", &spec.bind),
            ("list", &spec.list),
            ("state_bind", &spec.state),
            ("colour_bind", &spec.colour),
            ("threshold_bind", &spec.threshold),
            ("measure_bind", &spec.measure),
            ("position_bind.x", &spec.position[0]),
            ("position_bind.y", &spec.position[1]),
            ("position_bind.width", &spec.position[2]),
            ("position_bind.height", &spec.position[3]),
        ];
        bindings
            .into_iter()
            .filter_map(|(property, binding)| Some((property, binding.as_ref()?)))
            .chain(flags)
            .map(|(property, binding)| {
                let source = match binding {
                    Binding::Root(slot) => self.model.slot_name(*slot).unwrap_or("?").to_owned(),
                    Binding::Item(field) => format!("row field {}", field.name),
                };
                let value = match binding {
                    Binding::Root(_) => binding.read(&self.model, &self.model),
                    Binding::Item(..) => item.and_then(|item| binding.read(&self.model, item)),
                };
                let value = value.map_or_else(|| "-".to_owned(), value_text);
                (property, source, value)
            })
            .collect()
    }

    fn style_values(&self, spec: &Node, instance: &Instance) -> Vec<(&'static str, String)> {
        let style = &spec.style;
        let visual = &spec.visual;
        let mut out: Vec<(&'static str, String)> = Vec::new();
        let size = format!("{} x {}", dim(style.size.width), dim(style.size.height));
        out.push(("size", size));
        for (key, limit) in [("min_size", style.min_size), ("max_size", style.max_size)] {
            if !limit.width.is_auto() || !limit.height.is_auto() {
                let limit = limit.map(edge_auto);
                out.push((key, format!("{} x {}", limit.width, limit.height)));
            }
        }
        if style.position == Position::Absolute {
            let inset = style.inset.map(edge_auto);
            out.push((
                "inset",
                format!(
                    "left {} top {} right {} bottom {}",
                    inset.left, inset.top, inset.right, inset.bottom
                ),
            ));
        }
        if !spec.children.is_empty() || spec.item.is_some() {
            let flex = match style.flex_direction {
                FlexDirection::Row | FlexDirection::RowReverse => "row",
                _ => "column",
            };
            out.push(("flex", flex.into()));
            out.push(("gap", edge(style.gap.width)));
        }
        for (key, edges) in [
            ("padding", style.padding.map(edge)),
            ("margin", style.margin.map(edge_auto)),
        ] {
            if [&edges.left, &edges.right, &edges.top, &edges.bottom]
                .into_iter()
                .any(|edge| edge != "0")
            {
                out.push((key, sides(&edges)));
            }
        }
        for (key, value) in [("grow", style.flex_grow), ("shrink", style.flex_shrink)] {
            if value != 0.0 {
                out.push((key, number(value)));
            }
        }
        match visual.gradient {
            Some(gradient) => out.push((
                "gradient",
                format!(
                    "{} to {} at {} degrees",
                    colour(gradient.from),
                    colour(gradient.to),
                    number(gradient.angle)
                ),
            )),
            None => out.push(("background", colour(visual.background))),
        }
        if visual.border_width > 0.0 {
            out.push(("border", colour(visual.border)));
            out.push(("border_width", number(visual.border_width)));
        }
        if visual.radius > 0.0 {
            out.push(("radius", number(visual.radius)));
        }
        if visual.opacity != 1.0 {
            out.push(("opacity", number(visual.opacity)));
        }
        let meter = matches!(
            spec.kind,
            WidgetKind::Progress | WidgetKind::Bar | WidgetKind::Radial | WidgetKind::Slider
        );
        if spec.kind.has_text() || meter || visual.explicit_colour {
            out.push(("colour", colour(visual.colour)));
        }
        if spec.kind.has_text() {
            let index = instance.font_override.unwrap_or(visual.font);
            if let Some((font, ())) = self.fonts.get_index(index) {
                let family = if font.family.is_empty() {
                    "(default)"
                } else {
                    &font.family
                };
                out.push(("font", family.to_owned()));
                out.push(("font_size", font.size.to_string()));
                if let Some(metrics) = instance.text_metrics {
                    out.push(("drawn_px", number(metrics.font_size)));
                }
                let spacing = f32::from_bits(font.spacing_bits);
                if spacing != 0.0 {
                    out.push(("letter_spacing", number(spacing)));
                }
                if font.tabular {
                    out.push(("tabular", "true".into()));
                }
            }
            if visual.wrap {
                out.push(("wrap", "true".into()));
            }
            if let Some(overflow) = visual.overflow {
                out.push(("overflow", format!("{overflow:?}").to_lowercase()));
            }
            if let Some([top, bottom]) = visual.text_gradient {
                out.push((
                    "text_gradient",
                    format!("{} to {}", colour(top), colour(bottom)),
                ));
            }
            if let Some((shade, radius)) = visual.text_glow {
                out.push(("text_glow", format!("{} radius {radius}", colour(shade))));
            }
            if let Some(shadow) = visual.text_shadow {
                out.push((
                    "text_shadow",
                    format!(
                        "{} offset {:?} softness {}",
                        colour(shadow.colour),
                        shadow.offset,
                        shadow.softness
                    ),
                ));
            }
            if let Some((ink, width)) = visual.text_outline {
                out.push((
                    "text_outline",
                    format!("{} width {}", colour(ink), number(width)),
                ));
            }
        }
        if let Some(image) = &visual.image {
            out.push(("image", image.clone()));
        }
        if visual.image.is_some() || spec.kind == WidgetKind::Nine {
            out.push(("slice", number(visual.slice)));
        }
        if let Some(tint) = visual.tint {
            out.push(("tint", colour(tint)));
        }
        if let Some(scale) = instance.tile_override.unwrap_or(visual.tile_scale) {
            out.push(("tile_scale", number(scale)));
        }
        if instance.multiply_override.unwrap_or(visual.multiply) {
            out.push(("blend", "multiply".into()));
        }
        let (degrees, pivot) = instance
            .rotation_override
            .unwrap_or((visual.rotate, visual.pivot));
        if degrees != 0.0 {
            out.push(("rotate", number(degrees)));
            out.push(("pivot", format!("{} {}", number(pivot.x), number(pivot.y))));
        }
        if let Some(mask) = instance.mask_override.as_ref().unwrap_or(&visual.mask) {
            out.push(("mask", mask.clone()));
        }
        let states: Vec<&str> = ["selected", "hover", "pressed", "disabled", "focused"]
            .into_iter()
            .zip(&visual.states)
            .filter_map(|(name, state)| state.as_ref().map(|_| name))
            .collect();
        if !states.is_empty() {
            out.push(("states", states.join(", ")));
        }
        if let Some((seconds, easing)) = visual.transition {
            out.push((
                "transition",
                format!("{} s {easing:?}", number(seconds)).to_lowercase(),
            ));
        }
        out
    }

    /// The font the inspector panel and the reload notice are set in.
    pub(super) fn overlay_font(&mut self) -> usize {
        let style = FontStyle {
            size: OVERLAY_TEXT,
            ..FontStyle::default()
        };
        self.fonts.insert_full(style, ()).0
    }

    /// Takes the pointer while the inspector is on. `None` passes the event to the UI.
    pub(super) fn inspect_input(&mut self, event: UiInput) -> Option<bool> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.panel_input(event) {
            return Some(true);
        }
        let inspector = self.inspector.as_deref()?;
        match event {
            UiInput::Pointer(point) => {
                // Over the panel the inspected node stays, so a parent's line can be clicked.
                let hover = if inspector.panel.contains(point) {
                    inspector.hover
                } else {
                    self.pick(point)
                };
                let inspector = self.inspector.as_deref_mut()?;
                inspector.pointer = Some(point);
                inspector.hover = hover;
                // Wheel scrolling still finds the scroll container under the pointer.
                self.pointer = Some(point);
                // As the UI reports a move without the inspector: what a game gates on it,
                // keys included, behaves as before. Presses are what the inspector takes.
                return Some(self.hit_placed(point).is_some() || self.modal_open());
            }
            UiInput::PointerLeft => {
                let inspector = self.inspector.as_deref_mut()?;
                inspector.pointer = None;
                inspector.hover = None;
                self.pointer = None;
                return Some(self.modal_open());
            }
            UiInput::Press => {
                let Some(point) = inspector.pointer else {
                    return Some(true);
                };
                let pinned = if inspector.panel.contains(point) {
                    inspector.line_at(point).or(inspector.pinned)
                } else {
                    let picked = self.pick(point);
                    (picked != inspector.pinned).then_some(picked).flatten()
                };
                self.inspect(pinned);
            }
            UiInput::Release => {}
            _ => return None,
        }
        Some(true)
    }

    /// Paints what the `dev` tools have to show over the UI: the reload notice and the
    /// inspector.
    pub(super) fn paint_dev(&mut self) {
        self.paint_overlay();
        #[cfg(not(target_arch = "wasm32"))]
        self.paint_reload_notice();
        self.paint_inspector();
    }

    fn paint_inspector(&mut self) {
        let Some(inspector) = self.inspector.as_deref() else {
            return;
        };
        let viewport = self.viewport_rect();
        let unit = self.scale_factor.max(1.0);
        let over_panel = inspector
            .pointer
            .is_some_and(|at| inspector.panel.contains(at));
        // The pointer stays still while the UI under it moves; pick again every frame.
        let hover = match inspector.pointer {
            Some(_) if over_panel => inspector.hover,
            Some(at) => self.pick(at),
            None => None,
        };
        let pinned = inspector
            .pinned
            .filter(|&node| self.placed_node(node).is_some());
        let shown = pinned.or(hover);
        if let Some(p) = hover.filter(|&node| Some(node) != pinned) {
            self.outline(self.placed_node(p), HOVERED, viewport, unit);
        }
        if let Some(p) = pinned {
            self.outline(self.placed_node(p), PINNED, viewport, unit);
        }
        let Panel { text, lines } = self.panel_text(shown, pinned.is_some());
        let shown = shown
            .and_then(|node| self.placed_node(node))
            .map(|p| p.rotation.bounds(p.rect));
        let Some(inspector) = self.inspector.as_deref_mut() else {
            return;
        };
        #[cfg(not(target_arch = "wasm32"))]
        if pinned.is_none() {
            inspector.draft = None;
            inspector.status.clear();
        }
        inspector.hover = hover;
        if inspector.text != text {
            inspector.text = text;
        }
        inspector.lines = lines;
        let font = self.fonts.get_index(inspector.font).unwrap().0;
        self.text.layout(
            inspector.font,
            font,
            unit,
            None,
            &inspector.text,
            &mut inspector.run,
        );
        let pad = PANEL_PAD * unit;
        let size = inspector.run.size + Vec2::splat(pad * 2.0);
        // The panel keeps to the right of the window unless the node it describes is there.
        let mut panel = Rect::new(
            Vec2::new(viewport.max().x - size.x - pad, pad),
            size.min(viewport.size),
        );
        if shown.is_some_and(|bounds| bounds.intersects(panel)) {
            panel.min.x = pad;
        }
        inspector.panel = panel;
        inspector.text_at = panel.min + Vec2::splat(pad);
        let px = (f32::from(OVERLAY_TEXT) * unit).round();
        inspector.line_height = (px * crate::data::DEFAULT_LINE_HEIGHT).ceil();
        self.paint.clip = viewport;
        self.paint.rotation = Rotation::IDENTITY;
        self.paint.add(
            panel,
            PANEL,
            Brush::Solid {
                radius: 6.0 * unit,
                border: PANEL_EDGE,
                width: unit,
            },
        );
        self.text.draw(
            &mut inspector.run,
            inspector.text_at.round(),
            1.0,
            PANEL_TEXT,
            &mut self.paint,
        );
    }

    /// Outlines a placed node as it is drawn, turned with it, and shades the part its clip
    /// lets through. A clip narrower than the window gets its own outline.
    fn outline(&mut self, p: Option<Placed>, colour: Rgba, viewport: Rect, unit: f32) {
        let Some(p) = p else {
            return;
        };
        self.paint.rotation = p.rotation;
        self.paint.clip = p.clip;
        self.paint.add(p.rect, alpha(colour, 0.16), Brush::SOLID);
        self.paint.clip = viewport;
        let edge = Brush::Solid {
            radius: 0.0,
            border: colour,
            width: 2.0 * unit,
        };
        self.paint.add(p.rect, [0.0; 4], edge);
        self.paint.rotation = Rotation::IDENTITY;
        if p.clip != viewport {
            let edge = Brush::Solid {
                radius: 0.0,
                border: CLIP,
                width: unit,
            };
            self.paint.add(p.clip, [0.0; 4], edge);
        }
    }

    /// The panel's text, and the ancestor each of its lines selects.
    fn panel_text(&self, node: Option<NodeRef>, pinned: bool) -> Panel {
        let mut panel = Panel::default();
        let Some(info) = node.and_then(|node| self.node_info(node)) else {
            panel.line(
                None,
                format_args!("Inspector: point at a node, click to pin it"),
            );
            return panel;
        };
        let name = if info.name.is_empty() {
            "(no id)"
        } else {
            &info.name
        };
        let state = if pinned { "pinned" } else { "hovered" };
        panel.line(
            None,
            format_args!("{name}  {}  #{}  {state}", info.kind, info.node.0),
        );
        #[cfg(not(target_arch = "wasm32"))]
        if pinned && self.live_reload() {
            let inspector = self.inspector.as_deref().unwrap();
            for key in FIELDS {
                if let Some((_, e)) = inspector.draft.as_ref().filter(|(k, _)| *k == key) {
                    panel.line(None, format_args!("{}", draft_line(key, e).0));
                } else if key == "text"
                    && let Some(p) = self.placed_node(info.node)
                    && !self.spec(p).password
                {
                    let literal: String = self
                        .spec(p)
                        .text
                        .replace(['\n', '\r'], " ")
                        .chars()
                        .take(36)
                        .collect();
                    panel.line(None, format_args!("+ text   {literal}"));
                } else {
                    let value = info
                        .style
                        .iter()
                        .find(|(k, _)| *k == key)
                        .map_or("", |(_, v)| v.as_str());
                    panel.line(None, format_args!("+ {key}   {value}"));
                }
            }
            let status: String = inspector
                .status
                .replace(['\n', '\r'], " ")
                .chars()
                .take(52)
                .collect();
            panel.line(None, format_args!("{status}"));
        }
        let cwd = self.inspector.as_deref().and_then(|i| i.cwd.as_deref());
        let file = shown_path(Path::new(&info.file), cwd);
        match &info.size_class {
            Some(class) => panel.line(
                None,
                format_args!("screen {}  size class {class}", info.screen),
            ),
            None => panel.line(None, format_args!("screen {}", info.screen)),
        }
        panel.line(None, format_args!("file {file}"));
        let row = info
            .row
            .map(|row| format!("  row {row}"))
            .unwrap_or_default();
        panel.line(None, format_args!("at {}{row}", info.pointer));
        if !info.via.is_empty() {
            panel.line(None, format_args!("via {}", info.via));
        }
        panel.line(
            None,
            format_args!(
                "rect {}  rotation {}  opacity {}",
                rect(info.rect),
                number(info.rotation),
                number(info.opacity)
            ),
        );
        panel.line(
            None,
            format_args!(
                "clip {}  mask {}",
                rect(info.clip),
                info.mask.as_deref().unwrap_or("-")
            ),
        );
        if self.text_metrics(info.node).is_some_and(|m| m.truncated) {
            panel.line(None, format_args!("Text truncated"));
        }
        panel.line(None, format_args!("style"));
        for (key, value) in &info.style {
            panel.line(None, format_args!("  {key} {value}"));
        }
        if !info.binds.is_empty() {
            panel.line(None, format_args!("binds"));
            for (property, source, value) in &info.binds {
                panel.line(None, format_args!("  {property} <- {source} = {value}"));
            }
        }
        if !info.actions.is_empty() {
            panel.line(None, format_args!("actions"));
            for (event, action) in &info.actions {
                panel.line(None, format_args!("  {event} -> {action}"));
            }
        }
        if !info.parents.is_empty() {
            panel.line(None, format_args!("parents (click to pin)"));
            for &parent in &info.parents {
                let label = self.placed_node(parent).map(|p| {
                    let spec = self.spec(p);
                    (spec.name.as_str(), kind_key(spec.kind))
                });
                let (name, kind) = label.unwrap_or(("?", "?"));
                let name = if name.is_empty() { "(no id)" } else { name };
                panel.line(Some(parent), format_args!("  ^ {name}  {kind}"));
            }
        }
        panel
    }
}

/// The inspector panel's text, one line per row, and the ancestor each line selects.
#[derive(Default)]
struct Panel {
    text: String,
    lines: Vec<Option<NodeRef>>,
}

impl Panel {
    fn line(&mut self, select: Option<NodeRef>, args: std::fmt::Arguments<'_>) {
        if !self.lines.is_empty() {
            self.text.push('\n');
        }
        let _ = self.text.write_fmt(args);
        self.lines.push(select);
    }
}

/// A file as the panel shows it: relative to the working directory when it is inside it, and
/// cut to its last 60 characters, so the panel stays narrow.
fn shown_path(file: &Path, cwd: Option<&Path>) -> String {
    const MOST: usize = 60;
    let file = cwd
        .and_then(|cwd| file.strip_prefix(cwd).ok())
        .unwrap_or(file);
    let text = file.display().to_string();
    let count = text.chars().count();
    if count <= MOST {
        return text;
    }
    let tail: String = text.chars().skip(count - MOST).collect();
    format!("...{tail}")
}

/// The image whose alpha clips a node: its own mask, or the nearest ancestor's.
fn mask(screen: &Screen, i: usize) -> Option<String> {
    let instances = &screen.dom.instances;
    std::iter::successors(Some(i), |&i| instances[i].parent).find_map(|i| {
        let instance = &instances[i];
        instance
            .mask_override
            .as_ref()
            .unwrap_or(&screen.doc.nodes[instance.def].visual.mask)
            .clone()
    })
}

/// The widget's key in a screen file.
fn kind_key(kind: WidgetKind) -> &'static str {
    match kind {
        WidgetKind::Box => "box",
        WidgetKind::Text => "text",
        WidgetKind::Image => "image",
        WidgetKind::Icon => "icon",
        WidgetKind::Nine => "nine",
        WidgetKind::Button => "button",
        WidgetKind::Toggle => "toggle",
        WidgetKind::Slider => "slider",
        WidgetKind::Select => "select",
        WidgetKind::List => "list",
        WidgetKind::Scroll => "scroll",
        WidgetKind::TextInput => "text_input",
        WidgetKind::Progress => "progress",
        // Also what a `progress` node with `"shape": "radial"` becomes.
        WidgetKind::Radial => "radial",
        WidgetKind::Bar => "bar",
        WidgetKind::Tooltip => "tooltip",
        WidgetKind::Custom => "custom",
        WidgetKind::Repeat => "repeat",
    }
}

fn value_text(value: &Value) -> String {
    match value {
        Value::Int(n) => n.to_string(),
        Value::Float(n) => number(*n),
        Value::Bool(b) => b.to_string(),
        Value::Text(text) if text.chars().count() > 48 => {
            let cut: String = text.chars().take(48).collect();
            format!("{cut:?}...")
        }
        Value::Text(text) => format!("{text:?}"),
        Value::List { visible, .. } => format!("{visible} rows"),
    }
}

/// Degrees in (-180, 180].
fn normal_degrees(degrees: f32) -> f32 {
    let degrees = degrees.rem_euclid(360.0);
    if degrees > 180.0 {
        degrees - 360.0
    } else {
        degrees
    }
}

/// A number without trailing zeros, to two decimals.
fn number(value: f32) -> String {
    let text = format!("{value:.2}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

fn colour(rgba: Rgba) -> String {
    let [r, g, b, a] = rgba.map(number);
    format!("[{r}, {g}, {b}, {a}]")
}

fn rect(rect: Rect) -> String {
    format!(
        "{},{} {}x{}",
        number(rect.min.x),
        number(rect.min.y),
        number(rect.size.x),
        number(rect.size.y)
    )
}

fn dim(value: Dimension) -> String {
    match value.expand() {
        ExpandedDimension::Length(v) => number(v),
        ExpandedDimension::Percent(v) => format!("{}%", number(v * 100.0)),
        ExpandedDimension::Auto => "auto".into(),
        other => format!("{other:?}").to_lowercase(),
    }
}

fn edge(value: LengthPercentage) -> String {
    match value.expand() {
        ExpandedLengthPercentage::Length(v) => number(v),
        ExpandedLengthPercentage::Percent(v) => format!("{}%", number(v * 100.0)),
        #[allow(unreachable_patterns)]
        other => format!("{other:?}").to_lowercase(),
    }
}

fn edge_auto(value: LengthPercentageAuto) -> String {
    match value.expand() {
        ExpandedLengthPercentageAuto::Length(v) => number(v),
        ExpandedLengthPercentageAuto::Percent(v) => format!("{}%", number(v * 100.0)),
        ExpandedLengthPercentageAuto::Auto => "auto".into(),
        #[allow(unreachable_patterns)]
        other => format!("{other:?}").to_lowercase(),
    }
}

/// Four edges, shortened as CSS would: one value when all agree, two for vertical and
/// horizontal pairs.
fn sides(edges: &taffy::Rect<String>) -> String {
    let taffy::Rect {
        left,
        right,
        top,
        bottom,
    } = edges;
    if left == right && top == bottom {
        if left == top {
            left.clone()
        } else {
            format!("{top} {left}")
        }
    } else {
        format!("{top} {right} {bottom} {left}")
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn draft_line(key: &str, edit: &super::Edit) -> (String, usize) {
    let mut value = edit.value.clone();
    value.insert_str(edit.cursor, &edit.preedit);
    let caret = edit.caret();
    let start = value[..caret]
        .char_indices()
        .rev()
        .nth(35)
        .map_or(0, |(i, _)| i);
    let mut line = format!("> {key}   ");
    let byte = line.len() + caret - start;
    line.extend(value[start..].replace(['\n', '\r'], " ").chars().take(44));
    line.insert(byte, '|');
    (line, byte)
}

#[cfg(not(target_arch = "wasm32"))]
const FIELDS: [&str; 9] = [
    "size",
    "padding",
    "anchor",
    "font_size",
    "text",
    "colour",
    "Undo",
    "Redo",
    "Save",
];

#[cfg(not(target_arch = "wasm32"))]
impl Ui {
    pub(super) fn cancel_hud_input(&mut self) {
        if let Some(panel) = self.inspector.as_deref_mut() {
            panel.draft = None;
            panel.status.clear();
        }
    }

    pub(super) fn panel_caret(&self) -> Option<Rect> {
        let panel = self.inspector.as_deref()?;
        let (key, edit) = panel.draft.as_ref()?;
        let row = FIELDS.iter().position(|field| field == key)? + 1;
        let top = row as f32 * panel.line_height;
        let (_, byte) = draft_line(key, edit);
        let x = panel.run.line_caret(top, byte);
        Some(Rect::new(
            panel.text_at + Vec2::new(x, top),
            Vec2::new(1., panel.line_height),
        ))
    }

    pub(super) fn hud_input(&self) -> Option<&super::Edit> {
        Some(&self.inspector.as_ref()?.draft.as_ref()?.1)
    }
    pub(super) fn hud_input_mut(&mut self) -> Option<&mut super::Edit> {
        Some(&mut self.inspector.as_mut()?.draft.as_mut()?.1)
    }

    fn panel_input(&mut self, event: UiInput) -> bool {
        if !self.live_reload() {
            return false;
        }
        let Some(panel) = self.inspector.as_deref() else {
            return false;
        };
        let Some(node) = panel.pinned else {
            return false;
        };
        let Some(p) = self.placed_node(node) else {
            return false;
        };
        let screen = p.screen;
        let panel = self.inspector.as_deref_mut().unwrap();
        let result = match event {
            UiInput::Press => {
                let Some(point) = panel.pointer.filter(|p| panel.panel.contains(*p)) else {
                    return false;
                };
                // The first line names the node, followed by the field rows.
                let row = ((point.y - panel.text_at.y) / panel.line_height) as usize;
                let Some(&key) = row.checked_sub(1).and_then(|i| FIELDS.get(i)) else {
                    return false;
                };
                panel.draft = None;
                match key {
                    "Undo" => self.undo_hud(screen),
                    "Redo" => self.redo_hud(screen),
                    "Save" => self.save_hud(screen),
                    _ => {
                        panel.draft = Some((key, super::Edit::default()));
                        panel.status = format!(
                            "Enter applies   Esc cancels   e.g. {}",
                            match key {
                                "size" => "[480,80]",
                                "padding" => "12",
                                "anchor" => "top_left",
                                "font_size" => "32",
                                "colour" => "$colours.text",
                                _ => "Score",
                            }
                        );
                        return true;
                    }
                }
            }
            UiInput::Accept if panel.draft.is_some() => {
                let (key, e) = panel.draft.as_ref().unwrap();
                let value = match *key {
                    "colour" if !e.value.trim_start().starts_with('[') => {
                        serde_json::Value::String(e.value.trim().into())
                    }
                    "text" | "anchor" => serde_json::Value::String(e.value.clone()),
                    _ => match serde_json::from_str(&e.value) {
                        Ok(v) => v,
                        Err(err) => {
                            panel.status = err.to_string();
                            return true;
                        }
                    },
                };
                let key = *key;
                self.edit_hud(node, key, value)
            }
            UiInput::Back if panel.draft.is_some() => {
                panel.draft = None;
                panel.status.clear();
                return true;
            }
            UiInput::Tab { .. } | UiInput::Move(_) if panel.draft.is_some() => return true,
            _ => return false,
        };
        let panel = self.inspector.as_deref_mut().unwrap();
        panel.status = match result {
            Ok(()) => {
                panel.draft = None;
                "Done".into()
            }
            Err(err) => err.to_string(),
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UiInput;
    use amper_client_core::DataPath;
    use glam::Mat4;

    const SIZE: [u32; 2] = [2560, 1440];

    #[test]
    fn a_press_on_a_panel_line_pins_the_parent_that_line_names() {
        let mut ui = Ui::default();
        ui.load_font(&crate::test_font("Inter-Regular.ttf"))
            .unwrap();
        let shop = ui
            .load_screen(&DataPath::from_bytes(
                "shop.json",
                &br#"{"screen":"shop","layer":"menu","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                    {"box":{"id":"panel","style":{"anchor":"top_left","left":100,"top":100,"padding":10},
                        "children":[{"box":{"id":"row","children":[
                            {"button":{"id":"buy","style":{"size":[120,48]}}}]}}]}}]}}}"#[..],
                0,
            ))
            .unwrap();
        ui.push(shop);
        ui.compose(SIZE, Mat4::IDENTITY);
        let [buy, row, panel] = ["buy", "row", "panel"].map(|id| ui.node(shop, id).unwrap());
        ui.set_inspector(true);
        let show = |ui: &mut Ui, node| {
            ui.inspect(Some(node));
            ui.compose(SIZE, Mat4::IDENTITY);
        };
        // The middle of a line of the panel, `after` lines below the parents heading, as the
        // panel laid its text out: where the text starts and how tall its lines came out.
        let line = |ui: &Ui, after: usize| {
            let inspector = ui.inspector.as_deref().unwrap();
            let heading = inspector
                .text
                .lines()
                .position(|line| line == "parents (click to pin)");
            let height = inspector.run.size.y / inspector.text.lines().count() as f32;
            let y = inspector.text_at.y + (heading.unwrap() + after) as f32 * height + height / 2.0;
            Vec2::new(inspector.panel.center().x, y)
        };
        let press = |ui: &mut Ui, at: Vec2| {
            ui.input(UiInput::Pointer(at));
            ui.input(UiInput::Press);
            ui.input(UiInput::Release);
            ui.compose(SIZE, Mat4::IDENTITY);
            ui.inspected()
        };

        show(&mut ui, buy);
        let heading = line(&ui, 0);
        assert_eq!(
            press(&mut ui, heading),
            Some(buy),
            "the heading names no node"
        );
        let first = line(&ui, 1);
        assert_eq!(press(&mut ui, first), Some(row), "the nearest parent");
        show(&mut ui, buy);
        let second = line(&ui, 2);
        assert_eq!(press(&mut ui, second), Some(panel), "the one above it");
    }
}

/// Shape each code cell independently so adjacent letters never kern or ligate.
fn code_cells(text: &str) -> impl Iterator<Item = (f32, &str)> {
    text.char_indices()
        .enumerate()
        .map(move |(column, (i, c))| (column as f32 * 10., &text[i..i + c.len_utf8()]))
}

#[test]
fn code_advance_ignores_kerning() {
    let cells: Vec<_> = code_cells("distance animate AVfi").collect();
    assert!(cells.windows(2).all(|pair| pair[1].0 - pair[0].0 == 10.));
    assert_eq!(cells[9], (90., "a"));
    assert_eq!(cells.last(), Some(&(200., "i")));
}
