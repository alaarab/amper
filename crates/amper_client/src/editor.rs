//! Opt-in live scene editor. Forward Game::dev_key, call present before
//! submitting meshes, then ui. The host maps selection to an outlined model.
type FieldDocs = fn(&str, &str) -> Option<&'static str>;
use crate::{
    app::PresentCx,
    assets::Model,
    input::ActionId,
    ui::{DevOverlay, KeyStroke, Rect, Ui},
};
pub use amper_edit::*;
use glam::{EulerRot, Mat4, Quat, Vec2, Vec3};
use std::io;
use viewport::*;
use winit::keyboard::PhysicalKey;
pub mod shortcuts;
use amper_edit::selection::{Drag, Selection, placement};
use shortcuts::{Action, lookup};
mod branches;
#[cfg(not(target_arch = "wasm32"))]
mod browser;
mod children;
mod decal;
#[path = "editor/selection.rs"]
mod gestures;
#[cfg(test)]
mod gizmo;
mod gizmos;
mod grid;
pub use grid::grid_material;
mod navigation;
pub use navigation::Navigation;
mod inspector;
pub use decal::projected_decal;
mod docking;
mod sidebar;
mod widgets;
#[cfg(not(target_arch = "wasm32"))]
pub use browser::AssetBrowser;
use inspector::*;
pub use sidebar::IconKind;
pub use widgets::{EditorWidget, Theme, widget_reply};
const INK: [f32; 4] = [0.92, 0.94, 0.97, 1.];
const ACCENT: [f32; 4] = [0.25, 0.86, 1., 1.];
const AXES: [[f32; 4]; 3] = [
    [1., 0.33, 0.29, 1.],
    [0.45, 1., 0.47, 1.],
    [0.31, 0.65, 1., 1.],
];
const WIDTH: f32 = 336.;
const ROW: f32 = 27.;

/// Build once from the static highest-detail geometry.
pub fn pick_mesh(model: &Model) -> PickMesh {
    let mut triangles = Vec::new();
    for m in model.meshes.iter().filter(|m| m.lod == 0) {
        for p in &m.primitives {
            let mut vertices = p.indices.iter().map(|i| {
                m.transform
                    .transform_point3(p.vertices[i as usize].position.into())
            });
            while let (Some(a), Some(b), Some(c)) =
                (vertices.next(), vertices.next(), vertices.next())
            {
                triangles.push([a, b, c]);
            }
        }
    }
    PickMesh::new(triangles)
}

/// Host lookup of the component name and property path responsible for rejection.
pub type RejectedField = fn(&Entity) -> Option<(String, String)>;
struct Layout {
    rows: Vec<(Row, String, String)>,
    handles: Vec<(Transform, gizmos::Grab)>,
    frame: DevOverlay,
}
fn ray(vp: Mat4, size: Vec2, p: Vec2) -> (Vec3, Vec3) {
    let ndc = (p / size * 2. - Vec2::ONE) * Vec2::new(1., -1.);
    let inv = vp.inverse();
    let o = inv.project_point3(ndc.extend(0.));
    (o, inv.project_point3(ndc.extend(0.5)) - o)
}
fn stale() -> io::Error {
    io::Error::other("Selection changed")
}
use panels::{Bounds, Dock, EditorPanel};

/// Input and shared document for one docked panel. Coordinates are window pixels.
/// Shared decimal entry for resource panels. Enter commits and Escape cancels.
#[derive(Default)]
pub struct PanelNumber(Option<(usize, String)>);
impl PanelNumber {
    /// Start an empty decimal edit on the given row, replacing any prior draft.
    pub fn start(&mut self, row: usize) {
        self.0 = Some((row, String::new()));
    }
    /// Show the typed number with a trailing caret only on the active row.
    pub fn display(&self, row: usize) -> Option<String> {
        self.0
            .as_ref()
            .filter(|(i, _)| *i == row)
            .map(|(_, s)| format!("{s}_"))
    }
    /// Process up to nine decimal characters and yield the row and finite value on Enter. Escape
    /// or losing focus cancels the draft.
    pub fn update(&mut self, cx: &mut PanelCx<'_>) -> Option<(usize, f64)> {
        use winit::keyboard::{KeyCode::*, PhysicalKey::Code};
        if cx.pressed || !*cx.focused {
            self.0 = None;
        }
        let (index, text) = self.0.as_mut()?;
        for k in cx.keys.iter().filter(|k| k.pressed) {
            match k.physical {
                Code(Escape) => {
                    *cx.focused = false;
                    self.0 = None;
                    return None;
                }
                Code(Enter | NumpadEnter) => {
                    let Some(v) = text.parse::<f64>().ok().filter(|v| v.is_finite()) else {
                        cx.editor.status = "Enter a decimal number".into();
                        return None;
                    };
                    let result = (*index, v);
                    *cx.focused = false;
                    self.0 = None;
                    return Some(result);
                }
                Code(Backspace) => {
                    text.pop();
                }
                _ => {
                    if let Some(s) = &k.text {
                        if text.len() + s.len() <= 9
                            && s.chars()
                                .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+'))
                        {
                            text.push_str(s);
                        } else {
                            cx.editor.status = "Use up to nine decimal characters".into();
                        }
                    }
                }
            }
        }
        None
    }
}
/// Disclosure and search state shared by docked resource inspectors.
#[derive(Default)]
pub struct ResourceGroups {
    /// Collapsed state for each of the two resource sections.
    pub closed: [bool; 2],
    query: String,
    searching: bool,
}
impl ResourceGroups {
    /// Draw and edit the resource search field, consuming panel keys while focused.
    pub fn filter(&mut self, cx: &mut PanelCx<'_>, base: Vec2, y: f32) {
        use winit::keyboard::{KeyCode::*, PhysicalKey::Code};
        if cx.pressed || !*cx.focused {
            self.searching = cx.pressed
                && cx.cursor.is_some_and(|p| {
                    let p = p - base;
                    (14. ..315.).contains(&p.x) && (y - 4. ..y + 23.).contains(&p.y)
                });
            if self.searching {
                *cx.focused = true;
            }
        }
        if self.searching {
            for key in cx.keys.iter().filter(|k| k.pressed) {
                match key.physical {
                    Code(Escape) => {
                        self.query.clear();
                        self.searching = false;
                        *cx.focused = false;
                    }
                    Code(Enter) => {
                        self.searching = false;
                        *cx.focused = false;
                    }
                    Code(Backspace) => {
                        self.query.pop();
                    }
                    _ => {
                        if let Some(s) = &key.text {
                            self.query.extend(
                                s.chars()
                                    .filter(|c| !c.is_control())
                                    .take(20usize.saturating_sub(self.query.len())),
                            );
                        }
                    }
                }
            }
            cx.keys = &[];
        }
        cx.frame.labels.push((
            base + Vec2::new(18., y),
            format!(
                "Filter    {}{}",
                self.query,
                if self.searching { "_" } else { "" }
            ),
            ACCENT,
        ));
    }
    /// Test a case-insensitive substring match, accepting every name for an empty query.
    pub fn matches(&self, name: &str) -> bool {
        self.query.is_empty() || name.to_lowercase().contains(&self.query.to_lowercase())
    }
    /// Format the group disclosure marker and toggle it on a header press.
    ///
    /// # Panics
    ///
    /// Panics for group indices other than zero or one.
    pub fn title(&mut self, i: usize, press: Option<Vec2>, y: f32, name: &str) -> String {
        if press.is_some_and(|p| (12. ..185.).contains(&p.x) && (y - 4. ..y + 23.).contains(&p.y)) {
            self.closed[i] = !self.closed[i];
        }
        format!("{}  {name}", if self.closed[i] { "▶" } else { "▼" })
    }
}
/// Scene access, overlay output and input supplied to one panel invocation.
pub struct PanelCx<'a> {
    /// Available resource panel area when allocated by the layout.
    pub resource_bounds: Option<Bounds>,
    /// Host adapter for reading and editing scene entities.
    pub scene: &'a mut dyn SceneAdapter,
    /// Shared editing state for selection, history and host tools.
    pub editor: &'a mut Editor,
    /// Overlay receiving this panel’s labels and images.
    pub frame: &'a mut DevOverlay,
    /// Pointer position in overlay coordinates when available to this panel.
    pub cursor: Option<Vec2>,
    /// Whether the panel received a pointer press this frame.
    pub pressed: bool,
    /// Whether the panel’s pointer action remains down.
    pub held: bool,
    /// Whether a pointer release reached the panel this frame.
    pub released: bool,
    /// Set to true for keyboard ownership, or false to return shortcuts to the editor.
    pub focused: &'a mut bool,
    /// Keyboard events routed to the panel for this update.
    pub keys: &'a [KeyStroke],
    /// Scroll delta routed to this panel for the frame.
    pub wheel: f32,
}

/// Boxed editor extension that draws and handles input through a per-frame panel context.
pub type Panel = Box<dyn for<'a> EditorPanel<PanelCx<'a>>>;

#[derive(Default, Clone, Copy, PartialEq)]
enum AssetStop {
    Filter,
    Folders,
    #[default]
    Tiles,
}
pub type PropertyEdit = dyn Fn(&mut Editor, &mut dyn SceneAdapter);
pub struct PropertyTool {
    pub decrease: Option<std::rc::Rc<PropertyEdit>>,
    pub label: String,
    pub edit: std::rc::Rc<PropertyEdit>,
}
#[derive(Default)]
/// Live scene editing state shared by the game, viewport tools and docked panels.
pub struct Editor {
    widgets: widgets::Widgets,
    plugin_scrub: bool,
    pub plugin_handle: Option<([String; 2], Vec2)>,
    plugin_direction: Vec2,
    pub plugin_gizmo: Option<std::rc::Rc<PropertyEdit>>,
    pub property_tools: std::collections::BTreeMap<(String, String), PropertyTool>,
    /// Successful scene saves, for derived asset builders.
    pub scene_saves: u64,
    /// Host-supplied panels drawn with the built-in editor.
    pub panels: Vec<Panel>,
    pub browser_file: Option<std::path::PathBuf>,
    pub browser_request: Option<std::path::PathBuf>,
    pub browser_filter: String,
    pub browser_refresh: bool,
    /// Optional viewport strokes consumed on the next present.
    pub viewport_pointer_captured: bool,
    pub viewport_lines: Vec<(Vec2, Vec2, f32, [f32; 4])>,
    /// Keep the desktop docks and a usable center view visible on small windows.
    pub fit_docks: bool,
    dock_scale: f32,
    docks: docking::Docks,
    /// Offer terrain creation in the tree context menu.
    pub terrain_menu: bool,
    /// Request terrain creation from the scene tree menu.
    pub add_terrain: bool,
    /// Enable terrain brush interaction in the viewport.
    pub terrain_edit: bool,
    /// World-space ray origin and unnormalized direction for a terrain stroke.
    pub brush_ray: Option<(Vec3, Vec3)>,
    /// Primary press this frame with a valid terrain brush ray.
    pub brush_press: bool,
    /// Whether the primary pointer action is down, even outside a valid brush ray.
    pub brush_held: bool,
    /// Available viewport rectangle for terrain tools.
    pub brush_bounds: Option<Bounds>,
    #[cfg(not(target_arch = "wasm32"))]
    assets: browser::Interaction,
    /// Project configuration available to scene tools and panels.
    pub project: Option<project::EditorProject>,
    panel_focus: Option<usize>,
    panel_capture: Option<usize>,
    panel_keys: Vec<KeyStroke>,
    /// Whether the live editor is switched on.
    pub active: bool,
    /// Use the active selection as the group transform pivot.
    pub active_pivot: bool,
    /// Transform the host camera should frame in response to a selection command.
    pub frame_request: Option<Transform>,
    sidebar: sidebar::Sidebar,
    branches: branches::BranchClipboard,
    /// Bind this action to MouseRight for the tree context menu.
    pub pan_action: Option<ActionId>,
    /// Canvas rectangle available to panels after dock layout.
    pub panel_viewport: Bounds,
    /// Pending atlas dimensions in pixels and RGBA bytes consumed during UI submission.
    pub atlas_image: Option<([u32; 2], Vec<u8>)>,
    /// RGBA pixel sections of the XY canvas, with their size, uploaded and drained at the next frame.
    pub canvas_sections: Vec<([u32; 2], Vec<u8>)>,
    /// Pending canvas dimensions in pixels and RGBA bytes for the next UI upload.
    pub canvas_image: Option<([u32; 2], Vec<u8>)>,
    /// Whether the configured canvas pan action is held.
    pub canvas_pan: bool,
    /// Whether the canvas context action is held for erasing.
    pub canvas_erase: bool,
    /// Whether the canvas context action began this frame.
    pub canvas_erase_pressed: bool,
    /// Input action used for context interactions, including canvas erasing.
    pub context_action: Option<ActionId>,
    /// Optional callback choosing a tree icon from a path and its entity.
    pub icon_kind: Option<fn(&str, &Entity) -> IconKind>,
    pub plugin_icons: std::collections::BTreeMap<String, IconKind>,
    authored_hidden: std::collections::BTreeSet<String>,
    /// Editor-only hidden paths, also hiding their descendants.
    pub hidden: std::collections::BTreeSet<String>,
    /// Paths protected from picking, including their descendants.
    pub locked: std::collections::BTreeSet<String>,
    marquee_start: Option<Vec2>,
    /// Path of the primary selected entity, if any.
    pub selected: Option<String>,
    /// Named entity templates available for placement.
    pub palette: Vec<(String, Entity)>,
    /// Undo and redo history for scene edits.
    pub history: History,
    gizmos: gizmos::Controls,
    tool: Tool,
    space: Space,
    free: bool,
    placing: Option<usize>,
    inspector: InspectorState,
    scrub: Option<Scrub>,
    rollback: Option<History>,
    property_focus: Option<Row>,
    inspector_focus: bool,
    focus_axis: usize,
    focus_vector: bool,
    focus_action: usize,
    focus_ring_position: Option<f32>,
    logical_height: f32,
    asset_stop: AssetStop,
    focus_step: isize,
    keyboard_edit: bool,
    drag: Option<Drag>,
    #[cfg(test)]
    constraint: Option<gizmo::Constraint>,
    templates: std::collections::BTreeMap<String, Component>,
    adding: bool,
    chooser: Option<(String, usize)>,
    field_docs: Option<FieldDocs>,
    hover_label: Option<(Row, f64)>,
    folded_components: std::collections::BTreeSet<String>,
    groups: std::collections::BTreeSet<(String, String)>,
    entry: Option<Entry>,
    rename: Option<(String, String)>,
    ctrl: bool,
    shift: bool,
    others: Vec<String>,
    /// Optional explanation for the tree warning when accept returns false.
    pub rejection_reason: Option<fn(&Entity) -> String>,
    /// Host callback identifying the component and property to reveal for a rejected entity.
    pub rejected_field: Option<RejectedField>,
    warning_focus: Option<Row>,
    seek_warning: bool,
    /// Optional host predicate for checking whether an entity is acceptable to the game.
    pub accept: Option<fn(&Entity) -> bool>,
    keys: Vec<(KeyStroke, bool, bool)>,
    accessible_visibility: Option<String>,
    accessible_scene: Vec<crate::ui::accessibility::SceneItem>,
    published_field: Option<crate::ui::accessibility::InspectorField>,
    accessible_focus: Option<crate::ui::accessibility::InspectorField>,
    dock_controls: Vec<crate::ui::accessibility::InspectorField>,
    accessible_fields: Vec<crate::ui::accessibility::InspectorField>,
    accessible_edit: Option<(crate::ui::accessibility::InspectorField, Option<String>)>,
    frame: Option<DevOverlay>,
    status: String,
    scroll: usize,
}
impl Editor {
    /// Whether the inspector has keyboard focus on a property.
    pub fn inspector_navigation(&self) -> bool {
        self.inspector_focus && self.property_focus.is_some()
    }
    fn dock_scale(&self, size: [u32; 2]) -> f32 {
        if !self.fit_docks {
            return 1.;
        }
        // The preview needs its controls, a complete tile row and a usable scene.
        let preview = self
            .panels
            .iter()
            .any(|p| p.asset_grid_height().is_some_and(|grid| p.extent() > grid));
        let (w, h) = if self.panels.iter().any(|p| p.debugger_remote().is_some()) {
            (1440., 820.)
        } else if preview {
            (1200., 660.)
        } else if self.inspector.keying {
            (1260., 680.)
        } else if self.docks.scale() > 1. {
            (960., 540.)
        } else {
            (1440., 820.)
        };
        (size[0].max(1) as f32 / w)
            .min(size[1].max(1) as f32 / h)
            .min(self.docks.scale())
    }
    /// The desktop camera and pointer rays share this free rectangle.
    pub fn viewport_bounds(&self, size: [u32; 2]) -> Bounds {
        let scale = self.dock_scale(size);
        let mut area = Bounds {
            width: size[0] as f32 / scale,
            height: size[1] as f32 / scale,
            ..Default::default()
        };
        let [left, right] = self.dock_sides(area.width);
        area.take(Dock::Left, left);
        area.take(Dock::Right, right);
        let debugging = self.panels.iter().any(|p| p.debugger_remote().is_some());
        for panel in &self.panels {
            if debugging && panel.asset_grid_height().is_some() {
                continue;
            }
            area.take(
                panel.dock(),
                self.docks.extent(panel, size[1] as f32 / scale),
            );
        }
        Bounds {
            x: area.x * scale,
            y: area.y * scale,
            width: area.width * scale,
            height: area.height * scale,
        }
    }

    /// Supply fallback documentation for inspector fields without embedded comments.
    pub fn field_documentation(&mut self, lookup: fn(&str, &str) -> Option<&'static str>) {
        self.field_docs = Some(lookup);
    }
    /// Component and property under the inspector pointer.
    pub fn hovered_field(&self) -> Option<(&str, &str)> {
        if let Some((Row::Field(component, key), _)) = &self.hover_label {
            Some((component, key))
        } else if let Some((Row::Axis(i), _)) = &self.hover_label {
            Some(("Transform", ["translation", "rotation", "scale"][i / 3]))
        } else {
            None
        }
    }
    /// Allow terrain shortcuts when the first panel has focus or text editing is inactive.
    pub fn terrain_shortcuts(&self) -> bool {
        self.panel_focus == Some(0) || !self.editing_text()
    }
    /// Borrow the pending overlay for brush feedback before UI submission.
    pub fn brush_overlay(&mut self) -> Option<&mut DevOverlay> {
        self.frame.as_mut()
    }
    /// Current Shift and Control states, in that order.
    pub fn brush_modifiers(&self) -> (bool, bool) {
        (self.shift, self.ctrl)
    }
    /// Register the initial fields offered by Add component.
    pub fn reserved_components(&self) -> std::collections::BTreeSet<String> {
        self.templates
            .keys()
            .filter(|name| !self.plugin_icons.contains_key(*name))
            .cloned()
            .collect()
    }
    pub fn unregister_plugin_component(&mut self, name: &str) {
        if self.plugin_icons.remove(name).is_some() {
            self.templates.remove(name);
            self.inspector.collection_flags.clear();
        }
    }
    pub fn register_component(&mut self, name: impl Into<String>, template: Component) {
        self.inspector.collection_flags.clear();
        self.templates.insert(name.into(), template);
    }
    /// Whether an entry, rename or inspector picking operation is pending.
    pub fn pending_field(&self) -> bool {
        self.entry.is_some() || self.rename.is_some() || self.inspector.picking()
    }
    /// Whether a field, panel or modal interaction needs priority over viewport shortcuts.
    pub fn editing_text(&self) -> bool {
        self.panel_focus.is_some()
            || self.sidebar.menu
            || self.branches.preview.is_some()
            || self.inspector.menu.is_some()
            || self.inspector.source.is_some()
            || self.inspector.reorder.is_some()
            || self.inspector.history_list
            || self.scrub.is_some()
            || self.drag.is_some()
            || self.gizmos.editing()
            || self.inspector.picking()
            || self.inspector.choosing()
            || self.inspector.filtering
            || self.sidebar.searching
            || self.chooser.is_some()
            || self.entry.is_some()
            || self.rename.is_some()
    }

    /// Discard stale gestures and history after an external scene reload.
    pub fn reloaded(&mut self) {
        self.sidebar.editable.clear();
        self.sidebar.focus = false;
        self.authored_hidden.clear();
        self.cancel();
        self.rollback = None;
        self.inspector = InspectorState::default();
        self.history = History::default();
        self.sidebar.anchor = None;
        self.branches = Default::default();
        self.others.clear();
        self.selected = None;
        self.release_keys();
        self.status = "Reloaded".into();
    }
    /// Check membership in the primary or additional selection while the editor is active.
    pub fn selected(&self, id: &str) -> bool {
        self.active && (self.selected.as_deref() == Some(id) || self.others.iter().any(|v| v == id))
    }
    /// Read captured button state before consuming the modal input for this frame.
    pub fn modal_held(cx: &PresentCx<'_>, action: ActionId) -> bool {
        cx.editor_input
            .as_ref()
            .map_or(cx.input.state(), |v| &v.actions)
            .get(action)
            .held
    }

    /// Consume input for a desktop window before presenting the scene behind it.
    pub fn modal_input(cx: &mut PresentCx<'_>, pointer: ActionId) -> (Option<Vec2>, bool, f32) {
        let previous = cx.editor_input.replace(crate::app::EditorInput {
            actions: Default::default(),
            cursor: None,
            wheel: 0.,
        });
        let pressed = previous
            .as_ref()
            .map_or(cx.input.state(), |v| &v.actions)
            .pressed(pointer)
            > 0;
        previous.map_or_else(
            || (cx.input.cursor_pixels(), pressed, cx.input.wheel_pixels()),
            |v| (v.cursor, pressed, v.wheel),
        )
    }
    /// Use the same selection and path remapping as keyboard undo and redo.
    pub fn step_history(&mut self, scene: &mut dyn SceneAdapter, redo: bool) -> io::Result<()> {
        self.tree_history(scene, redo)
    }
    pub fn command_key(&mut self, code: winit::keyboard::KeyCode, ctrl: bool) {
        self.panel_focus = None;
        self.keys
            .push((KeyStroke::text(code, "", true), ctrl, false));
    }
    pub fn release_keys(&mut self) {
        self.ctrl = false;
        self.shift = false;
        self.sidebar.range_base = None;
        self.keys.clear();
        self.panel_keys.clear();
    }
    /// Register a dock control, consuming only actions for this exact control.
    pub fn dock_control(
        &mut self,
        owner: &str,
        name: String,
        value: String,
        button: bool,
    ) -> Option<Option<String>> {
        use crate::ui::accessibility::FieldKind;
        let kind = if button {
            FieldKind::Button
        } else {
            FieldKind::Edit
        };
        self.dock_field(owner, name, value, kind, Bounds::default())
    }
    fn dock_field(
        &mut self,
        owner: &str,
        name: String,
        value: String,
        kind: crate::ui::accessibility::FieldKind,
        b: Bounds,
    ) -> Option<Option<String>> {
        let mut field = crate::ui::accessibility::InspectorField {
            owner: format!("dock/{owner}"),
            index: 0,
            axis: 0,
            cell: 0,
            disabled: false,
            selection: 0,
            revision: None,
            bounds: Default::default(),
            name,
            value,
            kind,
        };
        let scale = self.dock_scale as f64;
        field.bounds.x0 = f64::from(b.x) * scale;
        field.bounds.y0 = f64::from(b.y) * scale;
        field.bounds.x1 = f64::from(b.x + b.width) * scale;
        field.bounds.y1 = f64::from(b.y + b.height) * scale;
        let active = self.accessible_edit.as_ref().is_some_and(|(request, _)| {
            request.same_target(&field) && request.value == field.value
        });
        self.dock_controls.push(field);
        if active {
            self.accessible_edit.take().map(|(_, v)| v)
        } else {
            None
        }
    }
    /// Discard queued panel keys and release panel focus and pointer capture.
    pub fn clear_panel_focus(&mut self) {
        self.panel_keys.clear();
        self.panel_focus = None;
        self.panel_capture = None;
    }
    /// Deliver a panel shortcut before processing editor-wide bindings.
    pub fn focused_panel_key(&mut self, key: &KeyStroke) -> bool {
        if self.active && self.panel_focus.is_some() {
            self.panel_keys.push(key.clone());
            return true;
        }
        false
    }
    /// Route a key event through editor shortcuts and focused controls, reporting whether it was
    /// handled.
    pub fn key(&mut self, key: &KeyStroke) -> bool {
        if self.active
            && key.physical == PhysicalKey::Code(winit::keyboard::KeyCode::F4)
            && !self.panels.is_empty()
        {
            if key.pressed && !key.repeat {
                self.panel_keys.clear();
                self.panel_focus =
                    Some(self.panel_focus.map_or(0, |i| (i + 1) % self.panels.len()));
            }
            return true;
        }
        let action = lookup(key.physical, self.ctrl);
        match action {
            Some(Action::Modify) => self.ctrl = key.pressed,
            Some(Action::Extend) => self.shift = key.pressed,
            _ => {}
        }
        if !self.shift || !self.ctrl {
            self.sidebar.range_base = None;
        }
        if self.focused_panel_key(key) {
            return true;
        }
        if !key.pressed {
            return false;
        }
        if action == Some(Action::Toggle) {
            if !key.repeat {
                self.active = !self.active;
                self.sidebar.focus = false;
                self.cancel();
                self.keys.clear();
                self.frame = None
            }
            return true;
        }
        if !self.active {
            return false;
        }
        if !key.repeat
            || self.inspector_navigation()
            || self.editing_text()
            || (self.tree_keys()
                && matches!(
                    action,
                    Some(Action::Left | Action::Right | Action::Up | Action::Down)
                ))
        {
            self.keys.push((key.clone(), self.ctrl, self.shift))
        }
        true
    }
    fn cancel(&mut self) {
        self.panel_focus = None;
        self.panel_capture = None;
        self.panel_keys.clear();
        #[cfg(not(target_arch = "wasm32"))]
        self.assets.cancel();
        if !self.inspector.picking() {
            self.history.end_drag();
        }
        self.inspector.close();
        self.adding = false;
        self.chooser = None;
        self.warning_focus = None;
        self.sidebar.future = None;
        if let Some(scrub) = self.scrub.take()
            && scrub.preview.has_preview()
        {
            self.rollback = Some(scrub.preview);
        }
        self.property_focus = None;
        self.inspector_focus = false;
        self.drag = None;
        self.entry = None;
        self.rename = None;
        self.sidebar.searching = false;
        self.sidebar.cancel();
        if self.branches.preview.take().is_some() {
            self.status.clear();
        }
        self.marquee_start = None;
        self.placing = None
    }
    /// Last presentation in logical pixels, before the desktop adds modal windows.
    pub fn desktop_overlay(&mut self) -> Option<(&mut DevOverlay, f32)> {
        Some((self.frame.as_mut()?, self.dock_scale))
    }
    fn dispatch_editor_edit(
        &mut self,
        s: &mut dyn SceneAdapter,
        rows: &[(Row, String, String)],
        left: f32,
        ratio: f32,
        edit: Option<(InspectorField, Option<String>)>,
    ) {
        if let Some((field, value)) = edit
            && self
                .access_fields(s, rows, left, ratio)
                .iter()
                .any(|f| f.same_target(&field))
            && let Err(e) = self.access_edit(s, rows[field.index].0.clone(), field, value)
        {
            self.status = e.to_string();
        }
    }
    fn sync_accessibility(&mut self, ui: &mut Ui, frame: &DevOverlay) {
        self.accessible_edit = ui.accessible_fields(std::mem::take(&mut self.accessible_fields));
        use crate::ui::accessibility::SceneAction;
        let scene = std::mem::take(&mut self.accessible_scene);
        if let Some((id, action)) = ui.accessible_editor(scene, frame, self.dock_scale) {
            match action {
                SceneAction::Select => self.select_many([id]),
                SceneAction::Multi => {
                    let mut selected: Vec<_> = self.selection().cloned().collect();
                    if selected.contains(&id) {
                        selected.retain(|s| s != &id)
                    } else {
                        selected.push(id)
                    }
                    self.select_many(selected);
                }
                SceneAction::Lock => {
                    if !self.locked.remove(&id) {
                        self.locked.insert(id);
                    }
                }
                SceneAction::Visibility => self.accessible_visibility = Some(id),
                SceneAction::Expand => {
                    if !self.sidebar.closed.remove(&id) {
                        self.sidebar.closed.insert(id);
                    }
                }
            }
        }
        ui.publish_editor_focus(
            self.published_field.as_ref(),
            if self.sidebar.focus {
                self.sidebar.caret.as_deref().or(self.selected.as_deref())
            } else {
                None
            },
        );
        match ui.take_editor_focus() {
            Some(Ok(field)) => self.accessible_focus = Some(field),
            Some(Err(id)) => {
                self.sidebar.focus = true;
                self.inspector_focus = false;
                self.sidebar.reveal(&id);
                self.sidebar.caret = Some(id);
            }
            None => (),
        }
    }
    /// Consume the prepared overlay and upload pending panel images, reporting upload failures in
    /// editor status.
    pub fn ui(&mut self, ui: &mut Ui) {
        #[allow(unused_mut)]
        if let Some(mut frame) = self.frame.take() {
            #[cfg(not(target_arch = "wasm32"))]
            if let Err(e) = self.assets.upload(ui, &mut frame) {
                self.status = e.to_string();
            }
            if let Some((size, pixels)) = self.canvas_image.take()
                && let Err(e) = ui.register_image("editor/canvas", size, &pixels)
            {
                self.status = e.to_string();
            }
            for (i, (size, pixels)) in self.canvas_sections.drain(..).enumerate() {
                if let Err(e) = ui.register_image(&format!("editor/canvas/{i}"), size, &pixels) {
                    self.status = e.to_string();
                }
            }
            if let Some((size, pixels)) = self.atlas_image.take()
                && let Err(e) = ui.register_image("editor/atlas", size, &pixels)
            {
                self.status = e.to_string();
            }
            self.sidebar.upload(ui);
            self.inspector.upload(ui, &mut frame);
            let start = ui.immediate().quads.len();
            self.widgets.paint(ui);
            frame.widget_quads = ui.immediate().quads.split_off(start);
            self.sync_accessibility(ui, &frame);
            ui.dev_overlay_scaled(frame, self.dock_scale)
        } else {
            self.accessible_focus = None;
            self.published_field = None;
            self.accessible_edit = None;
            ui.clear_accessible_editor();
        }
    }
    /// Set the selection in order. The last distinct ID becomes active.
    pub fn select_many(&mut self, ids: impl IntoIterator<Item = String>) {
        self.cancel();
        self.others.clear();
        for id in ids {
            if !self.others.contains(&id) {
                self.others.push(id);
            }
        }
        self.selected = self.others.pop();
        self.sidebar.anchor = self.selected.clone();
        self.inspector.displayed = None;
        self.scroll = 0;
    }
    /// Visit the other selected paths first and the primary path last.
    pub fn selection(&self) -> impl Iterator<Item = &String> {
        self.others.iter().chain(self.selected.iter())
    }
    fn snapshots(&self, s: &dyn SceneAdapter) -> io::Result<Document> {
        self.selection()
            .map(|id| Ok((id.clone(), s.read(id).ok_or_else(stale)?)))
            .collect()
    }
    fn place<'a>(
        &mut self,
        s: &mut dyn SceneAdapter,
        mut entity: Entity,
        (o, d): (Vec3, Vec3),
        mesh: impl Fn(&str, &Entity) -> &'a PickMesh,
    ) -> io::Result<()> {
        let hits = s.ids().into_iter().filter_map(|id| {
            if !self.pickable(&id) {
                return None;
            }
            let e = s.read(&id)?;
            mesh(&id, &e).surface(
                s.display_transform(&id, &e),
                o,
                d,
                if self.free { 0. } else { 0.25 },
            )
        });
        let origin = entity.transform.translation;
        entity.transform.translation = placement(o, d, hits, self.free)
            .ok_or_else(|| io::Error::other("Aim at a surface or the ground"))?;
        if let Some(prefab) = &entity.prefab {
            let (_, children) = tree::read_branch(&s.path().with_file_name(&prefab.file))?;
            if !children.is_empty() {
                return self.place_branch(s, entity, children, origin);
            }
        }
        self.insert(s, entity)
    }
    fn insert(&mut self, s: &mut dyn SceneAdapter, e: Entity) -> io::Result<()> {
        self.insert_all(s, [e])
    }
    fn insert_all(
        &mut self,
        s: &mut dyn SceneAdapter,
        entities: impl IntoIterator<Item = Entity>,
    ) -> io::Result<()> {
        let mut ids = (1..)
            .map(|i| format!("item-{i:04}"))
            .filter(|id| s.read(id).is_none());
        let mut items = std::collections::BTreeMap::new();
        for e in entities {
            if self.accept.is_some_and(|accept| !accept(&e)) {
                return Err(io::Error::other("Incompatible entity"));
            }
            items.insert(ids.next().unwrap(), Some(e));
        }
        if items.is_empty() {
            return Ok(());
        }
        let mut selected: Vec<_> = items.keys().cloned().collect();
        self.history.batch(s, items, false)?;
        self.selected = selected.pop();
        self.others = selected;
        self.scroll = 0;
        Ok(())
    }
    fn shortcut(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        key: KeyStroke,
        ctrl: bool,
    ) -> io::Result<()> {
        let PhysicalKey::Code(code) = key.physical else {
            return Ok(());
        };
        let action = lookup(key.physical, ctrl);
        if self.inspector.source.is_some() {
            self.inspector.source = None;
            self.status.clear();
            self.inspector.displayed = None;
            return Ok(());
        }
        if self.inspector.choosing() {
            return self.choice_key(s, key);
        }
        if let Some(Row::Element(c, k, _)) = self.inspector.reorder.clone() {
            use winit::keyboard::KeyCode::{PageDown, PageUp};
            if matches!(code, PageUp | PageDown) {
                self.collection_press(
                    s,
                    &Row::Field(c, k),
                    if code == PageUp { 205. } else { 270. },
                )?;
                return Ok(());
            }
            if action != Some(Action::Cancel) {
                return Ok(());
            }
        }
        if self.gizmos.key(&key, action) {
            return Ok(());
        }
        if self.inspector.menu.take().is_some() {
            return Ok(());
        }
        if self.inspector.picking() {
            return self.picker_key(s, key);
        }
        if action == Some(Action::Cancel) {
            self.cancel_scrub(s)?;
            if let Some(drag) = &self.drag {
                let mut items = drag.sample(self.space, self.tool, 0., 0.);
                localize_drag(s, self.tool, &mut items);
                self.history.batch(s, items, true)?;
            }
            let restore = self.entry.is_some() || self.inspector.choosing();
            let focus = self.property_focus.clone();
            self.cancel();
            if restore {
                self.inspector_focus = true;
                self.property_focus = focus;
            }
            return Ok(());
        }
        if self.inspector.history_list {
            return self.history_key(s, action);
        }
        if self.chooser.is_some() {
            return self.child_key(s, key, ctrl);
        }
        if code == winit::keyboard::KeyCode::Tab {
            self.inspector.filtering = false;
            self.sidebar.searching = false;
        }
        if self.inspector.filtering {
            match action {
                Some(Action::Confirm) => self.inspector.filtering = false,
                Some(Action::Erase | Action::Remove) if self.inspector.select_query => {
                    self.inspector.filter.clear();
                    self.inspector.select_query = false;
                }
                Some(Action::Erase) => {
                    self.inspector.filter.pop();
                }
                Some(Action::Clear) => self.inspector.select_query = true,
                _ => {
                    if let Some(text) = key.text {
                        if self.inspector.select_query && text.chars().any(|c| !c.is_control()) {
                            self.inspector.filter.clear();
                            self.inspector.select_query = false;
                        }
                        self.inspector
                            .filter
                            .extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            if !self.inspector.filter.is_empty() {
                self.scroll = 0;
            }
            return Ok(());
        }
        if self.branches.preview.is_some() {
            match code {
                winit::keyboard::KeyCode::Enter | winit::keyboard::KeyCode::NumpadEnter => {
                    self.confirm_paste(s)?
                }
                winit::keyboard::KeyCode::ArrowUp => self.scroll_side(0., cx.size[1] as f32, 1.),
                winit::keyboard::KeyCode::ArrowDown => self.scroll_side(0., cx.size[1] as f32, -1.),
                _ => {}
            }
            return Ok(());
        }
        if self.menu_key(s, cx, code)? {
            return Ok(());
        }
        if let Some((old, path)) = &mut self.rename {
            self.status.clear();
            match action {
                Some(Action::Confirm) => {
                    if self.selected.as_ref() != Some(old) {
                        self.rename = None;
                        return Err(stale());
                    }
                    Self::require_structure(s, old)?;
                    amper_edit::selection::move_path(s, &mut self.history, old, path)?;
                    let pair = self.rename.take().unwrap();
                    self.remap_tree(&[pair]);
                }
                Some(Action::Erase) => {
                    path.pop();
                }
                Some(Action::Clear) => path.clear(),
                _ => {
                    if let Some(text) = key.text {
                        path.extend(text.chars().filter(|c| !c.is_control()));
                    }
                }
            }
            return Ok(());
        }
        if self.sidebar.searching {
            self.sidebar.reset_scroll();
            match action {
                Some(Action::Clear) => self.sidebar.query.clear(),
                Some(Action::Confirm) => self.sidebar.searching = false,
                Some(Action::Erase) => {
                    self.sidebar.query.pop();
                }
                _ => {
                    if let Some(text) = key.text {
                        self.sidebar
                            .query
                            .extend(text.chars().filter(|c| !c.is_control()))
                    }
                }
            }
            return Ok(());
        }
        use winit::keyboard::KeyCode;
        if code == KeyCode::Tab && !ctrl && !self.entry.as_ref().is_some_and(Entry::asset) {
            if let Some(entry) = self.entry.take()
                && !entry.text.is_empty()
                && let Err(error) = entry.commit(s, self)
            {
                self.entry = Some(entry);
                return Err(error);
            }
            if let Some(index) = self
                .panels
                .iter()
                .position(|panel| panel.inspects_resource())
            {
                self.property_focus = None;
                self.inspector_focus = false;
                self.focus_step = 0;
                self.asset_stop = if self.shift {
                    AssetStop::Tiles
                } else {
                    AssetStop::Filter
                };
                self.sidebar.focus = false;
                self.panel_focus = Some(index);
                return Ok(());
            }
            if self.shift
                && self.sidebar.focus
                && let Some(i) = self
                    .panels
                    .iter()
                    .position(|p| p.asset_grid_height().is_some())
            {
                self.asset_stop = AssetStop::Tiles;
                self.panel_focus = Some(i);
                self.sidebar.focus = false;
                return Ok(());
            }
            self.focus_step += if self.shift { -1 } else { 1 };
            self.sidebar.focus = false;
            self.inspector_focus = true;
            return Ok(());
        }
        if let Some(entry) = &mut self.entry {
            self.status.clear();
            #[cfg(not(target_arch = "wasm32"))]
            if entry.asset() {
                use winit::keyboard::KeyCode::{ArrowDown, ArrowUp, Tab};
                let count = self.assets.completions.len();
                if matches!(code, ArrowUp | ArrowDown) && count > 0 {
                    self.assets.candidate = (self.assets.candidate
                        + if code == ArrowUp { count - 1 } else { 1 })
                        % count;
                    return Ok(());
                }
                if code != Tab {
                    self.assets.candidate = 0;
                }
            }
            match action {
                Some(Action::Confirm) => {
                    let entry = self.entry.take().unwrap();
                    if let Err(error) = entry.commit(s, self) {
                        self.entry = Some(entry);
                        return Err(error);
                    }
                    self.status.clear();
                }
                #[cfg(not(target_arch = "wasm32"))]
                _ if code == winit::keyboard::KeyCode::Tab && entry.asset() => {
                    if let Some(path) = self
                        .assets
                        .completions
                        .get(self.assets.candidate)
                        .filter(|p| entry.matches_asset(p))
                    {
                        entry.text.clone_from(path);
                    }
                }
                Some(Action::Clear) => entry.text.clear(),
                Some(Action::Erase) => {
                    entry.text.pop();
                }
                _ => {
                    if let Some(text) = key.text {
                        entry.text.extend(text.chars().filter(|c| !c.is_control()))
                    }
                }
            }
            return Ok(());
        }
        if self.drag.is_some() || self.scrub.is_some() || self.sidebar.dragging() {
            return Ok(());
        }
        self.status.clear();
        if self.inspector_focus
            && matches!(
                action,
                Some(
                    Action::Copy | Action::Paste | Action::Cut | Action::Duplicate | Action::Remove
                )
            )
        {
            if let Some(row) = self.property_focus.clone()
                && matches!(action, Some(Action::Copy | Action::Paste))
            {
                return self.property_action(
                    s,
                    cx,
                    row,
                    usize::from(action == Some(Action::Paste)),
                );
            }
            return Ok(());
        }
        if self.inspector_focus
            && !self.panels.iter().any(|panel| panel.inspects_resource())
            && !ctrl
            && let Some(mut row) = self.property_focus.clone()
        {
            if matches!(code, KeyCode::ArrowDown | KeyCode::ArrowUp) {
                self.focus_step += if code == KeyCode::ArrowUp { -1 } else { 1 };
                return Ok(());
            }
            if matches!(code, KeyCode::ArrowLeft | KeyCode::ArrowRight) {
                let n = self.action_cells(s, &row).len();
                self.focus_action = if code == KeyCode::ArrowLeft {
                    (self.focus_action + n - 1) % n
                } else {
                    (self.focus_action + 1) % n
                };
                return Ok(());
            }
            if action == Some(Action::Confirm) {
                if self.selection().any(|id| self.protected_child(s, id))
                    && !matches!(row, Row::Component(_) | Row::Group(..))
                {
                    return Err(io::Error::other("Enable Editable Children"));
                }
                if let Row::Axis(i) = &mut row {
                    *i -= *i % 3;
                }
                let cells = self.action_cells(s, &row);
                let Some(&(x, _)) = cells.get(self.focus_action) else {
                    self.focus_action = 0;
                    return Ok(());
                };
                self.keyboard_edit = true;
                let result = self.press_at(s, row, x, 0., 10.);
                self.keyboard_edit = false;
                if let Some(rect) = self.focus_ring_position {
                    self.inspector.anchor_choice(rect, self.logical_height);
                }
                return result;
            }
        }
        if !self.eligible_shortcut(s, cx, code, ctrl) {
            return Ok(());
        }
        if self.tree_keys()
            && ctrl
            && !self.shift
            && matches!(
                code,
                winit::keyboard::KeyCode::ArrowUp | winit::keyboard::KeyCode::ArrowDown
            )
        {
            return self.step_order(s, code == winit::keyboard::KeyCode::ArrowDown);
        }
        if self.tree_keys()
            && let Some(nav) = action.and_then(Action::navigation)
            && self.navigate(s, nav)
        {
            return Ok(());
        }
        match action {
            Some(Action::Child) => self.choose_child(),
            Some(Action::Pivot) => self.active_pivot = !self.active_pivot,
            Some(Action::Frame) => {
                self.frame_request = self
                    .selected
                    .as_ref()
                    .and_then(|id| s.world_entity(id))
                    .map(|e| e.transform)
            }
            Some(Action::Rename) => self.begin_rename(),
            Some(Action::Move) => self.tool = Tool::Move,
            Some(Action::Rotate) => self.tool = Tool::Rotate,
            Some(Action::Scale) => self.tool = Tool::Scale,
            Some(Action::SpaceMode) => {
                self.space = if self.space == Space::World {
                    Space::Local
                } else {
                    Space::World
                }
            }
            Some(Action::Snap) => self.free = !self.free,
            Some(Action::Undo | Action::Redo) => {
                self.tree_history(s, action == Some(Action::Redo))?
            }
            Some(Action::Save) => {
                let bytes = s.save()?;
                self.scene_saves += 1;
                #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
                cx.assets.note_data_write(s.path(), bytes)?;
                #[cfg(any(not(debug_assertions), target_arch = "wasm32"))]
                let _ = (cx, bytes);
                self.status = "Saved".into()
            }
            Some(Action::Copy | Action::Cut) => {
                self.copy_branches(s, cx, code == winit::keyboard::KeyCode::KeyX)?
            }
            Some(Action::Paste) => {
                let text = self.branch_text(cx).ok_or_else(stale)?;
                self.paste_branches(s, &text, self.shift)?;
            }
            Some(Action::Remove) => {
                for id in self.selection() {
                    Self::require_structure(s, id)?;
                }
                let items = s
                    .ids()
                    .into_iter()
                    .filter(|id| self.selection().any(|root| tree::within(id, root)))
                    .map(|id| (id, None))
                    .collect();
                self.history.batch(s, items, false)?;
                self.selected = None;
                self.sidebar.caret = None;
                self.sidebar.range_base = None;
                self.sidebar.anchor = None;
                self.others.clear();
            }
            Some(Action::Duplicate) => {
                self.duplicate_branches(s, if ctrl { Vec3::ZERO } else { Vec3::X })?
            }
            _ => {}
        }
        Ok(())
    }
    /// Use the editor input snapshot even while the game has input capture disabled.
    pub fn viewport_input(&self, cx: &PresentCx<'_>, drag: ActionId) -> (Option<Vec2>, f32, bool) {
        let dev = cx.editor_input.as_ref();
        (
            dev.map_or_else(|| cx.input.cursor_pixels(), |v| v.cursor),
            dev.map_or_else(|| cx.input.wheel_pixels(), |v| v.wheel),
            dev.map_or(cx.input.state(), |v| &v.actions).get(drag).held,
        )
    }

    pub fn viewport_editable(&self, s: &dyn SceneAdapter, id: &str) -> bool {
        self.pickable(id) && !self.protected_child(s, id) && s.inspect(id).is_some()
    }

    pub fn viewport_pressed(&self, cx: &PresentCx<'_>, action: ActionId) -> bool {
        cx.editor_input
            .as_ref()
            .map_or(cx.input.state(), |v| &v.actions)
            .pressed(action)
            > 0
    }

    /// Pass the same projection * view used for drawing. The mesh lookup
    /// and scene reads are skipped entirely when the overlay is closed.
    pub fn present<'a>(
        &mut self,
        cx: &mut PresentCx<'_>,
        s: &mut dyn SceneAdapter,
        vp: Mat4,
        pointer: ActionId,
        mesh: impl Fn(&Entity) -> &'a PickMesh,
    ) {
        self.present_by_id(cx, s, vp, pointer, |_, e| mesh(e))
    }

    /// Resolve world-space placement and selection against the same model keyed by scene id.
    pub fn present_by_id<'a>(
        &mut self,
        cx: &mut PresentCx<'_>,
        s: &mut dyn SceneAdapter,
        vp: Mat4,
        pointer: ActionId,
        mesh: impl Fn(&str, &Entity) -> &'a PickMesh,
    ) {
        self.present_with_offsets(cx, s, vp, pointer, mesh, |_| Vec3::ZERO)
    }
    /// Apply runtime offsets to picking and selection bounds only. Undo and
    /// authored fields must never observe simulated transforms.
    pub fn present_with_offsets<'a>(
        &mut self,
        cx: &mut PresentCx<'_>,
        s: &mut dyn SceneAdapter,
        vp: Mat4,
        pointer: ActionId,
        mesh: impl Fn(&str, &Entity) -> &'a PickMesh,
        offset: impl Fn(&str) -> Vec3,
    ) {
        if let Err(error) = self.restore_closed_color(s) {
            self.status = error.to_string();
            return;
        }
        self.sync_visibility(s);
        if !self.active || cx.size.contains(&0) {
            return;
        }
        if let Some(id) = self.accessible_visibility.take()
            && let Err(e) = self.set_visibility(s, &id)
        {
            self.status = e.to_string();
        }
        self.register_decal();
        self.dock_scale = self.dock_scale(cx.size);
        let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32) / self.dock_scale;
        let context = self.context_action.is_some_and(|action| {
            cx.editor_input
                .as_ref()
                .map_or(cx.input.state(), |v| &v.actions)
                .pressed(action)
                > 0
        });
        let input = cx
            .editor_input
            .as_ref()
            .map_or(cx.input.state(), |v| &v.actions)
            .get(pointer);
        let cursor = cx
            .editor_input
            .as_ref()
            .map_or_else(|| cx.input.cursor_pixels(), |v| v.cursor)
            .map(|p| p / self.dock_scale);
        let resizing = self.docks.captured;
        let raw = cursor;
        let [tree_width, right] = self.dock_sides(size.x);
        let tree_ratio = tree_width / sidebar::EDGE;
        let ratio = (right - 14.) / WIDTH;
        let debugger = self.panels.iter().find_map(|p| p.debugger_remote());
        let remote = debugger == Some(true);
        let cursor = cursor.filter(|_| !resizing).map(|mut p| {
            if p.x < tree_width && !remote {
                p.x /= tree_ratio;
            } else if p.x >= size.x - right && !self.panels.iter().any(|p| p.inspects_resource()) {
                p.x = size.x - right + (p.x - (size.x - right)) / ratio;
            }
            p
        });
        if !remote
            && self.context_action.is_some_and(|action| {
                cx.editor_input
                    .as_ref()
                    .map_or(cx.input.state(), |v| &v.actions)
                    .pressed(action)
                    > 0
            })
        {
            self.context_menu(s, size, cursor);
            self.check_menu_clipboard(cx);
        }
        self.sidebar.cursor = cursor;
        self.sidebar.hover = !remote && cursor.is_some_and(|p| sidebar::over_tree(p, size));
        if input.edges.pressed > 0 {
            self.sidebar.focus = self.sidebar.hover && !self.inspector.choosing();
            self.inspector_focus = !remote && cursor.is_some_and(|p| p.x >= size.x - right);
            self.property_focus = None;
            self.focus_action = 0;
        }
        for (key, ctrl, shift) in std::mem::take(&mut self.keys) {
            let modifiers = (self.ctrl, self.shift);
            (self.ctrl, self.shift) = (ctrl, shift);
            if let Err(e) = self.shortcut(s, cx, key, ctrl) {
                self.status = e.to_string()
            }
            (self.ctrl, self.shift) = modifiers;
        }
        let mut available = Bounds {
            width: size.x,
            height: size.y,
            ..Default::default()
        };
        available.take(Dock::Left, tree_width);
        let left = available.take(Dock::Right, right).x;
        let count = ((size.y - 230.) / ROW) as usize;
        let panel = cursor.is_some_and(|p| p.x >= left);
        let wheel = cx
            .editor_input
            .as_ref()
            .map_or_else(|| cx.input.wheel_pixels(), |v| v.wheel);
        self.widgets.paint.clear();
        let mut extra = DevOverlay::default();
        let mut over_panel = false;
        let mut canvas = available;
        let owned = self.panels.iter().any(|p| p.owns_viewport());
        let hidden = |p: &Panel| {
            owned && p.scene_only()
                || (owned || debugger.is_some()) && p.asset_grid_height().is_some()
        };
        for p in &self.panels {
            if hidden(p) {
                continue;
            }
            canvas.take(p.dock(), self.docks.extent(p, size.y));
        }
        let actions = cx
            .editor_input
            .as_ref()
            .map_or(cx.input.state(), |v| &v.actions);
        self.panel_viewport = canvas;
        self.canvas_pan = self.pan_action.is_some_and(|a| actions.get(a).held);
        self.canvas_erase = self.context_action.is_some_and(|a| actions.get(a).held);
        self.canvas_erase_pressed = context;
        let mut panels = std::mem::take(&mut self.panels);
        if let Err(e) = self.poll_asset_copy(s) {
            self.status = e.to_string();
        }
        let panel_keys = std::mem::take(&mut self.panel_keys);
        self.dock_controls.clear();
        let previous_focus = self.panel_focus.take();
        if input.edges.pressed > 0 {
            self.panel_capture = None;
        }
        let inspector_owner = panels
            .iter()
            .rposition(|p| !hidden(p) && p.inspects_resource());
        for (index, panel) in panels.iter_mut().enumerate() {
            if hidden(panel) {
                continue;
            }
            let bounds = available.take(panel.dock(), self.docks.extent(panel, size.y));
            let resource_bounds = (inspector_owner == Some(index)).then_some(Bounds {
                x: left,
                y: 14.,
                width: right - 14.,
                height: size.y - 28.,
            });
            let hover = cursor.filter(|p| {
                if panel.debugger_remote().is_some()
                    && p.x < tree_width
                    && (remote || p.y >= size.y - 46.)
                {
                    return true;
                }
                if panel.owns_viewport()
                    && p.x >= canvas.x
                    && p.x < canvas.x + canvas.width
                    && p.y >= canvas.y
                    && p.y < canvas.y + canvas.height
                {
                    return true;
                }
                if resource_bounds.is_some_and(|r| {
                    p.x >= r.x && p.x < r.x + r.width && p.y >= r.y && p.y < r.y + r.height
                }) {
                    return true;
                }
                p.x >= bounds.x
                    && p.x < bounds.x + bounds.width
                    && p.y >= bounds.y
                    && p.y < bounds.y + bounds.height
            });
            let pressed = hover.is_some() && input.edges.pressed > 0;
            if pressed
                && self.inspector.picking()
                && let Err(error) = self.finish_color(s, true)
            {
                self.status = error.to_string();
                continue;
            }
            if pressed {
                let asset = self.entry.take().filter(Entry::asset);
                self.cancel();
                self.entry = asset;
                self.panel_capture = Some(index);
            }
            let captured = self.panel_capture == Some(index);
            let mut focused =
                previous_focus == Some(index) && (input.edges.pressed == 0 || pressed);
            over_panel |= hover.is_some() || captured;
            panel.show(
                &mut PanelCx {
                    scene: s,
                    resource_bounds,
                    editor: self,
                    frame: &mut extra,
                    cursor: if captured { cursor } else { hover },
                    pressed,
                    held: captured && input.held,
                    released: captured && !input.held,
                    focused: &mut focused,
                    keys: if previous_focus == Some(index) {
                        &panel_keys
                    } else {
                        &[]
                    },
                    wheel: if hover.is_some() { wheel } else { 0. },
                },
                bounds,
            );
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(path) = self.assets.picked.take()
                && let Some(entry) = self.entry.take()
            {
                focused = false;
                if let Err(e) = self.assign_asset(s, entry, path) {
                    self.status = e.to_string();
                }
            }
            if focused {
                self.panel_focus = Some(index);
            }
        }
        if !input.held {
            self.panel_capture = None;
        }
        self.panels = panels;
        self.tree_drag(s, size, cursor, input.held);
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(error) = self.prefab_drop(s, size, cursor, input.held) {
            self.status = error.to_string();
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((entity, point)) = self.assets.take_placement(available, cursor, input.held)
            && let Err(err) = self.place(s, entity, ray(vp, size, point), &mesh)
        {
            self.status = err.to_string();
        }
        let cursor = cursor.filter(|_| {
            !over_panel
                || self.scrub.is_some()
                || self.drag.is_some()
                || self.marquee_start.is_some()
        });
        if let Some(p) = cursor
            && p.x <= sidebar::EDGE
        {
            if self.chooser.is_some() {
                self.wheel_choices(wheel)
            } else {
                self.scroll_side(p.y, size.y, wheel)
            }
        }
        if panel && !over_panel && wheel != 0. && !self.inspector.scroll_choice(wheel) {
            self.inspector.history_cursor = None;
            self.scroll = self.scroll.saturating_add_signed(-wheel.signum() as isize);
        }
        self.drag_hover(size, cursor, cx.time.now);
        let control = !owned
            && self.controls(
                &mut extra,
                available,
                cursor,
                input.edges.pressed > 0,
                input.held,
            );
        let brush = self.terrain_edit
            && !self.inspector.picking()
            && self.placing.is_none()
            && self.scrub.is_none()
            && self.drag.is_none()
            && !self.sidebar.menu;
        self.brush_bounds = Some(available);
        self.brush_ray = cursor
            .filter(|p| {
                brush
                    && !control
                    && p.x > sidebar::EDGE
                    && p.x < left
                    && p.y >= 0.
                    && p.y < available.y + available.height
            })
            .map(|p| ray(vp, size, p));
        self.brush_press = self.brush_ray.is_some() && input.edges.pressed > 0;
        self.brush_held = input.held;
        if self.brush_press {
            self.panel_focus = Some(0);
            self.sidebar.focus = false;
        }
        let cursor = cursor.filter(|_| self.brush_ray.is_none() && !self.viewport_pointer_captured);
        let Layout {
            mut rows,
            handles,
            mut frame,
        } = self.layout(s, vp, size, count);
        let mut widget_hover = false;
        if input.edges.pressed > 0 {
            self.widgets.focused = None;
            self.widgets.captured = None;
        }
        if inspector_owner.is_none()
            && !self.widgets.properties.is_empty()
            && !self.inspector.picking()
            && !self.inspector.choosing()
            && self.inspector.menu.is_none()
        {
            for (i, (row, _, _)) in rows.iter().skip(self.scroll).take(count).enumerate() {
                let Row::Field(c, k) = row else { continue };
                let key = (c.clone(), k.clone());
                let Some(widget) = self.widgets.properties.get(&key).cloned() else {
                    continue;
                };
                let b = Bounds {
                    x: left,
                    y: 92. + i as f32 * ROW,
                    width: right - 14.,
                    height: ROW,
                };
                let hover = cursor.is_some()
                    && raw.is_some_and(|p| {
                        p.x >= left && p.x < left + b.width && p.y >= b.y && p.y < b.y + ROW
                    });
                let pressed = hover && input.edges.pressed > 0;
                if pressed {
                    self.widgets.captured = Some(key.clone());
                }
                let captured = self.widgets.captured.as_ref() == Some(&key);
                widget_hover |= hover || captured;
                let mut focused = previous_focus == Some(usize::MAX)
                    && self.widgets.focused.as_ref() == Some(&key);
                let keys = if focused { panel_keys.as_slice() } else { &[] };
                let theme = self.widget_theme();
                widget.borrow_mut().update(
                    &mut PanelCx {
                        scene: s,
                        editor: self,
                        frame: &mut extra,
                        resource_bounds: None,
                        cursor: raw.filter(|_| hover || captured),
                        pressed,
                        held: captured && input.held,
                        released: captured && !input.held,
                        focused: &mut focused,
                        keys,
                        wheel: if hover { wheel } else { 0. },
                    },
                    b,
                    theme,
                );
                if focused {
                    self.panel_focus = Some(usize::MAX);
                    self.widgets.focused = Some(key);
                }
                self.widgets.paint.push((widget, b, theme));
            }
        }
        if !input.held {
            self.widgets.captured = None;
        }
        let cursor = cursor.filter(|_| !widget_hover);
        let edit = self.accessible_edit.take();
        let changed = edit.is_some()
            || widget_hover
            || self.inspector.reorder.is_some()
            || input.edges.pressed > 0
            || self.scrub.is_some()
            || self.drag.is_some()
            || self.marquee_start.is_some();
        if inspector_owner.is_none() {
            self.dispatch_editor_edit(s, &rows, left, ratio, edit);
        }
        if let Some(p) = cursor {
            let result = (|| -> io::Result<()> {
                if self.inspector.picking() {
                    return self.picker_pointer(
                        s,
                        p - Vec2::new(left, 0.),
                        input.edges.pressed > 0,
                        input.held,
                    );
                }
                if self.inspector.choosing() {
                    if context {
                        self.inspector.close();
                    } else if input.edges.pressed > 0 {
                        if let Some(id) = self.tree_target(s, p, size)
                            && self.assign_tree_target(s, &id)?
                        {
                            return Ok(());
                        }
                        return self.choice_click(s, p - Vec2::new(left, 0.));
                    }
                    return Ok(());
                }
                if context && panel && p.y >= 92. {
                    let i = ((p.y - 92.) / ROW) as usize;
                    if i < count
                        && let Some((row, _, _)) = rows.get(self.scroll + i)
                    {
                        self.open_menu(row, p - Vec2::new(left, 0.), size.y);
                    }
                    return Ok(());
                }
                if input.edges.pressed > 0 {
                    if self.branches.preview.take().is_some() {
                        self.status.clear();
                        return Ok(());
                    }
                    if self.inspector.menu.is_some() {
                        return self.menu_action(s, cx, p - Vec2::new(left, 0.));
                    }
                    self.inspector.filtering = false;
                    let asset = self.entry.take().filter(Entry::asset);
                    self.rename = None;
                    self.status.clear();
                    self.sidebar.searching = false;
                    if self.child_press(s, p, size)? {
                        return Ok(());
                    }
                    if control || self.menu_press(s, cx, p, size)? {
                        return Ok(());
                    }
                    if p.x <= sidebar::EDGE {
                        if (52.0..84.).contains(&p.y) && (14.0..52.).contains(&p.x) {
                            if !self.terrain_menu
                                && !self.eligible_shortcut(
                                    s,
                                    cx,
                                    winit::keyboard::KeyCode::KeyN,
                                    true,
                                )
                            {
                                return Ok(());
                            }
                            self.sidebar.cancel();
                            if self.terrain_menu {
                                self.sidebar.menu = true;
                            } else {
                                self.choose_child();
                            }
                        } else {
                            self.sidebar(
                                s,
                                size - Vec2::Y * if debugger.is_some() { 46. } else { 0. },
                                Some(p),
                                cx.time.now,
                            );
                            if let Some(id) = self.sidebar.visibility.take() {
                                self.set_visibility(s, &id)?;
                            }
                            self.check_menu_clipboard(cx);
                            if let Some(path) = self.sidebar.copy_path.take() {
                                cx.clipboard.copy(&path);
                                self.status = "Copied prefab path".into();
                            }
                        }
                        if let Some(entry) = asset
                            && let Some(i) = self.placing.take()
                        {
                            let (name, entity) = &self.palette[i];
                            let path = entity
                                .components
                                .values()
                                .find_map(|fields| match &fields.get("path")?.value {
                                    Value::Text(path) | Value::Asset { path, .. } => {
                                        Some(path.clone())
                                    }
                                    _ => None,
                                })
                                .unwrap_or_else(|| name.clone());
                            self.assign_asset(s, entry, path)?;
                        }
                    } else if panel {
                        if p.y < 92. {
                            self.inspector_header(s, p - Vec2::new(left, 0.));
                        } else if p.y >= 92.
                            && let Some((row, _, _)) = rows
                                .iter()
                                .skip(self.scroll)
                                .take(count)
                                .nth(((p.y - 92.) / ROW) as usize)
                        {
                            if self.selection().any(|id| self.protected_child(s, id))
                                && !matches!(row, Row::Component(_) | Row::Group(..))
                            {
                                return Err(io::Error::other("Enable Editable Children"));
                            }
                            let axes = self.row_axes(s, row);
                            self.focus_vector = axes > 1;
                            self.focus_axis = if self.focus_vector {
                                axis_at(p.x - left, axes)
                            } else {
                                0
                            };
                            self.property_focus = match row {
                                Row::Axis(i) => Some(Row::Axis(i + axis_at(p.x - left, 3))),
                                Row::Info => None,
                                _ => Some(row.clone()),
                            };
                            self.focus_action = self
                                .action_cells(s, row)
                                .iter()
                                .enumerate()
                                .skip(1)
                                .find(|(_, (x, w))| (p.x - left - x).abs() <= w / 2.)
                                .map_or(0, |(i, _)| i);
                            self.press_at(s, row.clone(), p.x, left, (p.y - 92.) % ROW)?;
                            self.inspector
                                .anchor_choice(p.y - (p.y - 92.) % ROW, size.y);
                        }
                    } else if self.placing.is_none()
                        && let Some(&(pose, grab)) = handles.first()
                    {
                        self.gizmos.grab = Some(grab);
                        let axis = grab.vector;
                        let direction = Vec2::ZERO;
                        self.drag = Some(Drag {
                            original: self
                                .selection()
                                .map(|id| Ok((id.clone(), s.world_entity(id).ok_or_else(stale)?)))
                                .collect::<io::Result<_>>()?,
                            id: self.selected.clone().ok_or_else(stale)?,
                            start: p,
                            direction,
                            axis,
                            pose,
                        });
                    } else {
                        let (o, d) = ray(vp, size, p);
                        if let Some(i) = self.placing.take() {
                            let entity = self.palette.get(i).ok_or_else(stale)?.1.clone();
                            self.place(s, entity, (o, d), &mesh)?;
                        } else if let Some((key, axis)) = self.plugin_handle.take() {
                            self.plugin_direction = axis;
                            self.start_handle(s, key, p.dot(axis))?;
                        } else if let Some(run) = self.plugin_gizmo.take() {
                            run(self, s);
                        } else {
                            let hit = pick(
                                o,
                                d,
                                s.ids().into_iter().filter_map(|id| {
                                    if !self.pickable(&id) {
                                        return None;
                                    }
                                    let e = s.read(&id)?;
                                    let shape = mesh(&id, &e);
                                    let mut transform = s.display_transform(&id, &e);
                                    transform.translation += offset(&id);
                                    Some((id, transform, shape))
                                }),
                            );
                            if hit.is_none() {
                                self.marquee_start = Some(p)
                            }
                            self.choose(hit);
                            self.follow_selection(s);
                        }
                    }
                }
                self.sample_scrub(
                    s,
                    if self.plugin_scrub {
                        p.dot(self.plugin_direction)
                    } else {
                        p.x
                    },
                )?;
                if let Some(d) = &self.drag
                    && let Some(id) = &self.selected
                {
                    if *id != d.id {
                        return Err(stale());
                    }
                    let mut items = self.drag_items(p);
                    localize_drag(s, self.tool, &mut items);
                    self.history.batch(s, items, true)?;
                }
                Ok(())
            })();
            if let Err(e) = result {
                self.status = e.to_string()
            }
        }
        if !input.held {
            if let Some(from) = self.inspector.reorder.take()
                && let Some(p) = cursor.filter(|p| panel && p.y >= 92.)
                && let Some((to, _, _)) = rows
                    .iter()
                    .skip(self.scroll)
                    .take(count)
                    .nth(((p.y - 92.) / ROW) as usize)
                && let Err(err) = self.reorder_array(s, &from, to)
            {
                self.status = err.to_string();
            }
            self.inspector.reorder_original = None;
            if !self.inspector.picking()
                && let Err(e) = self.release_scrub(s)
            {
                self.status = e.to_string();
            }
            if let Some(a) = self.marquee_start.take()
                && let Some(b) = cursor
                && a.distance(b) > 3.
            {
                self.marquee(s, vp, size, a, b)
            }
            self.drag = None;
        }
        if changed {
            let updated = self.layout(s, vp, size, count);
            rows = updated.rows;
            frame = updated.frame;
        }
        gizmos::clip(&mut frame, available);
        if let (Some(a), Some(b)) = (self.marquee_start, cursor) {
            let c = Vec2::new(a.x, b.y);
            let d = Vec2::new(b.x, a.y);
            for (p, q) in [(a, c), (c, b), (b, d), (d, a)] {
                frame.lines.push((p, q, 2., ACCENT))
            }
        }
        for id in self.selection() {
            if self.visible(id)
                && let Some(e) = s.inspect(id)
                && mesh(id, &e).bounds().is_some()
            {
                let mut transform = s.display_transform(id, &e);
                transform.translation += offset(id);
                self.draw_bounds(
                    &mut frame,
                    (vp, size),
                    transform,
                    self.selected.as_ref() == Some(id),
                    mesh(id, &e).local_bounds(),
                );
            }
        }
        let mut side = if remote {
            DevOverlay::default()
        } else {
            let height = if debugger.is_some() { 46. } else { 0. };
            self.sidebar(s, size - Vec2::Y * height, None, cx.time.now)
        };
        docking::widen(&mut side, 0., tree_ratio);
        frame.panels.extend(side.panels);
        frame.lines.extend(side.lines);
        frame.images.extend(side.images);
        frame.labels.extend(side.labels);
        let bounds = Bounds {
            x: left,
            y: 14.,
            width: WIDTH,
            height: size.y - 28.,
        };
        self.logical_height = 92. + count as f32 * ROW;
        self.accessible_fields.clear();
        if inspector_owner.is_none() {
            self.accessible_fields = self.access_fields(s, &rows, left, ratio);
            if let Some(field) = self.accessible_focus.take()
                && self.accessible_fields.iter().any(|f| f.same_target(&field))
            {
                self.sidebar.focus = false;
                self.inspector_focus = true;
                let row = rows[field.index].0.clone();
                self.focus_axis = field.axis;
                self.focus_vector = self.row_axes(s, &row) > 1;
                self.focus_action = field.cell;
                self.property_focus = Some(match row {
                    Row::Axis(i) => Row::Axis(i + field.axis),
                    _ => row,
                });
                self.scroll = self
                    .scroll
                    .min(field.index)
                    .max((field.index + 1).saturating_sub(count));
                self.accessible_fields = self.access_fields(s, &rows, left, ratio);
            }
        }
        self.published_field = self.focused_field(&rows);
        self.accessible_fields.append(&mut self.dock_controls);
        let ring = self.focus_ring(s, &rows, left, count);
        self.focus_ring_position = ring.map(|r| r.min.y);
        self.logical_height = size.y;
        let hover = cursor
            .filter(|p| p.x >= left && p.x < left + SPLIT && p.y >= 92.)
            .and_then(|p| {
                rows.iter()
                    .skip(self.scroll)
                    .take(count)
                    .nth(((p.y - 92.) / ROW) as usize)
            })
            .map(|(row, _, _)| row);
        if self.hover_label.as_ref().map(|v| &v.0) != hover {
            self.hover_label = hover.map(|row| (row.clone(), cx.time.now));
        }
        if inspector_owner.is_none() {
            let mut inspector = DevOverlay::default();
            Inspector.show(
                &mut InspectorFrame {
                    editor: self,
                    now: cx.time.now,
                    s,
                    frame: &mut inspector,
                    rows,
                    cursor,
                    count,
                },
                bounds,
            );
            if let Some(rect) = ring {
                docking::ring(&mut inspector.images, rect);
            }
            docking::widen(&mut inspector, left, ratio);
            frame.panels.extend(inspector.panels);
            frame.images.extend(inspector.images);
            frame.labels.extend(inspector.labels);
            frame.lines.extend(inspector.lines);
            frame.fitted_values.extend(inspector.fitted_values);
        }
        frame.panels.extend(extra.panels);
        frame.images.extend(extra.images);
        frame.labels.extend(extra.labels);
        frame.code.extend(extra.code);
        frame.fitted_values.extend(extra.fitted_values);
        // Wireframe strokes belong to the viewport, behind the docks.
        let min = Vec2::new(available.x, available.y);
        let max = min + Vec2::new(available.width, available.height);
        frame.lines.extend(
            self.viewport_lines
                .drain(..)
                .filter_map(|(a, b, width, color)| {
                    let (a, b) = docking::clip_line(a, b, min, max)?;
                    Some((a, b, width, color))
                }),
        );
        frame.lines.extend(extra.lines);
        for id in &s.component_ids(&["Decal"]) {
            if self.visible(id)
                && let Some(d) = decal::world_decal(s, id)
            {
                cx.scene.decal(d);
            }
        }
        if self.fit_docks {
            frame.scene_window = Some(Rect::new(min, max - min));
            let ink = |index, hover| {
                if self.docks.drag == Some(index) || (!resizing && hover) {
                    [0.3, 0.7, 1., 1.]
                } else {
                    [0.16, 0.23, 0.32, 1.]
                }
            };
            for (index, x) in [tree_width, left].into_iter().enumerate() {
                frame.lines.push((
                    Vec2::new(x, 0.),
                    Vec2::new(x, size.y),
                    3.,
                    ink(index, raw.is_some_and(|p| (p.x - x).abs() < 5.)),
                ));
            }
            if !owned && self.panels.iter().any(|p| p.asset_grid_height().is_some()) {
                frame.lines.push((
                    Vec2::new(min.x, max.y),
                    max,
                    3.,
                    ink(
                        2,
                        raw.is_some_and(|p| p.x > min.x && p.x < max.x && (p.y - max.y).abs() < 5.),
                    ),
                ));
            }
        }
        self.frame = Some(frame);
    }
}
impl Editor {}

/// Colour conversions shared by the inspector and standalone authoring tools.
pub fn picker_hsv(color: [f32; 4]) -> [f32; 3] {
    inspector::hsv(color)
}
pub fn picker_rgba(hsv: [f32; 3]) -> [f32; 4] {
    inspector::rgba(hsv, 1.)
}

// The handle follows the displayed rotation, but translating or scaling a
// spinning body must never author the sampled simulation quaternion.
fn localize_drag(
    scene: &dyn SceneAdapter,
    tool: Tool,
    items: &mut std::collections::BTreeMap<String, Option<Entity>>,
) {
    tree::localize(scene, items);
    if tool != Tool::Rotate {
        for (id, row) in items {
            if let Some(row) = row
                && let Some(original) = scene.inspect(id)
            {
                row.transform.rotation = original.transform.rotation;
            }
        }
    }
}

#[test]
fn local_drag_keeps_authored_rotation() {
    let mut child = Entity {
        local: true,
        ..Default::default()
    };
    child.transform.translation.x = 1.;
    let scene = amper_edit::JsonScene::new(
        Default::default(),
        [
            ("p".into(), Entity::default()),
            ("p/c".into(), child.clone()),
        ]
        .into(),
    );
    let mut sampled = child.clone();
    sampled.transform.rotation = glam::Quat::from_rotation_z(0.8);
    sampled.transform.translation.y = 2.;
    let mut items = [("p/c".into(), Some(sampled))].into();
    localize_drag(&scene, Tool::Move, &mut items);
    let moved = items["p/c"].as_ref().unwrap();
    assert_eq!(moved.transform.rotation, child.transform.rotation);
    assert_eq!(moved.transform.translation.y, 2.);
}

#[test]
fn f4_cycles_panel_focus() {
    struct Pane;
    impl EditorPanel<PanelCx<'_>> for Pane {
        fn dock(&self) -> Dock {
            Dock::Left
        }
        fn extent(&self) -> f32 {
            100.
        }
        fn show(&mut self, _: &mut PanelCx<'_>, _: Bounds) {}
    }
    let mut editor = Editor {
        active: true,
        panels: vec![Box::new(Pane), Box::new(Pane)],
        ..Default::default()
    };
    for expected in [0, 1, 0] {
        for down in [true, false] {
            assert!(editor.key(&KeyStroke::text(winit::keyboard::KeyCode::F4, "", down)));
            assert_eq!(editor.panel_focus, Some(expected));
        }
    }
}
