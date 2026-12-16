//! Property editing and accessible inspector controls.
use super::*;
mod collections;
mod resources;
use amper_assets::tracks::Target;

impl Editor {
    /// World position of the transform gizmo for other viewport tools.
    pub fn transform_pivot(&mut self, s: &dyn SceneAdapter) -> Option<Vec3> {
        let pose = s.world_entity(self.selected.as_deref()?)?.transform;
        Some(self.pivot(s, pose).translation)
    }
    /// Show a property editing failure in the editor status line.
    pub fn property_error(&mut self, message: &str) {
        self.status = message.into();
    }
    /// Enable the key buttons while a property timeline is open.
    pub fn property_keys(&mut self, enabled: bool) -> Option<Target> {
        self.inspector.keying = enabled;
        self.inspector.key.take()
    }
}

fn key_target(row: &Row, node: &str, e: &Entity) -> Option<Target> {
    let (component, property) = match row {
        Row::Axis(i) => (None, ["Position", "Rotation", "Scale"][i / 3].to_string()),
        Row::Field(c, k)
            if matches!(
                e.components.get(c)?.get(k)?.value,
                Value::Number(_)
                    | Value::Int { .. }
                    | Value::Vec2(_)
                    | Value::Vec3(_)
                    | Value::Color(_)
                    | Value::Bool(_)
            ) =>
        {
            (Some(c.clone()), k.clone())
        }
        _ => return None,
    };
    Some(Target {
        node: node.into(),
        component,
        property,
    })
}

#[derive(Clone, PartialEq)]
pub(super) enum Row {
    Key(String, String, Option<String>, bool),
    Element(String, String, usize),
    Visit(usize),
    Info,
    Layers(String, String, u32),
    Resource(String, String),
    Transform,
    Component(String),
    Remove(String),
    Add,
    Template(String),
    Group(String, String),
    Axis(usize),
    Field(String, String),
}
// Inspector comparisons use the placed base. Keep the adapter's source
// snapshot unchanged so publishing writes coordinates in prefab space.
fn placed_view<'a>(s: &'a dyn SceneAdapter, id: &str) -> Option<std::borrow::Cow<'a, Entity>> {
    let mut value = s.inspect(id)?;
    if value.prefab.as_ref().is_some_and(|p| p.child.is_some()) {
        let offset = prefab_offset(s, id);
        if offset != Vec3::ZERO
            && let Some(p) = &mut value.to_mut().prefab
        {
            p.base.transform = amper_edit::Transform::at(offset).compose(p.base.transform);
        }
    }
    Some(value)
}
fn placed_override(s: &dyn SceneAdapter, id: &str, row: &Row) -> bool {
    placed_view(s, id).is_some_and(|e| row.overridden(&e))
}
fn euler(q: Quat) -> [f32; 3] {
    let (x, y, z) = q.to_euler(EulerRot::XYZ);
    [x, y, z]
}
fn copy_angle(to: &mut Quat, from: Quat, i: usize) {
    let mut a = euler(*to);
    a[i] = euler(from)[i];
    *to = Quat::from_euler(EulerRot::XYZ, a[0], a[1], a[2]);
}
impl Row {
    fn check_frame(&self, doc: &Document) -> io::Result<()> {
        if matches!(self, Row::Axis(_))
            && doc
                .values()
                .any(|e| e.prefab.as_ref().is_some_and(|p| p.base.local != e.local))
        {
            return Err(io::Error::other(
                "Match the prefab’s Local/World mode before applying or reverting a transform axis",
            ));
        }
        Ok(())
    }
    fn overridden(&self, e: &Entity) -> bool {
        let Some(p) = &e.prefab else { return false };

        let b = &p.base;
        match self {
            Self::Key(..)
            | Self::Element(..)
            | Self::Visit(_)
            | Self::Layers(..)
            | Self::Info
            | Self::Resource(..)
            | Self::Transform
            | Self::Group(..)
            | Self::Component(_)
            | Self::Remove(_)
            | Self::Add
            | Self::Template(_) => false,

            Self::Axis(i) => match i / 3 {
                0 => {
                    p.source_axes[i % 3] == Some(true)
                        || e.transform.translation[i % 3] != b.transform.translation[i % 3]
                }
                1 => {
                    (euler(e.transform.rotation)[i % 3] - euler(b.transform.rotation)[i % 3]).abs()
                        > 1e-5
                }
                _ => e.transform.scale[i % 3] != b.transform.scale[i % 3],
            },
            Self::Field(c, k) => {
                b.components.get(c).and_then(|v| v.get(k))
                    != e.components.get(c).and_then(|v| v.get(k))
            }
        }
    }
    fn revert(&self, e: &mut Entity) -> io::Result<()> {
        let b = &e.prefab.as_ref().ok_or_else(stale)?.base;
        match self {
            Self::Key(..)
            | Self::Element(..)
            | Self::Visit(_)
            | Self::Layers(..)
            | Self::Info
            | Self::Resource(..)
            | Self::Transform
            | Self::Group(..)
            | Self::Component(_)
            | Self::Remove(_)
            | Self::Add
            | Self::Template(_) => return Err(stale()),

            Self::Axis(i) => match i / 3 {
                0 => e.transform.translation[i % 3] = b.transform.translation[i % 3],
                1 => copy_angle(&mut e.transform.rotation, b.transform.rotation, i % 3),
                _ => e.transform.scale[i % 3] = b.transform.scale[i % 3],
            },
            Self::Field(c, k) => {
                let fields = e.components.get_mut(c).ok_or_else(stale)?;
                if let Some(f) = b.components.get(c).and_then(|v| v.get(k)) {
                    fields.insert(k.clone(), f.clone());
                } else {
                    fields.remove(k);
                    if fields.is_empty() && !b.components.contains_key(c) {
                        e.components.remove(c);
                    }
                }
            }
        }
        Ok(())
    }
}
// Typed edits and relative steps can still validate each entity independently.
fn shared_track<'a>(
    row: &Row,
    field: Option<&Field>,
    mut others: impl Iterator<Item = &'a Entity>,
) -> bool {
    let Row::Field(c, k) = row else {
        return false;
    };
    let Some(bounds) = field.and_then(|f| f.range) else {
        return false;
    };
    others.all(|e| {
        e.components
            .get(c)
            .and_then(|fields| fields.get(k))
            .and_then(|f| f.range)
            == Some(bounds)
    })
}
fn visible(component: &str, fields: &amper_edit::Component, key: &str) -> bool {
    if !Field::inspector_visible(key) {
        return false;
    }
    if component == "Joint"
        && let Some(Value::Choice { selected, .. }) = fields.get("constraint").map(|f| &f.value)
    {
        return match key {
            "axis" => matches!(selected.as_str(), "Hinge" | "Slider"),
            "spring" => selected == "Spring",
            _ => true,
        };
    }
    true
}

const LAYER_ACTIONS: [(f32, f32, &str); 3] = [
    (102., 48., "All"),
    (150., 58., "None"),
    (208., 70., "Invert"),
];

fn layer_bits(e: &Entity, c: &str, k: &str) -> Option<u32> {
    let field = e.components.get(c)?.get(k)?;
    if (c == "Collider" || c.starts_with("Collider:"))
        && matches!(k, "layer" | "mask")
        && field.kind == "u32"
        && let Value::Number(n) = field.value
        && n == (n as u32) as f64
    {
        Some(n as u32)
    } else {
        None
    }
}

fn compatible(a: &Field, b: &Field) -> bool {
    a.kind == b.kind
        && match (&a.value, &b.value) {
            (
                Value::Choice { variants: left, .. },
                Value::Choice {
                    variants: right, ..
                },
            ) => left == right,
            (Value::Array { element: a, .. }, Value::Array { element: b, .. })
            | (Value::Dictionary { element: a, .. }, Value::Dictionary { element: b, .. }) => {
                a.same_type(b)
            }
            (Value::Int { step: a, .. }, Value::Int { step: b, .. }) => a == b,
            (Value::Asset { extensions: a, .. }, Value::Asset { extensions: b, .. }) => a == b,
            (left, right) => std::mem::discriminant(left) == std::mem::discriminant(right),
        }
}
fn field_mut<'a>(e: &'a mut Entity, c: &str, k: &str) -> io::Result<&'a mut Field> {
    e.components
        .get_mut(c)
        .and_then(|fields| fields.get_mut(k))
        .ok_or_else(stale)
}
pub(super) struct Entry {
    pub(super) id: String,
    pub(super) original: Document,
    pub(super) row: Row,
    pub(super) text: String,
    pub(super) axis: usize,
}
pub(super) fn hex(color: [f32; 4]) -> String {
    let mut text = String::from("#");
    for channel in color {
        text.push_str(&format!("{:02x}", (channel * 255.).round() as u8));
    }
    text
}
pub(super) fn parse_color(text: &str) -> io::Result<[f32; 4]> {
    let invalid = || io::Error::other("Use #rrggbb or #rrggbbaa");
    let digits = text.strip_prefix('#').ok_or_else(invalid)?;
    if !matches!(digits.len(), 6 | 8) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid());
    }
    let mut color = [1.; 4];
    for (i, n) in color.iter_mut().take(digits.len() / 2).enumerate() {
        *n =
            u8::from_str_radix(&digits[i * 2..i * 2 + 2], 16).map_err(|_| invalid())? as f32 / 255.;
    }
    Ok(color)
}
fn vector(value: &Value) -> Option<&[f32]> {
    match value {
        Value::Vec2(v) => Some(v),
        Value::Vec3(v) => Some(v),
        _ => None,
    }
}
impl Entry {
    fn field(&self) -> Option<&Field> {
        let Row::Field(c, k) = &self.row else {
            return None;
        };
        self.original.get(&self.id)?.components.get(c)?.get(k)
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn matches_asset(&self, path: &str) -> bool {
        let Some(Value::Asset { extensions, .. }) = self.field().map(|f| &f.value) else {
            return false;
        };
        (extensions.is_empty()
            || path
                .rsplit_once('.')
                .is_some_and(|(_, ext)| extensions.iter().any(|e| e.eq_ignore_ascii_case(ext))))
            && path.to_lowercase().contains(&self.text.to_lowercase())
    }
    pub(super) fn asset(&self) -> bool {
        self.field()
            .is_some_and(|f| matches!(f.value, Value::Asset { .. }))
    }
}
impl Editor {
    pub(super) fn assign_asset(
        &mut self,
        s: &mut dyn SceneAdapter,
        mut entry: Entry,
        path: String,
    ) -> io::Result<()> {
        entry.text = path;
        if let Err(err) = entry.commit(s, self) {
            self.entry = Some(entry);
            return Err(err);
        }
        Ok(())
    }

    pub(super) fn layout(
        &mut self,
        s: &dyn SceneAdapter,
        vp: Mat4,
        size: Vec2,
        count: usize,
    ) -> Layout {
        let present = |id: &str| s.inspect(id).is_some() || sidebar::exists(s, id);
        self.others.retain(|id| present(id));
        if self.selected.as_ref().is_none_or(|id| !present(id)) {
            self.selected = self.others.pop()
        }
        if s.edit_revision().is_none()
            || s.edit_revision() != self.inspector.comparison_revision
            || self.selection().ne(self.inspector.compared_ids.iter())
        {
            self.inspector.comparison_revision = s.edit_revision();
            self.inspector.dictionary_pages.clear();
            self.inspector.compared_ids = self.selection().cloned().collect();
            self.inspector.collection_flags.clear();
        }
        let selected = self.selected.as_deref().and_then(|id| placed_view(s, id));
        if selected.is_none() {
            self.entry = None;
            self.drag = None;
        }
        let mut rows = Vec::new();
        if let Some(e) = &selected {
            let mut pinned = Vec::new();
            let filter = self
                .inspector
                .filter
                .trim()
                .to_lowercase()
                .replace('/', ".");
            let searching = self.inspector.changed_only || !filter.is_empty();
            let matches = |text: &str| text.to_lowercase().contains(&filter);
            let transform_match = |label: &str| {
                matches(&format!("Transform.{label}"))
                    || (label == "Position" && matches("Transform.translation"))
            };
            let labels = ["Position", "Rotation", "Scale"];
            if matches("Transform") || labels.iter().any(|l| transform_match(l)) {
                let id = self.selected.as_deref().unwrap();
                let title = if let Some(frame) = s.fixed_frame() {
                    format!("Transform · {frame} (fixed)")
                } else if e.local {
                    "Transform · Local".into()
                } else if id.contains('/') {
                    "Transform · World".into()
                } else {
                    "Transform".into()
                };
                rows.push((Row::Transform, title, String::new()));
                if !self.inspector.fold_transform || searching {
                    for (i, label) in labels.into_iter().enumerate() {
                        if matches("Transform") || transform_match(label) {
                            rows.push((Row::Axis(i * 3), label.into(), String::new()));
                        }
                    }
                    if e.local && !searching {
                        let resolved = Entity {
                            transform: s.display_transform(id, e),
                            ..Default::default()
                        };
                        for (i, label) in ["Pos", "Rot", "Scale"].iter().enumerate() {
                            let [x, y, z] = axes(&resolved, i * 3)
                                .to_array()
                                .map(|v| if v.abs() < 0.005 { 0. } else { v });
                            rows.push((
                                Row::Info,
                                format!("World {label}  {x:.2}  {y:.2}  {z:.2}"),
                                String::new(),
                            ));
                        }
                    }
                }
            }
            let others: Vec<_> = self
                .others
                .iter()
                .filter_map(|id| placed_view(s, id))
                .collect();
            for (name, c) in &e.components {
                if others.iter().any(|o| !o.components.contains_key(name)) {
                    continue;
                }
                let include = |k: &str| {
                    matches(&format!("{name}.{k}"))
                        || matches(&format!("{}.{}", caption(name), caption(k)))
                };
                if !matches(name) && !c.keys().any(|k| include(k)) {
                    continue;
                }
                let header = rows.len();
                let folded = self.folded_components.contains(name) && !searching;
                rows.push((Row::Component(name.clone()), name.clone(), String::new()));

                let mut seen = std::collections::BTreeSet::new();
                let mut fields: Vec<_> = c.iter().collect();
                fields.sort_by_key(|(key, _)| {
                    (
                        name == "Joint" && key.as_str() != "constraint",
                        key.contains('.'),
                    )
                });
                for (k, f) in fields {
                    if !visible(name, c, k) || (!matches(name) && !include(k)) {
                        continue;
                    }
                    let mut mixed = false;
                    if !others.iter().all(|other| {
                        let Some(g) = other.components.get(name).and_then(|fields| fields.get(k))
                        else {
                            return false;
                        };
                        mixed |= collections::size(&f.value).is_none() && g.value != f.value;
                        visible(name, &other.components[name], k) && compatible(f, g)
                    }) {
                        continue;
                    }
                    let favorite = self
                        .inspector
                        .favorites
                        .contains(&(name.clone(), k.clone()));
                    if folded && !favorite {
                        continue;
                    }
                    let mut hidden = false;
                    for (i, _) in k.match_indices('.').filter(|_| !favorite) {
                        let prefix = k[..i].to_string();
                        let group = (name.clone(), prefix.clone());
                        let open = self.groups.contains(&group) || searching;
                        if seen.insert(group) {
                            rows.push((
                                Row::Group(name.clone(), prefix.clone()),
                                prefix.clone(),
                                String::new(),
                            ));
                        }
                        if !open {
                            hidden = true;
                            break;
                        }
                    }
                    if hidden {
                        continue;
                    }
                    let value = if mixed {
                        mixed_range(
                            std::iter::once(&f.value)
                                .chain(others.iter().map(|o| &o.components[name][k].value)),
                        )
                        .unwrap_or_else(|| "—".into())
                    } else {
                        match &f.value {
                            Value::Dictionary { items, .. } => format!("{} keys    +", items.len()),
                            Value::Array { items, .. } => format!("{} items   +", items.len()),
                            Value::Bool(v) => v.to_string(),
                            Value::Int { value, .. } => value.to_string(),
                            Value::Number(n) if f.integer() => format!("{n:.0}"),
                            Value::Asset { path, .. } => {
                                path.rsplit(['/', '\\']).next().unwrap_or("").into()
                            }
                            Value::Color(color) => hex(*color),
                            Value::Vec2(_) | Value::Vec3(_) | Value::Group(_) => String::new(),
                            Value::Number(n) if f.kind.as_str() == "f32" => {
                                compact_float(*n as f32)
                            }
                            Value::Number(n) => precise(*n),
                            Value::Text(v) | Value::Choice { selected: v, .. } => v.clone(),
                        }
                    };
                    let endpoints = if mixed
                        && value.len() > 16
                        && matches!(f.value, Value::Number(_) | Value::Int { .. })
                    {
                        value
                            .split_once("..")
                            .map(|(a, b)| (a.to_owned(), b.to_owned()))
                    } else {
                        None
                    };
                    let value = if endpoints.is_some() {
                        "Mixed range".into()
                    } else {
                        value
                    };
                    let field_row = Row::Field(name.clone(), k.clone());
                    let details = if self.inspector.expanded_asset.as_ref() == Some(&field_row)
                        && !mixed
                        && let Value::Asset { path, .. } = &f.value
                        && !path.is_empty()
                    {
                        Some((
                            Row::Resource(name.clone(), k.clone()),
                            self.inspector.asset_usage(s, path),
                            if others.is_empty() {
                                "Make local".into()
                            } else {
                                format!("Copy × {}", others.len() + 1)
                            },
                        ))
                    } else {
                        None
                    };
                    if favorite {
                        let path = k.rsplit_once('.').map_or_else(
                            || format!("Pinned  {name}"),
                            |(group, _)| format!("Pinned  {name} / {group}"),
                        );
                        for part in path.chars().collect::<Vec<_>>().chunks(30) {
                            pinned.push((Row::Info, part.iter().collect(), String::new()));
                        }
                        pinned.push((Row::Field(name.clone(), k.clone()), format!("  {k}"), value));
                    } else {
                        rows.push((Row::Field(name.clone(), k.clone()), format!("  {k}"), value));
                    }
                    if let Some((a, b)) = endpoints {
                        let target = if favorite { &mut pinned } else { &mut rows };
                        for (label, number) in [("Min", a), ("Max", b)] {
                            let compact = if number.len() > 24 {
                                number.parse::<f64>().map_or(number, |n| format!("{n:e}"))
                            } else {
                                number
                            };
                            target.push((Row::Info, format!("{label}   {compact}"), String::new()));
                        }
                    }
                    let collection = (name.clone(), k.clone());
                    if collections::size(&f.value).is_some()
                        && !self.inspector.collection_flags.contains_key(&collection)
                    {
                        let overridden =
                            std::iter::once(e).chain(&others).any(|o| field_row.star(o));
                        let changed = overridden
                            || std::iter::once(e)
                                .chain(&others)
                                .any(|o| self.changed_row(o, &field_row));
                        self.inspector
                            .collection_flags
                            .insert(collection.clone(), (overridden, changed));
                    }
                    let page = self
                        .inspector
                        .pages
                        .get(&collection)
                        .copied()
                        .unwrap_or_default();
                    let open = !self.inspector.collapsed.contains(&collection);
                    if let Value::Array { items, .. } = &f.value
                        && open
                        && others.is_empty()
                    {
                        let target = if favorite { &mut pinned } else { &mut rows };
                        for (i, v) in items
                            .iter()
                            .enumerate()
                            .skip(collections::start(page, items.len()))
                            .take(collections::PAGE)
                        {
                            target.push((
                                Row::Element(name.clone(), k.clone(), i),
                                format!("=  [{i}]"),
                                collections::display(v),
                            ));
                        }
                    }
                    if let Value::Dictionary { items, .. } = &f.value
                        && open
                        && others.is_empty()
                    {
                        let target = if favorite { &mut pinned } else { &mut rows };
                        let anchor = self
                            .inspector
                            .dictionary_pages
                            .entry(collection)
                            .or_default();
                        let start = anchor.locate(
                            items,
                            page,
                            self.selected.as_deref().unwrap_or_default(),
                        );
                        for (key, v) in items.range(start..).take(collections::PAGE) {
                            target.push((
                                Row::Key(name.clone(), k.clone(), Some(key.clone()), false),
                                key.clone(),
                                collections::display(v),
                            ));
                        }
                    }
                    if let Some(detail) = details {
                        let target = if favorite { &mut pinned } else { &mut rows };
                        if let Value::Asset { path, .. } = &f.value {
                            let path = path.replace('\\', "/");
                            let kind = path.rsplit_once('.').map_or("File", |(_, ext)| ext);
                            let text = format!("{}  {path}", kind.to_ascii_uppercase());
                            for part in text.chars().collect::<Vec<_>>().chunks(30).take(4) {
                                target.push((Row::Info, part.iter().collect(), String::new()));
                            }
                        }
                        if favorite {
                            pinned.push(detail);
                        } else {
                            rows.push(detail);
                        }
                    }
                }
                if searching && rows.len() == header + 1 {
                    rows.pop();
                }
            }
            rows.splice(0..0, pinned);
            if self.inspector.changed_only {
                rows.retain(|(row, _, _)| {
                    !matches!(row, Row::Axis(_) | Row::Field(..))
                        || std::iter::once(e)
                            .chain(&others)
                            .any(|o| self.changed_row(o, row))
                });
                let mut child = None;
                rows.reverse();
                rows.retain(|(row, _, _)| match row {
                    Row::Group(_, prefix) => child.as_ref().is_some_and(|key: &String| {
                        key.strip_prefix(prefix)
                            .is_some_and(|rest| rest.starts_with('.'))
                    }),
                    Row::Component(_) | Row::Transform => child.take().is_some(),
                    Row::Field(_, key) => {
                        child = Some(key.clone());
                        true
                    }
                    _ => {
                        child = Some(String::new());
                        true
                    }
                });
                rows.reverse();
            }
            if !searching && !self.templates.is_empty() {
                rows.push((Row::Add, "+ Add component".into(), String::new()));
                if self.adding {
                    let start = rows.len();
                    for key in self
                        .templates
                        .keys()
                        .filter(|key| !e.components.contains_key(*key))
                    {
                        rows.push((
                            Row::Template(key.clone()),
                            format!("  {key}"),
                            String::new(),
                        ));
                    }
                    if rows.len() == start {
                        rows.last_mut().unwrap().2 = "None left".into();
                    }
                }
            }
            for (row, name, value) in &mut rows {
                if let Row::Axis(i) = row
                    && others.iter().any(|o| axes(o, *i) != axes(e, *i))
                {
                    *value = "—".into();
                }
                let cached = match row {
                    Row::Field(c, k) => {
                        self.inspector.collection_flags.get(&(c.clone(), k.clone()))
                    }
                    _ => None,
                };
                if cached.map_or_else(
                    || std::iter::once(e).chain(&others).any(|o| row.star(o)),
                    |flags| flags.0,
                ) {
                    name.insert_str(0, "* ");
                }
            }
            // Expand after filtering so pinned and changed properties keep their cells.
            for i in (0..rows.len()).rev() {
                if let Row::Field(c, k) = &rows[i].0
                    && layer_bits(e, c, k).is_some()
                {
                    let count = if self
                        .inspector
                        .expanded_layers
                        .contains(&(c.clone(), k.clone()))
                    {
                        4
                    } else {
                        2
                    };
                    let cells = (0..=count)
                        .map(|line| {
                            (
                                Row::Layers(c.clone(), k.clone(), line),
                                String::new(),
                                String::new(),
                            )
                        })
                        .collect::<Vec<_>>();
                    rows.splice(i..=i, cells);
                }
            }
        }
        self.inspector.prune_visits(s);
        if let Some(id) = &self.selected
            && !self.inspector.history_list
        {
            if !self.inspector.filter.is_empty() {
                self.inspector.displayed = None;
            } else if self.inspector.displayed.as_ref() != Some(id) {
                self.scroll = self.inspector.offsets.get(id).copied().unwrap_or_default();
                self.inspector.displayed = Some(id.clone());
            }
            if selected.is_some() {
                self.inspector.visit(id);
            }
        }
        if self.inspector.history_list {
            if let Some(cursor) = self.inspector.history_cursor {
                self.scroll = self
                    .scroll
                    .min(cursor)
                    .max((cursor + 1).saturating_sub(count));
            }
            rows = self
                .inspector
                .visits
                .iter()
                .enumerate()
                .rev()
                .map(|(i, id)| (Row::Visit(i), id.clone(), String::new()))
                .collect();
        }
        if let Some(source) = &self.inspector.source {
            rows.clear();
            for line in source.lines() {
                for part in line.chars().collect::<Vec<_>>().chunks(32) {
                    rows.push((Row::Info, part.iter().collect(), String::new()));
                }
            }
        }
        if std::mem::take(&mut self.seek_warning) {
            if let Some(index) = rows
                .iter()
                .position(|(row, _, _)| Some(row) == self.warning_focus.as_ref())
            {
                self.scroll = index.saturating_sub(1);
            } else {
                self.status = format!("Field unavailable · {}", self.status);
                self.warning_focus = None;
            }
        }
        if self.focus_step != 0 {
            let step = std::mem::take(&mut self.focus_step);
            let mut stops = Vec::new();
            for (index, (row, _, _)) in rows.iter().enumerate() {
                let n = match row {
                    Row::Info => 0,
                    Row::Axis(_) => 3,
                    Row::Field(c, k) => selected
                        .as_ref()
                        .and_then(|e| e.components.get(c)?.get(k))
                        .and_then(|f| vector(&f.value))
                        .map_or(1, <[f32]>::len),
                    _ => 1,
                };
                for axis in 0..n {
                    let key = match row {
                        Row::Axis(i) => Row::Axis(i + axis),
                        _ => row.clone(),
                    };
                    stops.push((index, key, axis));
                }
            }
            let current = stops.iter().position(|(_, key, axis)| {
                Some(key) == self.property_focus.as_ref() && *axis == self.focus_axis
            });
            let next = current.map_or(if step > 0 { -1 } else { stops.len() as isize }, |i| {
                i as isize
            }) + step;
            if let Some((index, key, axis)) = stops.get(next as usize) {
                if !matches!(
                    (&self.property_focus, key),
                    (Some(Row::Layers(_, _, 1..)), Row::Layers(_, _, 1..))
                ) {
                    self.focus_action = 0;
                }
                self.property_focus = Some(key.clone());
                self.focus_axis = *axis;
                self.focus_vector = self.row_axes(s, key) > 1;
                self.scroll = self
                    .scroll
                    .min(*index)
                    .max((index + 1).saturating_sub(count));
            } else {
                self.property_focus = None;
                self.inspector_focus = false;
                self.asset_stop = AssetStop::Filter;
                self.panel_focus = if step > 0 {
                    self.panels
                        .iter()
                        .position(|p| p.asset_grid_height().is_some())
                } else {
                    None
                };
                self.sidebar.focus = self.panel_focus.is_none();
            }
        }
        self.scroll = self.scroll.min(rows.len().saturating_sub(count));
        if let Some(id) = &self.selected
            && self.inspector.filter.is_empty()
            && !self.inspector.history_list
            && self.inspector.source.is_none()
        {
            self.inspector.offsets.insert(id.clone(), self.scroll);
        }
        let mut frame = DevOverlay::default();
        let mut handles = Vec::new();
        if let Some(e) = &selected
            && self.selection().all(|id| {
                self.pickable(id) && !self.protected_child(s, id) && s.inspect(id).is_some()
            })
        {
            let id = self.selected.as_deref().unwrap();
            let decal = decal::world_decal(s, id);
            let t = self.pivot(s, s.display_transform(id, e));
            if let Some(d) = decal {
                decal::gizmo(&mut frame, d, vp, size);
            }
            if !self.terrain_edit {
                handles.extend(self.draw_handles(&mut frame, t, vp, size));
            }
        }
        Layout {
            rows,
            handles,
            frame,
        }
    }
    /// Apply the inspector's Add component action to the selection.
    pub fn add_component(&mut self, scene: &mut dyn SceneAdapter, name: &str) -> io::Result<()> {
        self.click(scene, Row::Template(name.into()))
    }

    /// Commit a project-relative asset using the inspector's picker validation.
    pub fn set_asset(
        &mut self,
        scene: &mut dyn SceneAdapter,
        component: &str,
        field: &str,
        path: String,
    ) -> io::Result<()> {
        let id = self.selected.as_deref().ok_or_else(stale)?;
        let entity = scene.inspect(id).ok_or_else(stale)?;
        if !matches!(
            entity
                .components
                .get(component)
                .and_then(|c| c.get(field))
                .map(|f| &f.value),
            Some(Value::Asset { .. })
        ) {
            return Err(stale());
        }
        self.click(scene, Row::Field(component.into(), field.into()))?;
        let entry = self.entry.take().ok_or_else(stale)?;
        if !entry.asset() {
            return Err(stale());
        }
        self.assign_asset(scene, entry, path)
    }

    pub(super) fn click(&mut self, s: &mut dyn SceneAdapter, row: Row) -> io::Result<()> {
        if matches!(row, Row::Layers(..)) {
            return Ok(());
        }
        self.placing = None;
        if (self.inspector.changed_only || !self.inspector.filter.trim().is_empty())
            && !(self.ctrl && matches!(row, Row::Component(_)))
            && matches!(row, Row::Transform | Row::Component(_) | Row::Group(..))
        {
            return Ok(());
        }
        match &row {
            Row::Transform if self.ctrl => {
                let mut doc = self.snapshots(s)?;
                for (id, e) in &mut doc {
                    e.transform = s.switched_transform(id)?;
                    e.local = !e.local;
                }
                return self.apply_selection(s, doc);
            }
            Row::Transform => {
                self.inspector.fold_transform ^= true;
                return Ok(());
            }
            Row::Component(name) if self.ctrl => {
                let mut doc = self.snapshots(s)?;
                if self.shift {
                    if doc.len() != 1 {
                        return Err(io::Error::other("Copy from one component"));
                    }
                    let preset =
                        ComponentPreset::capture(doc.values().next().ok_or_else(stale)?, name)?;
                    self.inspector.presets.insert(name.clone(), preset);
                    self.status = "Component preset copied".into();
                } else {
                    let preset =
                        self.inspector.presets.get(name).ok_or_else(|| {
                            io::Error::other("Ctrl+Shift-click a component first")
                        })?;
                    for entity in doc.values_mut() {
                        preset.apply(entity)?;
                    }
                    self.apply_selection(s, doc)?;
                }
                return Ok(());
            }
            Row::Component(name) => {
                if !self.folded_components.remove(name) {
                    self.folded_components.insert(name.clone());
                }
                return Ok(());
            }
            Row::Add => {
                self.adding = !self.adding;
                if self.adding {
                    self.scroll = usize::MAX;
                }
                return Ok(());
            }
            Row::Template(name) | Row::Remove(name) => {
                let mut doc = self.snapshots(s)?;
                for e in doc.values_mut() {
                    if matches!(row, Row::Remove(_)) {
                        e.components.remove(name);
                    } else {
                        let template = e
                            .prefab
                            .as_ref()
                            .and_then(|p| p.base.components.get(name))
                            .or_else(|| self.templates.get(name))
                            .ok_or_else(stale)?;
                        e.components
                            .entry(name.clone())
                            .or_insert_with(|| template.clone());
                    }
                }
                self.apply_selection(s, doc)?;
                self.adding = false;
                return Ok(());
            }
            _ => {}
        }
        if let Row::Group(c, k) = row {
            let key = (c, k);
            if !self.groups.remove(&key) {
                self.groups.insert(key);
            }
            return Ok(());
        }
        let Some(id) = &self.selected else {
            return Ok(());
        };
        let mut e = s.read(id).ok_or_else(stale)?;
        let mut doc = self.snapshots(s)?;
        #[cfg(not(target_arch = "wasm32"))]
        if self.ctrl
            && self.shift
            && doc.len() > 1
            && doc.keys().any(|key| placed_override(s, key, &row))
        {
            return Err(io::Error::other("Apply from one instance at a time"));
        }
        if self.ctrl {
            row.check_frame(&doc)?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.ctrl && self.shift && placed_override(s, id, &row) {
            if self.protected_child(s, id) || !self.pickable(id) {
                return Err(io::Error::other("Enable Editable Children first"));
            }
            if doc.len() != 1 {
                return Err(io::Error::other("Apply from one instance at a time"));
            }
            // Publication compares stored values with stored placement, even
            // when the inspector is displaying a simulated position.
            let offset = if let Some(base) = s.authored_view() {
                e = base.read(id).ok_or_else(stale)?;
                prefab_offset(base, id)
            } else {
                prefab_offset(s, id)
            };
            apply_to_prefab(s, &mut self.history, id, |source| {
                match &row {
                    Row::Axis(i) => match i / 3 {
                        0 => {
                            source.transform.translation[i % 3] = e
                                .transform
                                .relative_to(amper_edit::Transform::at(offset))
                                .translation[i % 3]
                        }
                        1 => {
                            copy_angle(&mut source.transform.rotation, e.transform.rotation, i % 3)
                        }
                        _ => source.transform.scale[i % 3] = e.transform.scale[i % 3],
                    },
                    Row::Field(c, k) => {
                        source
                            .components
                            .entry(c.clone())
                            .or_default()
                            .insert(k.clone(), field_mut(&mut e, c, k)?.clone());
                    }
                    _ => return Err(stale()),
                }
                Ok(())
            })?;
            self.status = "Applied to prefab".into();
            return Ok(());
        }
        if self.ctrl && doc.keys().any(|key| placed_override(s, key, &row)) {
            for (key, entity) in &mut doc {
                if !placed_override(s, key, &row) {
                    continue;
                }
                row.revert(entity)?;
                if let Row::Axis(i @ 0..=2) = row {
                    if let Some(link) = &mut entity.prefab
                        && link.source_axes[i].is_some()
                    {
                        link.source_axes[i] = Some(false);
                    }
                    entity.transform.translation[i] =
                        amper_edit::Transform::at(prefab_offset(s, key))
                            .compose(entity.transform)
                            .translation[i];
                }
            }
            return self.apply_selection(s, doc);
        }
        if let Row::Field(c, k) = &row {
            let field = field_mut(&mut e, c, k)?;
            match &mut field.value {
                Value::Bool(b) => {
                    let mixed = doc
                        .values()
                        .any(|entity| entity.components[c][k].value != Value::Bool(*b));
                    *b = mixed || !*b;
                }
                Value::Choice { selected, variants } => {
                    let index = variants
                        .iter()
                        .position(|x| x == selected)
                        .ok_or_else(stale)?;
                    *selected = variants[(index + 1) % variants.len()].clone();
                }
                _ => {
                    self.entry = Some(Entry {
                        id: id.clone(),
                        original: doc,
                        row,
                        text: String::new(),
                        axis: 0,
                    });
                    return Ok(());
                }
            }
            for other in doc.values_mut() {
                field_mut(other, c, k)?.value.clone_from(&field.value);
            }
            return self.apply_selection(s, doc);
        }
        self.entry = Some(Entry {
            id: id.clone(),
            original: doc,
            row,
            text: String::new(),
            axis: 0,
        });
        Ok(())
    }
    pub fn finish_plugin_edit(
        &mut self,
        s: &mut dyn SceneAdapter,
        before: Document,
        after: Document,
    ) -> io::Result<()> {
        if self.snapshots(s)? != before || before.keys().ne(after.keys()) {
            return Err(stale());
        }
        self.apply_selection(s, after)
    }
    pub fn edit_selection(
        &mut self,
        s: &mut dyn SceneAdapter,
        edit: impl Fn(&mut Entity) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut doc = self.snapshots(s)?;
        if doc.is_empty() {
            return Err(io::Error::other("Select a node"));
        }
        for entity in doc.values_mut() {
            edit(entity)?;
        }
        self.apply_selection(s, doc)
    }
    fn apply_selection(&mut self, s: &mut dyn SceneAdapter, doc: Document) -> io::Result<()> {
        self.apply_batch(s, doc, false)
    }
    fn apply_batch(
        &mut self,
        s: &mut dyn SceneAdapter,
        doc: Document,
        drag: bool,
    ) -> io::Result<()> {
        if doc.keys().any(|id| self.protected_child(s, id)) {
            return Err(io::Error::other("Enable Editable Children"));
        }
        if self
            .accept
            .is_some_and(|accept| doc.values().any(|e| !accept(e)))
        {
            return Err(io::Error::other("Incompatible entity"));
        }
        let history = if drag && let Some(scrub) = self.scrub.as_mut() {
            &mut scrub.preview
        } else {
            &mut self.history
        };
        history.batch(
            s,
            doc.into_iter().map(|(id, e)| (id, Some(e))).collect(),
            drag,
        )
    }
}
impl Entry {
    pub(super) fn commit(&self, s: &mut dyn SceneAdapter, editor: &mut Editor) -> io::Result<()> {
        if editor.selected.as_ref() != Some(&self.id) || editor.snapshots(s)? != self.original {
            return Err(stale());
        }
        if self.asset() && !self.text.is_empty() {
            editor.inspector.validate_asset(&self.text)?;
        }
        let mut doc = self.original.clone();
        for e in doc.values_mut() {
            self.apply(e)?;
        }
        let location = if let Row::Key(c, k, _, true) = &self.row
            && let Value::Dictionary { items, .. } = &doc[&self.id].components[c][k].value
        {
            let index = items.range(..self.text.clone()).count();
            Some(((c.clone(), k.clone()), index / collections::PAGE))
        } else {
            None
        };
        editor.apply_selection(s, doc)?;
        if let Some((key, page)) = location {
            editor.inspector.dictionary_pages.remove(&key);
            editor.inspector.pages.insert(key, page);
        }
        Ok(())
    }
    fn apply(&self, e: &mut Entity) -> io::Result<()> {
        if let Some(delta) = self
            .text
            .strip_prefix("+=")
            .or_else(|| self.text.strip_prefix("-="))
            && let Row::Field(c, k) = &self.row
        {
            let f = field_mut(e, c, k)?;
            let subtract = self.text.starts_with('-');
            match &mut f.value {
                Value::Int { value, .. } => {
                    let d = delta.parse::<i64>().map_err(io::Error::other)?;
                    *value = if subtract {
                        value.checked_sub(d)
                    } else {
                        value.checked_add(d)
                    }
                    .ok_or_else(|| io::Error::other("Integer overflow"))?;
                    return Ok(());
                }
                Value::Number(value) => {
                    let d = delta.parse::<f64>().map_err(io::Error::other)?;
                    *value += if subtract { -d } else { d };
                    return Ok(());
                }
                _ => {}
            }
        }
        let number = || {
            self.text
                .parse::<f64>()
                .map_err(io::Error::other)
                .and_then(|n| {
                    if n.is_finite() {
                        Ok(n)
                    } else {
                        Err(io::Error::other("Expected finite number"))
                    }
                })
        };
        match &self.row {
            Row::Key(..) | Row::Element(..) => return collections::edit(e, &self.row, &self.text),
            Row::Visit(_)
            | Row::Layers(..)
            | Row::Info
            | Row::Resource(..)
            | Row::Transform
            | Row::Group(..)
            | Row::Component(_)
            | Row::Remove(_)
            | Row::Add
            | Row::Template(_) => {
                return Err(stale());
            }
            Row::Axis(i) => {
                let t = &mut e.transform;
                let n = number()? as f32;
                let j = i % 3;
                match i / 3 {
                    0 => t.translation[j] = n,
                    1 => {
                        let (x, y, z) = t.rotation.to_euler(EulerRot::XYZ);
                        let mut a = [x, y, z];
                        a[j] = n.to_radians();
                        t.rotation = Quat::from_euler(EulerRot::XYZ, a[0], a[1], a[2])
                    }
                    _ => t.scale[j] = n,
                }
            }
            Row::Field(c, k) => {
                let f = field_mut(e, c, k)?;
                let integer = f.integer();
                match &mut f.value {
                    Value::Vec2(v) => *v.get_mut(self.axis).ok_or_else(stale)? = number()? as f32,
                    Value::Vec3(v) => *v.get_mut(self.axis).ok_or_else(stale)? = number()? as f32,
                    Value::Color(v) => *v = parse_color(&self.text)?,
                    Value::Asset { path, .. } => *path = self.text.replace('\\', "/"),
                    Value::Int { value, .. } => {
                        *value = match self.text.parse::<i64>() {
                            Ok(n) => n,
                            Err(_) => {
                                let n = number()?.round();
                                if n < i64::MIN as f64 || n >= -(i64::MIN as f64) {
                                    return Err(io::Error::other("Integer out of range"));
                                }
                                n as i64
                            }
                        }
                    }
                    Value::Number(v) if integer => *v = number()?.round(),
                    Value::Text(v) => v.clone_from(&self.text),
                    Value::Number(v) => *v = number()?,
                    _ => return Err(stale()),
                }
            }
        }
        Ok(())
    }
}

pub(super) const SPLIT: f32 = 119.;
const CELL: f32 = 69.;
const DIM: [f32; 4] = [0.64, 0.71, 0.81, 1.];
pub(super) fn axis_at(x: f32, n: usize) -> usize {
    (((x - SPLIT) / CELL) as usize).min(n - 1)
}
fn axes(e: &Entity, i: usize) -> Vec3 {
    match i / 3 {
        0 => e.transform.translation,
        1 => {
            let (x, y, z) = e.transform.rotation.to_euler(EulerRot::XYZ);
            Vec3::new(x, y, z) * 180. / std::f32::consts::PI
        }
        _ => e.transform.scale,
    }
}
impl Row {
    fn star(&self, e: &Entity) -> bool {
        if let Row::Axis(i) = self {
            return (0..3).any(|j| Row::Axis(i / 3 * 3 + j).overridden(e));
        }
        self.overridden(e)
    }
}
#[derive(Default)]
pub(super) struct InspectorState {
    presets: std::collections::BTreeMap<String, ComponentPreset>,
    pub(super) filter: String,
    pub(super) filtering: bool,
    pub(super) select_query: bool,
    pub(super) changed_only: bool,
    pub(super) keying: bool,
    key: Option<Target>,
    fold_transform: bool,
    expanded_layers: std::collections::BTreeSet<(String, String)>,
    comparison_revision: Option<u64>,
    compared_ids: Vec<String>,
    pub(super) collection_flags: std::collections::BTreeMap<(String, String), (bool, bool)>,
    dictionary_pages: std::collections::BTreeMap<(String, String), collections::PageAnchor>,
    pages: std::collections::BTreeMap<(String, String), usize>,
    collapsed: std::collections::BTreeSet<(String, String)>,
    pub(super) reorder: Option<Row>,
    // Array indices are not stable across structural operations.
    array_generation: std::collections::BTreeMap<(String, String, String), u64>,
    slot_edits: std::collections::BTreeMap<u64, (u64, u64)>,
    history_generation: u64,
    pub(super) reorder_original: Option<Document>,
    copy_job: Option<resources::CopyJob>,
    expanded_asset: Option<Row>,
    usage_cache: Option<(u64, String, String)>,
    favorites: std::collections::BTreeSet<(String, String)>,
    workspace: Option<std::path::PathBuf>,
    pub(super) offsets: std::collections::BTreeMap<String, usize>,
    pub(super) displayed: Option<String>,
    pub(super) history_list: bool,
    pub(super) history_cursor: Option<usize>,
    pub(super) source: Option<String>,
    pub(super) visits: Vec<String>,
    index: usize,
    pub(super) menu: Option<(Row, f32)>,
    picker: Option<Picker>,
    choice: Option<ChoicePopup>,
    closing_picker: bool,
    recent: Vec<[f32; 4]>,
    pub(super) material_picker: Option<([f32; 4], f32)>,
    bitmap: Option<([u8; 4], f32)>,
    icons: bool,
    colors: Vec<[u8; 4]>,
}
impl InspectorState {
    fn prune_visits(&mut self, s: &dyn SceneAdapter) {
        let mut kept = 0;
        let mut pos = 0;
        self.visits.retain(|id| {
            let live = s.inspect(id).is_some();
            if live && pos <= self.index {
                kept += 1usize;
            }
            if !live {
                self.offsets.remove(id);
            }
            pos += 1;
            live
        });
        self.index = kept.saturating_sub(1);
        if self.visits.len() < 2 && self.history_list {
            self.history_list = false;
            self.displayed = None;
        }
    }
    fn visit(&mut self, id: &str) {
        if self.visits.get(self.index).is_some_and(|v| v == id) {
            return;
        }
        self.visits.truncate(self.index + 1);
        self.offsets.retain(|key, _| self.visits.contains(key));
        if self.visits.len() == 100 {
            let removed = self.visits.remove(0);
            if !self.visits.contains(&removed) {
                self.offsets.remove(&removed);
            }
        }
        self.index = self.visits.len();
        self.visits.push(id.into());
    }
    pub(super) fn upload(&mut self, ui: &mut Ui, frame: &mut DevOverlay) {
        if let Some((color, hue)) = self
            .material_picker
            .take()
            .or_else(|| self.picker.as_ref().map(|p| (p.color, p.hsv[0])))
        {
            let key = (pixel([color[0], color[1], color[2], 1.]), hue);
            if self.bitmap != Some(key)
                && ui
                    .register_image("inspector/picker", [300, 264], &picker_bitmap(color, hue))
                    .is_ok()
            {
                self.bitmap = Some(key);
            }
        }
        if !self.icons {
            for (key, rows) in [
                (
                    "component",
                    [
                        0x780, 0x7ee, 0x7ee, 0x7ee, 0x7ee, 0, 0, 0x77e, 0x77e, 0x77e, 0x77e, 0,
                    ],
                ),
                (
                    "transform",
                    [
                        0x060, 0x0f0, 0x1f8, 0x060, 0x060, 0x462, 0xfff, 0x462, 0x060, 0x1f8,
                        0x0f0, 0x060,
                    ],
                ),
                (
                    "key",
                    [
                        0x0e0, 0x1f0, 0x318, 0x318, 0x1f0, 0xe0, 0xc0, 0xc0, 0xf0, 0xc0, 0xf0, 0xc0,
                    ],
                ),
                (
                    "search",
                    [
                        0x3c0, 0x7e0, 0xc30, 0xc30, 0xc30, 0xc30, 0x7e0, 0x3f0, 0x018, 0x00c,
                        0x006, 0x003,
                    ],
                ),
                (
                    "down",
                    [0u16, 0, 0, 0, 0x603, 0x306, 0x18c, 0xd8, 0x70, 0x20, 0, 0],
                ),
                (
                    "reset",
                    [
                        0, 0x100, 0x300, 0x7fc, 0xffe, 0x703, 0x303, 0x103, 0x006, 0x07e, 0x07c, 0,
                    ],
                ),
            ] {
                let mut bytes = Vec::new();
                for row in rows {
                    for bit in (0..12).rev() {
                        bytes.extend(if row & (1 << bit) == 0 {
                            [0; 4]
                        } else {
                            [166, 211, 234, 255]
                        });
                    }
                }
                if ui
                    .register_image(&format!("inspector/{key}"), [12, 12], &bytes)
                    .is_err()
                {
                    return;
                }
            }
            self.icons = true;
        }
        let mut i = 0;
        for (_, key) in &mut frame.images {
            let Some(code) = key.strip_prefix("inspector/rgba/") else {
                continue;
            };
            let color = u32::from_str_radix(code, 16).unwrap().to_be_bytes();
            *key = format!("inspector/fill/{i}");
            if self.colors.get(i) != Some(&color) {
                if ui.register_image(key, [1, 1], &color).is_err() {
                    continue;
                }
                if i == self.colors.len() {
                    self.colors.push(color)
                } else {
                    self.colors[i] = color
                }
            }
            i += 1;
        }
    }
}
impl Editor {
    pub(super) fn history_key(
        &mut self,
        s: &mut dyn SceneAdapter,
        action: Option<Action>,
    ) -> io::Result<()> {
        let n = self.inspector.visits.len();
        let cursor = self.inspector.history_cursor.get_or_insert(self.scroll);
        match action {
            Some(Action::Up) => *cursor = cursor.saturating_sub(1),
            Some(Action::Down) => *cursor = (*cursor + 1).min(n.saturating_sub(1)),
            Some(Action::Confirm) => {
                if let Some(index) = n.checked_sub(*cursor + 1) {
                    self.press_at(s, Row::Visit(index), 0., 0., 0.)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn inspector_header(&mut self, s: &dyn SceneAdapter, p: Vec2) {
        if p.y < 54. && p.x >= 224. && self.inspector.visits.len() > 1 {
            self.inspector.history_list = !self.inspector.history_list;
            self.inspector.history_cursor = None;
            self.inspector.displayed = None;
            self.scroll = 0;
            return;
        }
        if self.inspector.history_list {
            self.inspector.history_list = false;
            self.inspector.displayed = None;
        }
        if p.y >= 54. {
            if p.x >= 241. && p.x < 294. {
                self.inspector.changed_only ^= true;
                self.scroll = 0;
                return;
            }
            self.inspector.select_query = false;
            self.inspector.filtering = true;
            if p.x > 296. {
                self.inspector.filter.clear();
            }
        } else if p.x < 64. {
            let step = if p.x < 34. { -1 } else { 1 };
            let mut i = self.inspector.index;
            for _ in 0..self.inspector.visits.len() {
                let Some(next) = i.checked_add_signed(step) else {
                    break;
                };
                i = next;
                let Some(id) = self.inspector.visits.get(i) else {
                    break;
                };
                if s.inspect(id).is_some() {
                    self.inspector.index = i;
                    self.select_many([id.clone()]);
                    self.follow_selection(s);
                    break;
                }
            }
        }
    }
}
fn caption(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    format!(
        "{}{}",
        first.to_uppercase(),
        chars.as_str().replace('_', " ")
    )
}
fn tail(text: &str, n: usize) -> String {
    text.chars()
        .skip(text.chars().count().saturating_sub(n))
        .collect()
}
// The hover readout and edit buffer retain the round-trip representation.
fn axis_digits(n: f32) -> String {
    let exact = compact_float(n);
    if exact.len() <= 6 {
        return exact;
    }
    for places in (0..=4).rev() {
        let text = format!("{n:.places$}");
        if text.len() <= 6 && text.parse::<f32>().is_ok_and(|v| v != 0.) && n.abs() >= 0.001 {
            return text;
        }
    }
    format!("{n:.1e}")
}
fn compact_float(n: f32) -> String {
    let plain = (n + 0.).to_string();
    if plain.len() > 22 {
        format!("{n:e}")
    } else {
        plain
    }
}
fn precise(n: f64) -> String {
    let plain = n.to_string();
    if plain.len() > 24 {
        format!("{n:e}")
    } else {
        plain
    }
}
fn short(text: &str, n: usize) -> String {
    if text.chars().count() <= n {
        text.into()
    } else {
        format!("{}…", text.chars().take(n - 1).collect::<String>())
    }
}

// Property panels use the same image keys and checkbox geometry as the scene inspector.
fn checkbox(mut fill: impl FnMut(f32, f32, f32, f32, u32), x: f32, y: f32, checked: Option<bool>) {
    fill(x + 7., y + 2., 17., 17., 0x52647aff);
    fill(x + 9., y + 4., 13., 13., 0x11151cff);
    match checked {
        None => fill(x + 11., y + 9., 9., 3., 0x40dbffff),
        Some(true) => fill(x + 11., y + 6., 9., 9., 0x40dbffff),
        _ => {}
    }
}

impl PanelCx<'_> {
    /// Draw a highlighted group header at the supplied panel bounds.
    pub fn inspector_section(&mut self, b: Bounds, title: &str) {
        self.frame.images.push((
            Rect::new(
                Vec2::new(b.x + 8., b.y - 2.),
                Vec2::new((b.width - 16.).max(1.), 25.),
            ),
            "inspector/rgba/243445ff".into(),
        ));
        self.frame
            .labels
            .push((Vec2::new(b.x + 16., b.y), short(title, 30), ACCENT));
    }

    /// Draw an accessible property row. No interaction yields `None`, activation yields
    /// `Some(None)` and an edit carries the replacement text.
    pub fn inspector_field(
        &mut self,
        b: Bounds,
        owner: &str,
        title: &str,
        value: &str,
        kind: crate::ui::accessibility::FieldKind,
        active: bool,
    ) -> Option<Option<String>> {
        use crate::ui::accessibility::FieldKind;
        let x = b.x + SPLIT;
        let y = b.y;
        let hover = self.cursor.is_some_and(|p| {
            (x..b.x + b.width - 8.).contains(&p.x) && (y - 2. ..y + 23.).contains(&p.y)
        });
        let mut fill = |x, y, w, h, c: u32| {
            self.frame.images.push((
                Rect::new(Vec2::new(x, y), Vec2::new(w, h)),
                format!("inspector/rgba/{c:08x}"),
            ))
        };
        let w = (b.width - SPLIT - 12.).max(1.);
        if active || hover {
            fill(x - 1., y - 3., w + 2., 27., 0x40dbffff);
        }
        fill(
            x,
            y - 2.,
            w,
            25.,
            if hover { 0x243445ff } else { 0x11151cff },
        );
        let toggle = kind == FieldKind::Toggle;
        if toggle {
            checkbox(fill, x, y, Some(value == "On"));
        }
        self.frame
            .labels
            .push((Vec2::new(b.x + 16., y), title.into(), INK));
        self.frame.labels.push((
            Vec2::new(x + if toggle { 32. } else { 7. }, y),
            short(value, ((w / 9.) as usize).max(1)),
            INK,
        ));
        self.editor
            .dock_field(
                owner,
                title.into(),
                if toggle {
                    (value == "On").to_string()
                } else {
                    value.into()
                },
                kind,
                Bounds {
                    x,
                    y,
                    width: w,
                    height: 25.,
                },
            )
            .or_else(|| (hover && self.pressed).then_some(None))
    }
}

pub(super) struct Inspector;
pub(super) struct InspectorFrame<'a> {
    pub(super) now: f64,
    pub(super) editor: &'a Editor,
    pub(super) s: &'a dyn SceneAdapter,
    pub(super) frame: &'a mut DevOverlay,
    pub(super) rows: Vec<(Row, String, String)>,
    pub(super) cursor: Option<Vec2>,
    pub(super) count: usize,
}
impl EditorPanel<InspectorFrame<'_>> for Inspector {
    fn dock(&self) -> Dock {
        Dock::Right
    }
    fn extent(&self) -> f32 {
        WIDTH
    }
    fn show(&mut self, cx: &mut InspectorFrame<'_>, bounds: Bounds) {
        let editor = cx.editor;
        let s = cx.s;
        let frame = &mut cx.frame;
        let rows = std::mem::take(&mut cx.rows);
        let count = cx.count;
        let cursor = cx.cursor;
        let left = bounds.x;
        let size = Vec2::new(bounds.width, bounds.height + 28.);
        let panel = cursor.is_some_and(|p| p.x >= left);
        frame.panels.push(Rect::new(
            Vec2::new(left, 14.),
            Vec2::new(WIDTH, size.y - 28.),
        ));
        let mut label = |x: f32, y: f32, text: String, color| {
            frame.labels.push((Vec2::new(left + x, y), text, color))
        };
        let state = &editor.inspector;
        let selected = editor.selected.as_deref().and_then(|id| placed_view(s, id));
        let others: Vec<_> = editor
            .others
            .iter()
            .filter_map(|id| placed_view(s, id))
            .collect();
        let mut image = |x, y, w, h, key: String| {
            frame
                .images
                .push((Rect::new(Vec2::new(left + x, y), Vec2::new(w, h)), key))
        };
        label(
            16.,
            26.,
            "‹".into(),
            if state.index > 0 { INK } else { DIM },
        );
        label(
            43.,
            26.,
            "›".into(),
            if state.index + 1 < state.visits.len() {
                INK
            } else {
                DIM
            },
        );
        if let Some(id) = &editor.selected {
            let icon = match &selected {
                None => IconKind::Group,
                Some(e) if e.prefab.is_some() => IconKind::Prefab,
                Some(e) => editor.icon_kind.map_or(IconKind::Entity, |f| f(id, e)),
            };
            image(72., 28., 16., 16., format!("editor/tree/{icon:?}"));
            label(98., 26., short(id.rsplit('/').next().unwrap(), 15), INK);
            if state.visits.len() > 1 {
                image(308., 31., 12., 12., "inspector/down".into());
            }
            if others.is_empty() && state.visits.len() > 1 {
                label(
                    234.,
                    26.,
                    format!("{}/{}", state.index + 1, state.visits.len()),
                    DIM,
                );
            }
            if !others.is_empty() {
                label(225., 26., format!("{} picked", others.len() + 1), ACCENT);
            }
        } else {
            label(72., 26., "Pick an object".into(), DIM);
        }
        let mut fill =
            |x, y, w, h, color: u32| image(x, y, w, h, format!("inspector/rgba/{color:08x}"));
        let mut icons = Vec::new();
        #[cfg(not(target_arch = "wasm32"))]
        let mut icon_images = Vec::new();
        let mut icon = |x, y, key: &str| {
            icons.push((
                Rect::new(Vec2::new(left + x, y + 5.), Vec2::splat(12.)),
                format!("inspector/{key}"),
            ))
        };
        let field = 0x222c3aff;
        let focus = 0x294861ff;
        fill(
            10.,
            54.,
            316.,
            29.,
            if state.filtering { focus } else { field },
        );
        label(
            19.,
            58.,
            if state.filtering && state.select_query {
                format!("[{}]", tail(&state.filter, 18))
            } else if state.filtering {
                format!("{}_", tail(&state.filter, 20))
            } else if state.filter.is_empty() {
                "Filter label or path".into()
            } else {
                tail(&state.filter, 20)
            },
            if state.filtering { INK } else { DIM },
        );
        fill(
            241.,
            54.,
            52.,
            29.,
            if state.changed_only {
                focus
            } else {
                0x182230ff
            },
        );
        label(
            247.,
            58.,
            "Diff".into(),
            if state.changed_only { ACCENT } else { INK },
        );
        if !state.filter.is_empty() {
            label(305., 58., "×".into(), INK);
        } else {
            icon(301., 58., "search");
        }
        if let Some(p) = &state.picker {
            p.paint(frame, left, &state.recent);
            if !editor.status.is_empty() {
                frame.labels.push((
                    Vec2::new(left + 16., 526.),
                    short(&editor.status, 30),
                    ACCENT,
                ));
            }
            return;
        }
        let mut invalid = Vec::new();
        for (id, entity) in editor
            .selected
            .iter()
            .chain(&editor.others)
            .zip(selected.iter().chain(&others))
        {
            for (component, fields) in &entity.components {
                for (key, field) in fields {
                    if !field.valid() {
                        invalid.push((id, component, key));
                    }
                }
            }
        }
        let mut issue = invalid.first();
        let mut preview = None;
        let mut readout = None;
        let mut transform_hint = false;
        let precision_top = 104. + rows.len().saturating_sub(editor.scroll).min(count) as f32 * ROW;
        let mut precision = Vec::new();
        let mut option_name = None;
        if let Some(popup) = &state.choice {
            fill(10., popup.top, 316., ROW, focus);
            label(
                18.,
                popup.top + 2.,
                format!("Search  {}_", tail(&popup.query, 21)),
                INK,
            );
            if popup.matches().next().is_none() {
                label(18., popup.top + 2. + ROW, "No matches".into(), DIM);
            }
            let total = popup.matches().count();
            for (index, item) in popup.matches().enumerate().skip(popup.start()).take(6) {
                let y = popup.top + (index - popup.start() + 1) as f32 * ROW;
                let over = cursor.is_some_and(|p| panel && (y..y + ROW).contains(&p.y));
                if (over || index == popup.cursor && option_name.is_none())
                    && item.chars().count() > 30
                {
                    option_name = Some(item);
                }
                fill(
                    10.,
                    y,
                    316.,
                    ROW,
                    if over || index == popup.cursor {
                        focus
                    } else {
                        field
                    },
                );
                label(
                    22.,
                    y + 2.,
                    if item.is_empty() {
                        "(None)".into()
                    } else {
                        short(item, 30)
                    },
                    if index == popup.cursor { ACCENT } else { INK },
                );
            }
            if total > 6 {
                let step = ROW * 6. / total as f32;
                fill(
                    321.,
                    popup.top + ROW + popup.start() as f32 * step,
                    3.,
                    step * 6.,
                    0x82c3deff,
                );
            }
        }
        let total = rows.len();
        if total == 0 && selected.is_some() {
            label(16., 94., "No matching properties".into(), DIM);
        }
        if total > count {
            let h = count as f32 * ROW / total as f32;
            fill(
                329.,
                92. + editor.scroll as f32 * h,
                3.,
                count as f32 * h,
                0x586e87ff,
            );
        }
        for (i, (row, name, value)) in rows.into_iter().skip(editor.scroll).take(count).enumerate()
        {
            let y = 94. + i as f32 * ROW;
            if let Row::Field(c, k) = &row
                && editor.widgets.owns(c, k)
                && !state.picking()
                && !state.choosing()
                && state.menu.is_none()
            {
                continue;
            }
            if state
                .choice
                .as_ref()
                .is_some_and(|popup| (popup.top..popup.top + ROW * popup.height()).contains(&y))
            {
                continue;
            }
            if state
                .menu
                .as_ref()
                .is_some_and(|(_, top)| y + ROW > *top && y < *top + 5. * ROW)
            {
                continue;
            }
            let hover = cursor.is_some_and(|p| panel && p.y >= y - 2. && p.y < y + ROW - 2.);
            if let Row::Layers(c, k, line) = &row {
                if *line == 0 {
                    label(18., y, caption(k), INK);
                    let field = Row::Field(c.clone(), k.clone());
                    if selected
                        .iter()
                        .chain(&others)
                        .any(|o| editor.changed_row(o, &field))
                    {
                        icon(78., y, "reset");
                    }
                    if state.favorites.contains(&(c.clone(), k.clone())) {
                        fill(10., y, 3., 21., 0x40dbffff);
                    }
                    if hover && cursor.is_some_and(|p| p.x - left >= 278.) {
                        readout = Some("Toggle layers 17–32".into());
                    }
                    let toggle = if state.expanded_layers.contains(&(c.clone(), k.clone())) {
                        "−"
                    } else {
                        "..."
                    };
                    for (x, w, title) in LAYER_ACTIONS.into_iter().chain([(278., 46., toggle)]) {
                        let over =
                            hover && cursor.is_some_and(|p| (x..x + w).contains(&(p.x - left)));
                        fill(
                            x,
                            y - 1.,
                            w - 3.,
                            ROW - 3.,
                            if over { focus } else { 0x293e54ff },
                        );
                        label(x + 6., y, title.into(), ACCENT);
                    }
                } else if let Some(bits) = selected.as_ref().and_then(|e| layer_bits(e, c, k)) {
                    let mixed = others
                        .iter()
                        .filter_map(|e| layer_bits(e, c, k))
                        .fold(0, |mask, n| mask | (bits ^ n));
                    for col in 0..8 {
                        let bit = (line - 1) * 8 + col;
                        let x = 12. + 39. * col as f32;
                        let over =
                            hover && cursor.is_some_and(|p| (x..x + 39.).contains(&(p.x - left)));
                        let on = bits & (1 << bit) != 0;
                        let bg = if mixed & (1 << bit) != 0 {
                            0x815f30ff
                        } else if on {
                            0x116689ff
                        } else {
                            0x243548ff
                        };
                        fill(x, y - 1., if col == 3 { 33. } else { 36. }, ROW - 3., bg);
                        if over {
                            readout =
                                Some(format!("Layer {}  bit {}  {}", bit + 1, bit, 1u32 << bit));
                            fill(x, y + ROW - 6., 36., 2., 0x56dfffff);
                        }
                        label(
                            x + if bit < 9 { 13. } else { 8. },
                            y,
                            (bit + 1).to_string(),
                            if on || over || mixed & (1 << bit) != 0 {
                                INK
                            } else {
                                DIM
                            },
                        );
                    }
                }
                continue;
            }
            let color = if hover
                || (editor.warning_focus.as_ref() == Some(&row)
                    && selected
                        .as_ref()
                        .is_some_and(|e| editor.accept.is_some_and(|accept| !accept(e))))
            {
                ACCENT
            } else {
                INK
            };
            let filtered = state.changed_only || !state.filter.trim().is_empty();
            if matches!(row, Row::Transform | Row::Component(_)) {
                let folded = match &row {
                    Row::Component(c) => editor.folded_components.contains(c),
                    _ => state.fold_transform,
                };
                fill(
                    10.,
                    y - 2.,
                    316.,
                    25.,
                    if hover { focus } else { 0x293e54ff },
                );
                if folded && !filtered {
                    label(18., y, "›".into(), INK);
                } else {
                    icon(17., y, "down");
                }
                icon(
                    39.,
                    y,
                    if matches!(row, Row::Transform) {
                        "transform"
                    } else {
                        "component"
                    },
                );
                let errors = invalid.iter().filter(|(_, c, _)| **c == name).count();
                if errors > 0 && hover {
                    issue = invalid.iter().find(|(_, c, _)| **c == name);
                }
                label(61., y, short(&name, if errors == 0 { 22 } else { 14 }), INK);
                if errors > 0 {
                    label(212., y, format!("{errors} err"), AXES[0]);
                }
                if matches!(row, Row::Transform) && name != "Transform" {
                    label(212., y, "Ctrl+click".into(), ACCENT);
                    transform_hint =
                        hover && matches!(name.as_str(), "Transform · Local" | "Transform · World");
                }
                if matches!(row, Row::Component(_)) {
                    label(303., y, "×".into(), INK);
                }
                continue;
            }
            if let Row::Group(c, k) = row {
                let indent = 12. * k.matches('.').count().min(4) as f32;
                let error = invalid.iter().find(|(_, component, key)| {
                    **component == c
                        && key
                            .strip_prefix(&k)
                            .is_some_and(|suffix| suffix.starts_with('.'))
                });
                let color = if error.is_some() {
                    if hover {
                        issue = error;
                    }
                    AXES[0]
                } else {
                    color
                };
                let open = filtered || editor.groups.contains(&(c, k));
                fill(
                    10. + indent,
                    y - 2.,
                    316. - indent,
                    25.,
                    if hover { focus } else { 0x1e3041ff },
                );
                if open {
                    icon(17. + indent, y, "down");
                } else {
                    label(18. + indent, y, "›".into(), DIM);
                }
                label(
                    36. + indent,
                    y,
                    short(&caption(name.rsplit('.').next().unwrap()), 22),
                    color,
                );
                continue;
            }
            if let Row::Key(c, k, key, _) = &row {
                let active = editor.entry.as_ref().and_then(|a| match &a.row {
                    Row::Key(d, l, b, rename) if d == c && k == l && b == key => {
                        Some((*rename, format!("{}_", a.text)))
                    }
                    _ => None,
                });
                fill(12., y - 2., 103., 25., field);
                fill(SPLIT, y - 2., 173., 25., field);
                label(
                    17.,
                    y,
                    short(
                        if let Some((true, t)) = &active {
                            t
                        } else {
                            &name
                        },
                        9,
                    ),
                    ACCENT,
                );
                label(
                    SPLIT + 5.,
                    y,
                    short(
                        if let Some((false, t)) = &active {
                            t
                        } else {
                            &value
                        },
                        16,
                    ),
                    INK,
                );
                label(304., y, "×".into(), INK);
                continue;
            }
            if matches!(row, Row::Element(..)) {
                fill(SPLIT, y - 2., 145., 25., if hover { focus } else { field });
                if hover
                    && let (Some(Row::Element(c, k, i)), Row::Element(d, l, j)) =
                        (&state.reorder, &row)
                    && c == d
                    && k == l
                    && i != j
                {
                    fill(
                        12.,
                        if j > i { y + 22. } else { y - 3. },
                        310.,
                        3.,
                        0x40dbffff,
                    );
                }
                label(
                    16.,
                    y,
                    name,
                    if state.reorder.as_ref() == Some(&row) {
                        ACCENT
                    } else {
                        INK
                    },
                );
                let text = editor
                    .entry
                    .as_ref()
                    .filter(|a| a.row == row)
                    .map_or(value, |a| format!("{}_", a.text));
                label(SPLIT + 6., y, short(&text, 13), INK);
                fill(268., y - 2., 26., 25., field);
                fill(298., y - 2., 26., 25., field);
                label(276., y, "+".into(), ACCENT);
                label(306., y, "×".into(), INK);
                continue;
            }
            if let Row::Visit(index) = row {
                let hover = hover || state.history_cursor == Some(i + editor.scroll);
                fill(12., y - 2., 311., 25., if hover { focus } else { field });
                label(16., y, format!("{}", index + 1), DIM);
                label(
                    56.,
                    y,
                    short(&name, 28),
                    if index == state.index { ACCENT } else { INK },
                );
                continue;
            }
            if matches!(row, Row::Info) {
                label(16., y, name, DIM);
                continue;
            }
            if matches!(row, Row::Resource(..)) {
                fill(207., y - 2., 117., 25., focus);
                label(16., y, name, ACCENT);
                label(216., y, value, INK);
                continue;
            }
            if !matches!(row, Row::Axis(_) | Row::Field(..)) {
                label(16., y, short(&name, 23), color);
                label(218., y, value, DIM);
                continue;
            }
            let Some(e) = &selected else { continue };
            let f = match &row {
                Row::Field(c, k) => Some(&e.components[c][k]),
                _ => None,
            };
            let unit = match row {
                Row::Axis(0) => "m",
                Row::Axis(3) => "°",
                Row::Axis(6) => "×",
                _ => f.and_then(|f| f.kind.unit.as_deref()).unwrap_or(""),
            };
            let active = editor.entry.as_ref().filter(|a| match (&a.row, &row) {
                (Row::Axis(j), Row::Axis(i)) => j / 3 == i / 3,
                _ => a.row == row,
            });
            let title = name
                .trim_start_matches([' ', '*'])
                .rsplit('.')
                .next()
                .unwrap();
            let title = if matches!(&row,Row::Field(c,k) if c=="Joint" && k=="constraint") {
                "Type"
            } else {
                title
            };
            let keyed = state.keying
                && key_target(&row, editor.selected.as_deref().unwrap_or_default(), e).is_some();
            if keyed {
                icon(6., y, "key");
            }
            let pinned =
                matches!(&row,Row::Field(c,k) if state.favorites.contains(&(c.clone(),k.clone())));

            if pinned {
                fill(10., y, 3., 21., 0x40dbffff);
            }
            let color = if let Row::Field(c, k) = &row
                && let Some(error) = invalid
                    .iter()
                    .find(|(_, component, key)| *component == c && *key == k)
            {
                if hover {
                    issue = Some(error);
                }
                AXES[0]
            } else {
                color
            };
            let depth = if pinned {
                0
            } else {
                name.matches('.').count().min(4)
            };
            let title_x = (if keyed { 26. } else { 16. }) + 12. * depth as f32;
            if let Row::Field(c, k) = &row
                && !editor.property_tools.is_empty()
                && let Some(tool) = editor.property_tools.get(&(c.clone(), k.clone()))
            {
                label(
                    if keyed { 26. } else { 16. },
                    y,
                    if tool.decrease.is_some() {
                        format!("- {} +", short(title, 5))
                    } else {
                        short(&tool.label, 8)
                    },
                    ACCENT,
                );
            } else if let Row::Field(component, key) = &row
                && component == "GI Volume"
                && key.len() > 9
            {
                let end = if editor.changed_row(e, &row) {
                    94.
                } else {
                    SPLIT - 4.
                };
                frame.fitted_values.push((
                    Vec2::new(left + title_x, y),
                    caption(key),
                    color,
                    end - title_x,
                ));
            } else {
                label(
                    title_x,
                    y,
                    short(&caption(title), 9 - depth - usize::from(keyed)),
                    color,
                );
            }
            if name.starts_with('*') {
                label(89., y, "*".into(), ACCENT);
            }
            let cached = match &row {
                Row::Field(c, k) => state.collection_flags.get(&(c.clone(), k.clone())),
                _ => None,
            };
            if cached.map_or_else(
                || {
                    std::iter::once(e)
                        .chain(&others)
                        .any(|o| editor.changed_row(o, &row))
                },
                |flags| flags.1,
            ) {
                icon(100., y, "reset");
                if hover && cursor.is_some_and(|p| (94. ..SPLIT).contains(&(p.x - left))) {
                    let mut targets = Vec::new();
                    for (id, o) in editor
                        .selected
                        .iter()
                        .chain(&editor.others)
                        .zip(std::iter::once(e).chain(&others))
                    {
                        if editor.changed_row(o, &row) {
                            let target = editor.reset_preview(o, &row);
                            targets.push(if others.is_empty() {
                                target
                            } else {
                                format!("{id}  {target}")
                            });
                        }
                    }
                    let mut text = targets.join("\n");
                    if row.overridden(e) {
                        text.push_str("\nCtrl+click to revert override");
                        #[cfg(not(target_arch = "wasm32"))]
                        if others.is_empty() {
                            if let Some(link) = &e.prefab {
                                let linked = s
                                    .ids()
                                    .into_iter()
                                    .filter(|id| {
                                        s.read(id).and_then(|node| node.prefab).is_some_and(|p| {
                                            p.file == link.file && p.child == link.child
                                        })
                                    })
                                    .count();
                                text.push_str(&format!("\n{linked} linked in this scene"));
                            }
                            text.push_str("\nCtrl+Shift+click to apply");
                        }
                    }
                    preview = Some(text);
                }
            }
            let track = shared_track(&row, f, others.iter().map(|o| o.as_ref()));
            let transform = if let Row::Axis(i) = row {
                Some(axes(e, i).to_array())
            } else {
                None
            };
            if let Some(v) = transform
                .as_ref()
                .map(|v| v.as_slice())
                .or_else(|| f.and_then(|f| vector(&f.value)))
            {
                if let Some(a) = active {
                    let axis = match a.row {
                        Row::Axis(i) => i % 3,
                        _ => a.axis,
                    };
                    fill(SPLIT, y - 2., CELL * 3. - 2., 25., focus);
                    label(SPLIT + 4., y, ["X", "Y", "Z"][axis].into(), AXES[axis]);
                    frame.fitted_values.push((
                        Vec2::new(left + SPLIT + 22., y),
                        format!("{}_", a.text),
                        INK,
                        CELL * 3. - 26.,
                    ));
                    continue;
                }
                for (j, n) in v.iter().enumerate() {
                    let x = SPLIT + j as f32 * CELL;
                    let editing = active.filter(|a| match a.row {
                        Row::Axis(i) => i % 3 == j,
                        _ => a.axis == j,
                    });
                    axis_well(
                        &mut fill,
                        &mut label,
                        x,
                        y,
                        CELL - 2.,
                        j,
                        editing.is_some()
                            || hover
                                && cursor.is_some_and(|p| (x..x + CELL).contains(&(p.x - left))),
                    );
                    let mixed = others.iter().any(|o| match &row {
                        Row::Axis(i) => axes(o, *i)[j] != *n,
                        Row::Field(c, k) => vector(&o.components[c][k].value).unwrap()[j] != *n,
                        _ => false,
                    });
                    if hover && cursor.is_some_and(|p| (x..x + CELL).contains(&(p.x - left))) {
                        let v = if mixed {
                            "Mixed".into()
                        } else {
                            compact_float(*n)
                        };
                        readout = Some(format!("{}  {v} {unit}", ["X", "Y", "Z"][j]));
                    }
                    if track
                        && !mixed
                        && let Some(w) = range_width(f, f64::from(*n), CELL - 2.)
                    {
                        fill(x, y - 2., w, 25., 0x245674ff);
                    }
                    let text = if mixed {
                        "Mix".into()
                    } else {
                        let digits = compact_float(*n);
                        if transform.is_some() && digits.len() > 5 {
                            precision.push((
                                format!("{} {}", caption(title), ["X", "Y", "Z"][j]),
                                format!("{digits} {unit}"),
                            ));
                        }
                        if transform.is_some() {
                            format!("{}{}", axis_digits(*n), short(unit, 2))
                        } else {
                            format!("{digits}{}", short(unit, 2))
                        }
                    };
                    frame
                        .fitted_values
                        .push((Vec2::new(left + x + 16., y), text, INK, CELL - 20.));
                }
                continue;
            }
            fill(
                SPLIT,
                y - 2.,
                205.,
                25.,
                if active.is_some() { focus } else { field },
            );
            let Some(f) = f else { continue };
            if let Row::Field(c, k) = &row
                && let Some(len) = collections::size(&f.value)
            {
                let key = (c.clone(), k.clone());
                let page = state
                    .pages
                    .get(&key)
                    .copied()
                    .unwrap_or_default()
                    .min(len.saturating_sub(1) / collections::PAGE);
                let folded = state.collapsed.contains(&key);
                let summary = if others.is_empty() {
                    format!("{}  {len}", if folded { "›" } else { "−" })
                } else {
                    "Select one".into()
                };
                label(125., y, summary, INK);
                if others.is_empty() {
                    if len > collections::PAGE {
                        label(204., y, "‹".into(), if page > 0 { ACCENT } else { DIM });
                        label(222., y, short(&(page + 1).to_string(), 4), INK);
                        label(
                            269.,
                            y,
                            "›".into(),
                            if (page + 1) * collections::PAGE < len {
                                ACCENT
                            } else {
                                DIM
                            },
                        );
                    }
                    label(302., y, "+".into(), ACCENT);
                }
                continue;
            }
            if let Value::Color(rgba) = f.value
                && value != "—"
                && active.is_none()
            {
                if rgba[3] < 1. {
                    for i in 0..20 {
                        for j in 0..2 {
                            fill(
                                SPLIT + 4. + i as f32 * 9.85,
                                y + 1. + j as f32 * 9.5,
                                9.85,
                                9.5,
                                if (i + j) % 2 == 0 {
                                    0x999999ff
                                } else {
                                    0x555555ff
                                },
                            );
                        }
                    }
                }
                fill(SPLIT + 4., y + 1., 197., 19., swatch(rgba));
                continue;
            }
            match f.value {
                Value::Number(_) | Value::Int { .. } => {
                    let n = match f.value {
                        Value::Int { value, .. } => value as f64,
                        Value::Number(n) => n,
                        _ => unreachable!(),
                    };
                    if hover && value != "—" {
                        readout = Some(format!("{value} {unit}"));
                    }
                    if track
                        && value != "Mixed range"
                        && !value.contains("..")
                        && value != "—"
                        && let Some(w) = range_width(Some(f), n, 183.)
                    {
                        fill(SPLIT, y - 2., w, 25., 0x245674ff);
                    }
                    if track {
                        fill(SPLIT, y + 20., 183., 2., 0x52647aff);
                        if value != "—" {
                            let w = range_width(Some(f), n, 183.).unwrap_or_default();
                            if w > 0. {
                                fill(SPLIT, y + 20., w, 2., 0x48c5efff);
                            }
                            fill(SPLIT + w.min(180.), y + 16., 3., 7., 0xbbeeffff);
                        }
                    }
                    fill(
                        302.,
                        y - 2.,
                        22.,
                        25.,
                        if hover && cursor.is_some_and(|p| p.x - left >= 302.) {
                            focus
                        } else {
                            0x192331ff
                        },
                    );
                    for d in 0..3 {
                        let w = 3. + 2. * d as f32;
                        for sign in [-1., 1.] {
                            fill(
                                313. - w / 2.,
                                y + 10. + sign * (7. - d as f32 * 2.),
                                w,
                                2.,
                                0xb4c5daff,
                            );
                        }
                    }
                }
                Value::Asset { .. } => {
                    fill(295., y - 2., 29., 25., focus);
                    label(301., y, "…".into(), INK);
                    #[cfg(not(target_arch = "wasm32"))]
                    if let Value::Asset { path, .. } = &f.value {
                        if let Some(a) = active {
                            let tail: String = a
                                .text
                                .chars()
                                .rev()
                                .take(12)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect();
                            label(SPLIT + 5., y, format!("{tail}_"), INK);
                            label(260., y, "Tab".into(), ACCENT);
                            continue;
                        }
                        if value != "—"
                            && let Some(key) = editor.assets.thumbnails.get(path)
                        {
                            icon_images.push((
                                Rect::new(Vec2::new(left + SPLIT + 2., y - 1.), Vec2::splat(23.)),
                                key.clone(),
                            ));
                            label(SPLIT + 29., y, short(&value, 13), INK);
                            continue;
                        }
                    }
                }
                Value::Bool(checked) => {
                    checkbox(&mut fill, SPLIT, y, (value != "—").then_some(checked));
                    label(
                        SPLIT + 32.,
                        y,
                        if value == "—" {
                            "Mixed".into()
                        } else if checked {
                            "On".into()
                        } else {
                            "Off".into()
                        },
                        INK,
                    );
                    continue;
                }
                Value::Text(_) if f.node_component().is_some() => icon(302., y, "down"),
                Value::Choice { .. } => icon(302., y, "down"),
                _ => {}
            }
            label(
                SPLIT + 7.,
                y,
                active.map_or_else(
                    || short(&format!("{value} {unit}"), 16),
                    |a| format!("{}_", tail(&a.text, 15)),
                ),
                INK,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        icons.extend(icon_images);
        if let Some((row, top)) = &state.menu {
            let reset = selected
                .iter()
                .chain(&others)
                .any(|e| editor.changed_row(e, row));
            let scope = match row {
                Row::Axis(3..=5) => "rotation",
                Row::Axis(i) => ["X", "Y", "Z"][i % 3],
                _ => "value",
            };
            let mut copy = format!("Copy {scope}");
            if !others.is_empty()
                && let Some(id) = &editor.selected
            {
                copy.push_str(&format!(" from {}", tail(id, 14)));
            }
            let pin = match row {
                Row::Field(c, k) if state.favorites.contains(&(c.clone(), k.clone())) => {
                    "Unpin field"
                }
                Row::Field(..) => "Pin field",
                _ => "",
            };
            for (i, item) in [
                copy.as_str(),
                "Paste value",
                "Revert",
                "Copy JSON Pointer",
                pin,
            ]
            .into_iter()
            .enumerate()
            {
                if item.is_empty() {
                    continue;
                }
                let y = *top + ROW * i as f32;
                let disabled = i == 2 && !reset;
                let over = !disabled && cursor.is_some_and(|p| panel && p.y >= y && p.y < y + ROW);
                fill(10., y, 316., ROW, if over { focus } else { field });
                label(
                    24.,
                    y + 2.,
                    item.into(),
                    if disabled {
                        DIM
                    } else if over {
                        ACCENT
                    } else {
                        INK
                    },
                );
            }
        }
        // Keep full precision visible while scrubbing, even for narrow axis cells.
        if !precision.is_empty()
            && state.choice.is_none()
            && state.menu.is_none()
            && editor.entry.is_none()
        {
            let height = ROW * (precision.len() + 1) as f32;
            if precision_top + height < size.y - 140. {
                label(16., precision_top, "Transform values".into(), ACCENT);
                for (i, (axis, value)) in precision.iter().enumerate() {
                    let y = precision_top + (i + 1) as f32 * ROW;
                    label(16., y, axis.clone(), DIM);
                    frame.fitted_values.push((
                        Vec2::new(left + SPLIT, y),
                        value.clone(),
                        INK,
                        WIDTH - SPLIT - 12.,
                    ));
                }
                precision.clear();
            }
        }
        frame.images.extend(icons);
        let mut details = |text: &str, color| {
            let chars: Vec<_> = text.chars().take(128).collect();
            let mut line = 0;
            for part in chars.split(|c| *c == '\n') {
                for chunk in part.chunks(30) {
                    if line == 3 && (text.chars().count() > 120 || text.lines().count() > 4) {
                        label(16., size.y - 58., "… more in selection".into(), DIM);
                        return;
                    }
                    if line == 4 {
                        return;
                    }
                    label(
                        16.,
                        size.y - 133. + line as f32 * 25.,
                        chunk.iter().collect(),
                        color,
                    );
                    line += 1;
                }
            }
        };
        if let Some(item) = option_name {
            details(item, ACCENT);
            return;
        }

        if let Some(entry) = editor
            .entry
            .as_ref()
            .or_else(|| editor.scrub.as_ref().map(|d| &d.entry))
            && entry.numeric().is_some()
            && editor.status.is_empty()
        {
            let current = if entry.text.is_empty() {
                match entry.field().map(|f| &f.value) {
                    Some(Value::Int { value, .. }) => value.to_string(),
                    _ if matches!(entry.row, Row::Axis(_))
                        || entry.field().is_some_and(|f| {
                            vector(&f.value).is_some() || f.kind.as_str() == "f32"
                        }) =>
                    {
                        compact_float(entry.numeric().unwrap() as f32)
                    }
                    _ => precise(entry.numeric().unwrap()),
                }
            } else {
                if editor.scrub.is_some() && entry.text.len() > 24 {
                    entry
                        .text
                        .parse::<f64>()
                        .map(precise)
                        .unwrap_or_else(|_| entry.text.clone())
                } else {
                    format!("{}_", tail(&entry.text, 100))
                }
            };
            details(&current, ACCENT);
            return;
        }
        if transform_hint && preview.is_none() && editor.entry.is_none() && state.menu.is_none() {
            details(
                "Local (experimental)\nBook → Live scene editor\nArrange a group",
                ACCENT,
            );
            return;
        }
        if let Some((_, c, k)) = issue
            && editor.entry.is_none()
            && preview.is_none()
            && editor.status.is_empty()
            && readout.is_none()
        {
            let ids = invalid
                .iter()
                .filter(|(_, name, key)| name == c && key == k)
                .map(|(name, _, _)| name.as_str())
                .collect::<Vec<_>>();
            details(&format!("Error  {c}.{k}\n{}", ids.join("\n")), AXES[0]);
            return;
        }
        if let Some(v) = readout
            && preview.is_none()
            && editor.entry.is_none()
            && state.menu.is_none()
        {
            label(16., size.y - 133., short(&v, 32), ACCENT);
            return;
        }
        if let Some(v) = preview {
            details(&format!("Revert to {v}"), ACCENT);
            return;
        }
        if let Some((_, start)) = &editor.hover_label
            && let Some((c, k)) = editor.hovered_field()
            && cx.now - start >= 0.45
            && editor.entry.is_none()
            && editor.scrub.is_none()
            && let Some(doc) = selected
                .as_ref()
                .and_then(|e| e.components.get(c))
                .and_then(|fields| fields.get(k))
                .and_then(|f| f.doc.as_deref())
                .or_else(|| editor.field_docs?(c, k))
        {
            let mut lines = vec![String::new()];
            for word in doc.split_whitespace() {
                let line = lines.last_mut().unwrap();
                if line.chars().count() + word.chars().count() >= 34 {
                    lines.push(word.into());
                } else {
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    line.push_str(word);
                }
            }
            for (i, line) in lines.iter().take(4).enumerate() {
                label(
                    16.,
                    size.y - 133. + i as f32 * 25.,
                    line.chars().take(34).collect(),
                    ACCENT,
                );
            }
            return;
        }
        if !precision.is_empty() && editor.entry.is_none() && editor.status.is_empty() {
            for (i, (axis, value)) in precision.iter().take(4).enumerate() {
                let y = size.y - 133. + 25. * i as f32;
                label(16., y, axis.clone(), DIM);
                frame.fitted_values.push((
                    Vec2::new(left + SPLIT, y),
                    value.clone(),
                    INK,
                    WIDTH - SPLIT - 12.,
                ));
            }
            return;
        }
        if state.keying && editor.entry.is_none() {
            for (n, text) in [
                "Animation preview",
                "Key changes before closing F8",
                "Timeline    Ctrl+C / V    Del",
                "Space Play    Ctrl+Z / Y",
            ]
            .iter()
            .enumerate()
            {
                label(
                    16.,
                    size.y - 133. + n as f32 * 25.,
                    (*text).into(),
                    if n == 0 { ACCENT } else { INK },
                );
            }
            return;
        }
        label(
            16.,
            size.y - 133.,
            editor.entry.as_ref().map_or_else(
                || {
                    if let Some((_, path)) = &editor.rename
                        && editor.status.is_empty()
                    {
                        format!(
                            "Path  {}_",
                            path.chars()
                                .skip(path.chars().count().saturating_sub(24))
                                .collect::<String>()
                        )
                    } else if editor.status.is_empty()
                        && editor
                            .selection()
                            .any(|id| s.inspect(id).is_some_and(|e| e.prefab.is_some()))
                    {
                        if editor.selection().count() == 1 {
                            "* Ctrl revert   Ctrl+Shift apply".into()
                        } else {
                            "* Ctrl-click to revert selection".into()
                        }
                    } else {
                        editor.status.chars().take(34).collect()
                    }
                },
                |v| {
                    #[cfg(not(target_arch = "wasm32"))]
                    if v.asset() && editor.status.is_empty() {
                        return editor
                            .assets
                            .completions
                            .get(editor.assets.candidate)
                            .map_or_else(
                                || "No matching assets".into(),
                                |p| format!("Tab  {}", short(p, 28)),
                            );
                    }
                    if editor.status.is_empty() {
                        format!(
                            "Enter {}   {}_",
                            if matches!(v.row, Row::Key(_, _, _, true)) {
                                "key"
                            } else {
                                "value"
                            },
                            v.text
                                .chars()
                                .rev()
                                .take(15)
                                .collect::<String>()
                                .chars()
                                .rev()
                                .collect::<String>()
                        )
                    } else {
                        editor.status.clone()
                    }
                },
            ),
            ACCENT,
        );
        label(
            16.,
            size.y - 105.,
            "W Move     E Rotate     R Scale".into(),
            INK,
        );
        label(
            16.,
            size.y - 80.,
            format!(
                "L Space    G Snap    P {}",
                if editor.active_pivot {
                    "Active"
                } else {
                    "Center"
                }
            ),
            INK,
        );
        label(
            16.,
            size.y - 55.,
            "D Duplicate   Ctrl+C Copy   S Save".into(),
            INK,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physics_layers_and_metadata() {
        let mut scene = JsonScene::new(Default::default(), Document::new());
        let mut editor = Editor::default();
        let mut e = Entity::default();
        let number = |n| Field {
            kind: "u32".into(),
            doc: None,
            range: None,
            value: Value::Number(n),
        };
        e.components.insert(
            "Collider".into(),
            [("layer".into(), number(1.)), ("mask".into(), number(0.))].into(),
        );
        e.components
            .insert("Custom".into(), [("version".into(), number(1.))].into());
        editor.insert_all(&mut scene, [e]).unwrap();
        let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 30).rows;
        assert!(!rows.iter().any(|(row, _, _)| matches!(row, Row::Field(..))));
        assert_eq!(
            rows.iter()
                .filter(|(r, _, _)| matches!(r, Row::Layers(..)))
                .count(),
            6
        );
        let mask = |s: &JsonScene| {
            layer_bits(s.entities.values().next().unwrap(), "Collider", "mask").unwrap()
        };
        for (line, x, expected) in [
            (0, 290., 0),
            (4, 306., 1 << 31),
            (0, 220., u32::MAX >> 1),
            (0, 110., u32::MAX),
            (0, 160., 0),
        ] {
            let row = editor
                .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 30)
                .rows
                .into_iter()
                .find(|(r, _, _)| matches!(r,Row::Layers(_,k,l) if k=="mask" && *l==line))
                .unwrap()
                .0;
            editor.press_at(&mut scene, row, x, 0., 5.).unwrap();
            assert_eq!(mask(&scene), expected);
        }
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(mask(&scene), u32::MAX);
        assert!(
            scene.entities.values().next().unwrap().components["Custom"].contains_key("version")
        );
    }

    #[test]
    fn physics_named_colliders_keep_unrelated_bits() {
        let mut scene = JsonScene::new(Default::default(), Document::new());
        let mut editor = Editor::default();
        let c = "Collider:pickup";
        let make = |bits| {
            let mut e = Entity::default();
            let number = |n| Field {
                kind: "u32".into(),
                value: Value::Number(n),
                range: None,
                doc: None,
            };
            e.components.insert(
                c.into(),
                [("layer".into(), number(bits)), ("mask".into(), number(8.))].into(),
            );
            e
        };
        editor.insert_all(&mut scene, [make(1.), make(2.)]).unwrap();
        let before = scene.entities.clone();
        let row = editor
            .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 30)
            .rows
            .into_iter()
            .find(|(r, _, _)| matches!(r,Row::Layers(_,k,1) if k=="layer"))
            .unwrap()
            .0;
        editor
            .press_at(&mut scene, row.clone(), 25., 0., 4.)
            .unwrap();
        for (id, e) in &scene.entities {
            assert_eq!(
                layer_bits(e, c, "layer"),
                Some(layer_bits(&before[id], c, "layer").unwrap() | 1)
            );
            assert_eq!(layer_bits(e, c, "mask"), Some(8));
        }
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(scene.entities, before);
        editor.history.redo(&mut scene).unwrap();
        editor.open_menu(&row, Vec2::ZERO, 800.);
        assert!(editor.property_focus.as_ref() == Some(&row));
        assert!(matches!(editor.inspector.menu, Some((Row::Field(..), _))));
    }
    #[test]
    fn physics_joint_parameters_follow_choice() {
        for (kind, axis, spring) in [
            ("Hinge", true, false),
            ("Slider", true, false),
            ("Ball", false, false),
            ("Fixed", false, false),
            ("Spring", false, true),
        ] {
            let fields = [(
                "constraint".into(),
                Field {
                    kind: "choice".into(),
                    doc: None,
                    range: None,
                    value: Value::Choice {
                        selected: kind.into(),
                        variants: vec![kind.into()],
                    },
                },
            )]
            .into();
            assert_eq!(visible("Joint", &fields, "axis"), axis);
            assert_eq!(visible("Joint", &fields, "spring"), spring);
            assert!(visible("Joint", &fields, "target"));
        }
    }
    #[test]
    fn mixed_edit_and_prefab_revert_are_each_one_step() {
        #[derive(Edit)]
        struct Light {
            power: u8,
        }
        let make = |power| {
            let mut e = Entity::default();
            e.components
                .insert("Light".into(), Light { power }.fields());
            e.prefab = Some(Prefab {
                source_axes: Default::default(),
                child: None,
                file: "base.prefab".into(),
                base: Box::new(e.clone()),
            });
            e
        };
        let mut scene = JsonScene::new(Default::default(), Document::new());
        let mut editor = Editor::default();
        let mut second = make(2);
        field_mut(&mut second, "Light", "power").unwrap().range = Some([0., 10.]);
        second.prefab.as_mut().unwrap().base.components = second.components.clone();
        editor.insert_all(&mut scene, [make(1), second]).unwrap();
        let before = scene.entities.clone();
        let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 20).rows;
        let (row, _, value) = rows.last().unwrap();
        assert_eq!(value, "1..2");
        editor
            .press_at(&mut scene, row.clone(), 313., 0., 5.)
            .unwrap();
        assert_eq!(
            editor
                .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 20)
                .rows
                .last()
                .unwrap()
                .2,
            "2..3"
        );
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(scene.entities, before);
        editor.click(&mut scene, row.clone()).unwrap();
        let mut entry = editor.entry.take().unwrap();
        entry.text = "+=2".into();
        entry.commit(&mut scene, &mut editor).unwrap();
        for (id, e) in &scene.entities {
            let Value::Number(original) = before[id].components["Light"]["power"].value else {
                panic!()
            };
            assert_eq!(
                e.components["Light"]["power"].value,
                Value::Number(original + 2.)
            );
        }
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(scene.entities, before);
        editor
            .press_at(&mut scene, row.clone(), 30., 0., 5.)
            .unwrap();
        editor.sample_scrub(&mut scene, 38.).unwrap();
        assert_ne!(scene.entities, before);
        assert!(editor.sample_scrub(&mut scene, 90.).is_err());
        editor.release_scrub(&mut scene).unwrap();
        assert_eq!(scene.entities, before);
        // The first entity accepts this number. The second rejects it,
        // so History must roll back the first write as well.
        entry.text = "11".into();
        assert!(entry.commit(&mut scene, &mut editor).is_err());
        assert_eq!(scene.entities, before);
        let other = editor.others.pop().unwrap();
        entry.text = "9".into();
        assert!(entry.commit(&mut scene, &mut editor).is_err());
        editor.others.push(other);
        entry.commit(&mut scene, &mut editor).unwrap();
        assert!(
            scene
                .entities
                .values()
                .all(|e| e.components["Light"]["power"].value == Value::Number(9.))
        );
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(scene.entities, before);
        editor.history.redo(&mut scene).unwrap();
        editor.ctrl = true;
        editor.click(&mut scene, row.clone()).unwrap();
        assert_eq!(scene.entities, before);
        editor.history.undo(&mut scene).unwrap();
        assert!(scene.entities.values().all(|e| row.overridden(e)));
    }
    #[test]
    fn mixed_switches_cycle_together_and_only_instances_revert() {
        #[derive(Edit)]
        enum Mode {
            Off,
            On,
        }
        #[derive(Edit)]
        struct Switch {
            enabled: bool,
            mode: Mode,
        }
        let make = |enabled| {
            let mut e = Entity::default();
            e.components.insert(
                "Switch".into(),
                Switch {
                    enabled,
                    mode: if enabled { Mode::On } else { Mode::Off },
                }
                .fields(),
            );
            e
        };
        let mut instance = make(false);
        instance.prefab = Some(Prefab {
            source_axes: Default::default(),
            child: None,
            file: "switch.prefab".into(),
            base: Box::new(instance.clone()),
        });
        let mut editor = Editor::default();
        let mut scene = JsonScene::new(Default::default(), Document::new());
        editor
            .insert_all(&mut scene, [instance, make(true), make(false)])
            .unwrap();
        let original = scene.entities.clone();
        for key in ["enabled", "mode"] {
            let row = Row::Field("Switch".into(), key.into());
            editor.ctrl = false;
            editor
                .press_at(&mut scene, row.clone(), 200., 0., 5.)
                .unwrap();
            if key == "mode" {
                assert_eq!(scene.entities, original);
                editor
                    .choice_key(
                        &mut scene,
                        KeyStroke::text(winit::keyboard::KeyCode::KeyO, "oN", true),
                    )
                    .unwrap();
                editor
                    .choice_key(
                        &mut scene,
                        KeyStroke::text(winit::keyboard::KeyCode::Enter, "", true),
                    )
                    .unwrap();
            }
            let target = &original["item-0002"].components["Switch"][key];
            assert!(
                scene
                    .entities
                    .values()
                    .all(|e| &e.components["Switch"][key] == target)
            );
            editor.ctrl = true;
            editor.click(&mut scene, row).unwrap();
            assert_eq!(scene.entities["item-0001"], original["item-0001"]);
            assert_eq!(
                &scene.entities["item-0003"].components["Switch"][key],
                target
            );
            editor.history.undo(&mut scene).unwrap();
            editor.history.undo(&mut scene).unwrap();
            assert_eq!(scene.entities, original);
        }
    }
    #[test]
    fn inspector_marks_reverts_and_undoes_override() {
        let mut e = Entity::default();
        e.components.insert(
            "Color".into(),
            [(
                "red".into(),
                Field {
                    doc: None,
                    kind: "bool".into(),
                    range: None,
                    value: Value::Bool(true),
                },
            )]
            .into(),
        );
        e.prefab = Some(Prefab {
            source_axes: Default::default(),
            child: None,
            file: "base.json".into(),
            base: Box::new(e.clone()),
        });
        let mut s = JsonScene::new(Default::default(), Document::new());
        let mut editor = Editor::default();
        editor.insert(&mut s, e.clone()).unwrap();
        let row = Row::Field("Color".into(), "red".into());
        editor.click(&mut s, row.clone()).unwrap();
        let layout = editor.layout(&s, Mat4::IDENTITY, Vec2::splat(100.), 10);
        assert_eq!(layout.rows.last().unwrap().1, "*   red");
        editor.ctrl = true;
        editor.click(&mut s, row.clone()).unwrap();
        assert_eq!(s.entities["item-0001"], e);
        editor.history.undo(&mut s).unwrap();
        assert!(row.overridden(&s.entities["item-0001"]));
        let entity = s.entities.get_mut("item-0001").unwrap();
        entity.prefab.as_mut().unwrap().base.components.clear();
        editor.accept = Some(|v| v.components.contains_key("Color"));
        assert!(editor.click(&mut s, row).is_err());
        assert!(s.entities["item-0001"].components.contains_key("Color"));
    }

    #[test]
    fn inspector_and_palette_commands() {
        let mut scene = JsonScene::new(Default::default(), Document::new());
        let mut editor = Editor::default();
        let mut e = Entity::default();
        e.components.insert(
            "light".into(),
            [(
                "enabled".into(),
                Field {
                    doc: None,
                    kind: "bool".into(),
                    range: None,
                    value: Value::Bool(true),
                },
            )]
            .into(),
        );
        editor.insert(&mut scene, e.clone()).unwrap();
        editor
            .click(&mut scene, Row::Field("light".into(), "enabled".into()))
            .unwrap();
        assert_ne!(scene.read("item-0001").unwrap(), e);
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(scene.read("item-0001").unwrap(), e);
        let mut entry = Entry {
            id: "item-0001".into(),
            original: [("item-0001".into(), e.clone())].into(),
            row: Row::Axis(4),
            text: "NaN".into(),
            axis: 0,
        };
        assert!(entry.apply(&mut e).is_err());
        entry.text = "90".into();
        editor.selected = None;
        assert!(entry.commit(&mut scene, &mut editor).is_err());
        editor.selected = Some("other".into());
        assert!(entry.commit(&mut scene, &mut editor).is_err());
        editor.selected = Some("item-0001".into());
        scene
            .entities
            .get_mut("item-0001")
            .unwrap()
            .components
            .clear();
        assert!(entry.commit(&mut scene, &mut editor).is_err());
        assert!(
            editor
                .click(&mut scene, Row::Field("light".into(), "enabled".into()))
                .is_err()
        );
        assert_eq!(scene.entities["item-0001"].transform, Transform::default());
        entry.apply(&mut e).unwrap();
        assert!((e.transform.rotation * Vec3::Z).abs_diff_eq(Vec3::X, 1e-5));
    }
}

#[test]
fn color_entry_preserves_alpha_and_rejects_invalid_digits() {
    assert_eq!(hex(parse_color("#11aAfF").unwrap()), "#11aaffff");
    assert_eq!(hex(parse_color("#00ab1280").unwrap()), "#00ab1280");
    assert!(parse_color("#é1234").is_err());
}

// Keep the integer origin and span exact even above 2^53. Quantize only
// pointer positions, to 1/1024 of a pixel, before interpolating in i128.
fn integer_drag(
    value: i64,
    step: i64,
    track: Option<(f32, f32)>,
    range: Option<[f64; 2]>,
    x: f32,
    delta: f64,
    snap: bool,
) -> i64 {
    let step = i128::from(step.max(1));
    let (lo, hi) = range.map_or((i64::MIN, i64::MAX), |[a, b]| {
        (a.ceil() as i64, b.floor() as i64)
    });
    let (lo, hi) = (i128::from(lo), i128::from(hi));
    let target = if let Some((left, width)) = track {
        let width = (width * 1024.).round().max(1.) as i128;
        let offset = (((x - left) * 1024.).round() as i128).clamp(0, width);
        let stride = step * width;
        lo + (((hi - lo) * offset + stride / 2) / stride) * step
    } else {
        let raw = i128::from(value) + i128::from(delta.round() as i64) * step;
        if snap && range.is_none() {
            (raw + raw.signum() * (step / 2)) / step * step
        } else {
            raw
        }
    };
    if range.is_some() {
        let last = (hi - lo) / step;
        let index = ((target - lo + step / 2) / step).clamp(0, last.max(0));
        (lo + index * step) as i64
    } else {
        target.max(lo).min(hi) as i64
    }
}

#[test]
fn bounded_steps_keep_the_integer_origin() {
    let shifted = Some([2., 10.]);
    for snap in [false, true] {
        assert_eq!(integer_drag(2, 3, None, shifted, 0., 1., snap), 5);
        assert_eq!(integer_drag(8, 3, None, shifted, 0., 1., snap), 8);
        assert_eq!(
            integer_drag(2, 3, Some((0., 100.)), shifted, 100., 0., snap),
            8
        );
    }
    let origin = 9_007_199_254_740_992_i64;
    let range = Some([origin as f64, (origin + 12) as f64]);
    for (x, n) in [(0., 0), (25., 3), (50., 6), (100., 12)] {
        assert_eq!(
            integer_drag(origin, 3, Some((0., 100.)), range, x, 0., false),
            origin + n
        );
    }
}

pub(super) struct Scrub {
    pub(super) preview: History,
    rejected: bool,
    entry: Entry,
    start: f32,
    base: f64,
    track: Option<(f32, f32)>,
    moved: bool,
    revert: bool,
}

impl Entry {
    fn numeric(&self) -> Option<f64> {
        if let Row::Axis(i) = self.row {
            let t = self.original.get(&self.id)?.transform;
            return Some(match i / 3 {
                0 => t.translation[i % 3],
                1 => {
                    let (x, y, z) = t.rotation.to_euler(EulerRot::XYZ);
                    [x, y, z][i % 3].to_degrees()
                }
                _ => t.scale[i % 3],
            } as f64);
        }
        match &self.field()?.value {
            Value::Number(n) => Some(*n),
            Value::Int { value, .. } => Some(*value as f64),
            v => Some(*vector(v)?.get(self.axis)? as f64),
        }
    }
}

impl Editor {
    #[cfg(test)]
    fn press_row(
        &mut self,
        s: &mut dyn SceneAdapter,
        row: Row,
        x: f32,
        left: f32,
    ) -> io::Result<()> {
        self.press_at(s, row, x, left, 0.)
    }
    pub(super) fn press_at(
        &mut self,
        s: &mut dyn SceneAdapter,
        row: Row,
        x: f32,
        left: f32,
        dy: f32,
    ) -> io::Result<()> {
        let local = x - left;
        if let Row::Layers(c, k, line) = row {
            if line == 0 && (278. ..324.).contains(&local) {
                if !self
                    .inspector
                    .expanded_layers
                    .remove(&(c.clone(), k.clone()))
                {
                    self.inspector.expanded_layers.insert((c, k));
                }
                return Ok(());
            }
            if line == 0 && (72. ..102.).contains(&local) {
                return self.reset_row(s, &Row::Field(c, k));
            }
            if line > 0 && !(12. ..324.).contains(&local) {
                return Ok(());
            }
            self.property_focus = Some(Row::Layers(c.clone(), k.clone(), line));
            self.focus_action = if line == 0 {
                LAYER_ACTIONS
                    .iter()
                    .position(|&(x, w, _)| (x..x + w).contains(&local))
                    .unwrap_or(0)
            } else {
                ((local - 12.) / 39.) as usize
            };
            let mut doc = self.snapshots(s)?;
            let bit = if line > 0 && (12. ..324.).contains(&local) {
                1u32 << ((line - 1) * 8 + ((local - 12.) / 39.) as u32)
            } else {
                0
            };
            let set = doc
                .values()
                .any(|e| layer_bits(e, &c, &k).is_some_and(|n| n & bit == 0));
            for e in doc.values_mut() {
                let n = layer_bits(e, &c, &k).ok_or_else(stale)?;
                let next = if line == 0 {
                    match LAYER_ACTIONS
                        .iter()
                        .position(|&(x, w, _)| (x..x + w).contains(&local))
                    {
                        Some(0) => u32::MAX,
                        Some(1) => 0,
                        Some(2) => !n,
                        _ => return Ok(()),
                    }
                } else if self.ctrl {
                    if n == bit { !bit } else { bit }
                } else if set {
                    n | bit
                } else {
                    n & !bit
                };
                field_mut(e, &c, &k)?.value = Value::Number(next as f64);
            }
            return self.apply_selection(s, doc);
        }
        if let Row::Visit(index) = row {
            let id = self
                .inspector
                .visits
                .get(index)
                .cloned()
                .ok_or_else(stale)?;
            if s.inspect(&id).is_none() {
                return Err(stale());
            }
            self.inspector.index = index;
            self.select_many([id]);
            self.follow_selection(s);
            return Ok(());
        }
        if self.inspector.keying
            && local < 24.
            && let Some(id) = &self.selected
            && let Some(e) = s.read(id)
            && let Some(target) = key_target(&row, id, &e)
        {
            self.inspector.key = Some(target);
            return Ok(());
        }
        if local < 94.
            && let Row::Field(c, k) = &row
            && !self.property_tools.is_empty()
            && let Some(tool) = self.property_tools.get(&(c.clone(), k.clone()))
        {
            let run = if local < 53. {
                tool.decrease.as_ref().unwrap_or(&tool.edit)
            } else {
                &tool.edit
            }
            .clone();
            run(self, s);
            return Ok(());
        }
        if (94. ..SPLIT).contains(&local)
            && self
                .snapshots(s)?
                .keys()
                .any(|key| placed_view(s, key).is_some_and(|e| self.changed_row(&e, &row)))
        {
            if self.ctrl && self.shift {
                if let Row::Axis(start) = row {
                    let doc = self.snapshots(s)?;
                    let mut changed = (start..start + 3).filter(|i| {
                        doc.keys()
                            .any(|key| placed_override(s, key, &Row::Axis(*i)))
                    });
                    let axis = changed.next().ok_or_else(stale)?;
                    if changed.next().is_some() {
                        return Err(io::Error::other("Click one changed axis to apply"));
                    }
                    return self.click(s, Row::Axis(axis));
                }
                return self.click(s, row);
            }
            return self.reset_row(s, &row);
        }
        if self.ctrl
            && matches!(row, Row::Field(..))
            && self.snapshots(s)?.values().any(|e| row.overridden(e))
        {
            return self.click(s, row);
        }
        if self.collection_press(s, &row, local)? {
            return Ok(());
        }
        if matches!(row, Row::Info) {
            return Ok(());
        }
        if let Row::Resource(c, k) = &row {
            if local >= 205. {
                self.local_asset(s, c, k)?;
            }
            return Ok(());
        }
        if let Row::Field(c, k) = &row
            && local < 94.
            && let Some(e) = self.selected.as_deref().and_then(|id| s.read(id))
            && matches!(e.components[c][k].value, Value::Asset { .. })
        {
            self.inspector.usage_cache = None;
            self.inspector.expanded_asset =
                (self.inspector.expanded_asset.as_ref() != Some(&row)).then_some(row);
            return Ok(());
        }
        let row = match row {
            Row::Axis(i) => Row::Axis(i + axis_at(local, 3)),
            r => r,
        };
        if let Row::Component(name) = &row
            && local >= 290.
        {
            return self.click(s, Row::Remove(name.clone()));
        }
        let mut entry = Entry {
            id: self.selected.clone().ok_or_else(stale)?,
            original: self.snapshots(s)?,
            row,
            text: String::new(),
            axis: 0,
        };
        if let Some(field) = entry.field()
            && field.node_component().is_some()
            && let Value::Text(selected) = &field.value
        {
            let mut variants = vec![String::new()];
            variants.extend(
                s.ids()
                    .into_iter()
                    .filter(|path| field.accepts_node(s, path)),
            );
            let cursor = variants
                .iter()
                .position(|p| p == selected)
                .unwrap_or_default();
            self.inspector.choice = Some(ChoicePopup {
                top: 92.,
                cursor,
                variants,
                query: String::new(),
                entry,
            });
            return Ok(());
        }
        if !self.ctrl
            && let Some(Value::Choice { selected, variants }) = entry.field().map(|f| &f.value)
        {
            let cursor = variants
                .iter()
                .position(|v| v == selected)
                .unwrap_or_default();
            self.inspector.choice = Some(ChoicePopup {
                top: 92.,
                cursor,
                variants: variants.clone(),
                query: String::new(),
                entry,
            });
            return Ok(());
        }
        let axes = entry.field().and_then(|f| vector(&f.value)).map(<[_]>::len);
        if let Some(n) = axes {
            entry.axis = axis_at(local, n);
        }
        let vector = axes.is_some() || matches!(entry.row, Row::Axis(_));
        if !vector
            && local >= 302.
            && let Some(n) = entry.numeric()
        {
            let up = dy < ROW / 2.;
            if entry.original.len() > 1
                && let Some(field) = entry.field()
            {
                let step = match field.value {
                    Value::Int { step, .. } => step.to_string(),
                    _ if field.integer() => "1".into(),
                    _ => "0.01".into(),
                };
                entry.text = format!("{}={step}", if up { '+' } else { '-' });
                return entry.commit(s, self);
            }
            entry.text = match entry.field().map(|f| &f.value) {
                Some(Value::Int { value, step }) => integer_drag(
                    *value,
                    *step,
                    None,
                    entry.field().and_then(|f| f.range),
                    0.,
                    if up { 1. } else { -1. },
                    false,
                )
                .to_string(),
                _ => {
                    let step = if entry.field().is_some_and(Field::integer) {
                        1.
                    } else {
                        0.01
                    };
                    let next = n + if up { step } else { -step };
                    entry
                        .field()
                        .and_then(|f| f.range)
                        .map_or(next, |[lo, hi]| next.max(lo).min(hi))
                        .to_string()
                }
            };
            return entry.commit(s, self);
        }
        if !self.ctrl
            && let Some(Value::Color(c)) = entry.field().map(|f| &f.value)
        {
            self.history.end_drag();
            let color = *c;
            self.inspector.picker = Some(Picker::new(entry, color));
            return Ok(());
        }
        let on_label = local < SPLIT || vector && (local - SPLIT) % CELL < 14.;
        let track = if !on_label && shared_track(&entry.row, entry.field(), entry.original.values())
        {
            Some(if vector {
                (left + SPLIT + entry.axis as f32 * CELL, CELL - 2.)
            } else {
                (left + SPLIT, 183.)
            })
        } else {
            None
        };
        if !self.keyboard_edit
            && (on_label || track.is_some())
            && let Some(base) = entry.numeric()
        {
            self.placing = None;
            self.scrub = Some(Scrub {
                preview: History::default(),
                rejected: false,
                entry,
                start: x,
                track,
                base,
                moved: false,
                revert: self.ctrl,
            });
        } else {
            let browse = local >= 295. && entry.asset();
            self.click(s, entry.row)?;
            if browse && self.entry.is_some() {
                self.status = "Choose a file in the asset dock".into();
            }
            if let Some(active) = &mut self.entry {
                active.axis = entry.axis;
            }
        }
        Ok(())
    }
    pub(super) fn sample_scrub(&mut self, s: &mut dyn SceneAdapter, x: f32) -> io::Result<()> {
        if let Err(error) = self.try_scrub(s, x) {
            self.cancel_scrub(s)?;
            self.history.end_drag();
            return Err(error);
        }
        Ok(())
    }
    fn try_scrub(&mut self, s: &mut dyn SceneAdapter, x: f32) -> io::Result<()> {
        let Some(drag) = &mut self.scrub else {
            return Ok(());
        };
        let dx = f64::from(x - drag.start);
        if !drag.moved && dx.abs() < 2. {
            return Ok(());
        }
        drag.moved = true;
        drag.rejected = true;
        let field = drag.entry.field();
        let integer = field.is_some_and(Field::integer);
        // Relative scalar edits validate each destination instead of clamping to the active row.
        let range = if drag.entry.original.len() > 1
            && drag.track.is_none()
            && field.is_some_and(|f| matches!(f.value, Value::Int { .. } | Value::Number(_)))
        {
            None
        } else {
            field.and_then(|f| f.range)
        };
        let step = match field.map(|f| &f.value) {
            Some(Value::Int { step, .. }) => *step as f64,
            _ if integer => 1.,
            _ => range.map_or(0.01, |[lo, hi]| (hi - lo) / 200.),
        };
        let speed = if integer { 0.25 } else { step };
        let delta = dx * speed * if self.shift { 0.1 } else { 1. };
        let mut n = match (drag.track, range) {
            (Some((left, width)), Some([lo, hi])) => {
                lo + (hi - lo) * f64::from(((x - left) / width).clamp(0., 1.))
            }
            _ => drag.base + delta,
        };
        if self.ctrl && step > 0. {
            n = (n / step).round() * step;
        }
        if let Some([lo, hi]) = range {
            n = n.max(lo).min(hi);
        }
        let relative_field = field.cloned();
        drag.entry.text = if let Some(Value::Int { value, step }) = field.map(|f| &f.value) {
            integer_drag(*value, *step, drag.track, range, x, delta, self.ctrl).to_string()
        } else {
            n.to_string()
        };
        if drag.track.is_none()
            && drag.entry.original.len() > 1
            && let Some(field) = relative_field
        {
            match field.value {
                Value::Int { value, .. } => {
                    let target = drag.entry.text.parse::<i64>().map_err(io::Error::other)?;
                    drag.entry.text = format!(
                        "+={}",
                        target
                            .checked_sub(value)
                            .ok_or_else(|| io::Error::other("Integer overflow"))?
                    );
                }
                Value::Number(value) => {
                    drag.entry.text = format!("+={}", if integer { n.round() } else { n } - value)
                }
                _ => {}
            }
        }
        let mut doc = drag.entry.original.clone();
        for e in doc.values_mut() {
            drag.entry.apply(e)?;
        }
        self.apply_batch(s, doc, true)?;
        if let Some(drag) = self.scrub.as_mut() {
            drag.rejected = false;
        }
        self.status.clear();
        Ok(())
    }
    pub fn stop_plugin_gestures(&mut self, s: &mut dyn SceneAdapter) {
        self.history.close_plugin_gesture();
        if self.plugin_scrub
            && let Err(e) = self.cancel_scrub(s)
        {
            self.property_error(&e.to_string());
        }
        self.plugin_scrub = false;
    }
    pub(super) fn start_handle(
        &mut self,
        s: &dyn SceneAdapter,
        [c, k]: [String; 2],
        x: f32,
    ) -> io::Result<()> {
        let entry = Entry {
            id: self.selected.clone().ok_or_else(stale)?,
            original: self.snapshots(s)?,
            row: Row::Field(c, k),
            text: String::new(),
            axis: 0,
        };
        let base = entry
            .numeric()
            .ok_or_else(|| io::Error::other("Handle needs a numeric field"))?;
        self.plugin_scrub = true;
        self.scrub = Some(Scrub {
            preview: History::default(),
            rejected: false,
            entry,
            start: x,
            track: None,
            base,
            moved: false,
            revert: false,
        });
        Ok(())
    }
    pub(super) fn cancel_scrub(&mut self, s: &mut dyn SceneAdapter) -> io::Result<()> {
        self.plugin_scrub = false;
        if let Some(scrub) = self.scrub.as_mut()
            && scrub.preview.has_preview()
        {
            scrub.preview.undo(s)?;
        }
        self.scrub = None;
        Ok(())
    }

    pub(super) fn release_scrub(&mut self, s: &mut dyn SceneAdapter) -> io::Result<()> {
        self.plugin_scrub = false;
        self.history.end_drag();
        if self.scrub.as_ref().is_some_and(|drag| drag.rejected) {
            return self.cancel_scrub(s);
        }
        if let Some(drag) = self.scrub.take() {
            if drag.moved {
                self.history.commit_preview(drag.preview);
                return Ok(());
            }
            if drag.revert
                && drag
                    .entry
                    .original
                    .keys()
                    .any(|key| placed_override(s, key, &drag.entry.row))
            {
                let ctrl = self.ctrl;
                self.ctrl = true;
                let result = self.click(s, drag.entry.row);
                self.ctrl = ctrl;
                return result;
            }
            self.entry = Some(drag.entry);
        }
        Ok(())
    }
}

#[test]
fn scrub_rounds_and_coalesces() {
    #[derive(Edit)]
    struct Counter {
        count: i64,
    }
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Counter".into(), Counter { count: 3 }.fields());
    let mut editor = Editor::default();
    editor.insert(&mut s, e.clone()).unwrap();
    editor
        .press_row(
            &mut s,
            Row::Field("Counter".into(), "count".into()),
            20.,
            0.,
        )
        .unwrap();
    for x in [24., 31.] {
        editor.sample_scrub(&mut s, x).unwrap();
    }
    editor.release_scrub(&mut s).unwrap();
    assert_eq!(
        s.entities["item-0001"].components["Counter"]["count"].value,
        Value::Int { value: 6, step: 1 }
    );
    editor.history.undo(&mut s).unwrap();
    assert_eq!(s.entities["item-0001"], e);
}

#[test]
fn mixed_vector_edit_preserves_other_axes_and_undo_restores_both() {
    #[derive(Edit)]
    struct Motion {
        speed: [f32; 3],
    }
    let make = |n| {
        let mut e = Entity::default();
        e.transform.translation.y = n;
        e.components
            .insert("Motion".into(), Motion { speed: [n, n, 3.] }.fields());
        e
    };
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor.insert_all(&mut scene, [make(1.), make(2.)]).unwrap();
    let before = scene.entities.clone();
    let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 24).rows;
    assert_eq!(rows[1].2, "—");
    editor
        .press_row(
            &mut scene,
            Row::Field("Motion".into(), "speed".into()),
            220.,
            0.,
        )
        .unwrap();
    let mut entry = editor.entry.take().unwrap();
    entry.text = "4".into();
    entry.commit(&mut scene, &mut editor).unwrap();
    for e in scene.entities.values() {
        assert_eq!(
            e.components["Motion"]["speed"].value,
            Value::Vec3([e.transform.translation.y, 4., 3.])
        );
    }
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, before);
}

#[test]
fn components_are_batched_and_undoable() {
    let mut editor = Editor::default();
    editor.register_component("Light", Component::new());
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor
        .insert_all(&mut scene, [Entity::default(), Entity::default()])
        .unwrap();
    editor
        .click(&mut scene, Row::Template("Light".into()))
        .unwrap();
    let added = scene.entities.clone();
    assert!(added.values().all(|e| e.components.contains_key("Light")));
    editor
        .click(&mut scene, Row::Remove("Light".into()))
        .unwrap();
    assert!(scene.entities.values().all(|e| e.components.is_empty()));
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities, added);
    editor.history.undo(&mut scene).unwrap();
    assert!(scene.entities.values().all(|e| e.components.is_empty()));
}

#[test]
fn component_fold_follows_name_across_selections() {
    #[derive(Edit)]
    struct Lamp {
        power: f32,
    }
    let mut entity = Entity::default();
    entity
        .components
        .insert("Lamp".into(), Lamp { power: 1. }.fields());
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor
        .insert_all(&mut scene, [entity.clone(), entity])
        .unwrap();
    let header = Row::Component("Lamp".into());
    editor.click(&mut scene, header.clone()).unwrap();
    editor.select_many(["item-0001".into()]);
    let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 20).rows;
    assert!(rows.last().unwrap().0 == header);
    editor.click(&mut scene, header).unwrap();
    assert_eq!(
        editor
            .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 20)
            .rows
            .last()
            .unwrap()
            .2,
        "1"
    );
}

#[test]
fn scrub_snaps_and_escape_restores_precise_integer() {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    let base = 9_007_199_254_740_993;
    e.components.entry("Layer".into()).or_default().insert(
        "index".into(),
        Field {
            kind: "i64".into(),
            doc: None,
            range: None,
            value: Value::Int {
                value: base,
                step: 5,
            },
        },
    );
    editor.insert(&mut scene, e.clone()).unwrap();
    let mut next = e.clone();
    next.transform.translation.x = 4.;
    editor
        .history
        .set(&mut scene, "item-0001", Some(next.clone()))
        .unwrap();
    editor.history.undo(&mut scene).unwrap();
    editor
        .press_row(
            &mut scene,
            Row::Field("Layer".into(), "index".into()),
            20.,
            0.,
        )
        .unwrap();
    editor.sample_scrub(&mut scene, 24.).unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Layer"]["index"].value,
        Value::Int {
            value: base + 5,
            step: 5
        }
    );
    editor.ctrl = true;
    editor.sample_scrub(&mut scene, 24.).unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Layer"]["index"].value,
        Value::Int {
            value: base + 7,
            step: 5
        }
    );
    editor.cancel_scrub(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"], e);
    editor.history.redo(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"], next);
}

#[test]
fn asset_assignment_checks_extensions_and_undoes() {
    #[derive(Edit)]
    struct Model {
        #[edit(asset("glb", "png"))]
        file: String,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components.insert(
        "Model".into(),
        Model {
            file: "old.glb".into(),
        }
        .fields(),
    );
    editor.insert(&mut scene, e.clone()).unwrap();
    editor
        .click(&mut scene, Row::Field("Model".into(), "file".into()))
        .unwrap();
    let entry = editor.entry.take().unwrap();
    assert!(
        editor
            .assign_asset(&mut scene, entry, "wrong.wav".into())
            .is_err()
    );
    let entry = editor.entry.take().unwrap();
    editor
        .assign_asset(&mut scene, entry, "art/new.PNG".into())
        .unwrap();
    assert!(
        matches!(&scene.entities["item-0001"].components["Model"]["file"].value,Value::Asset{path,..} if path=="art/new.PNG")
    );
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"], e);
}
impl Editor {
    fn default_value(&self, e: &Entity, row: &Row) -> Option<Value> {
        let Row::Field(c, k) = row else { return None };
        let field = e.components.get(c)?.get(k)?;
        let template = self.templates.get(c)?.get(k)?;
        (compatible(field, template) && field.value != template.value)
            .then(|| template.value.clone())
    }
    fn reset_preview(&self, e: &Entity, row: &Row) -> String {
        let base = e.prefab.as_ref().map(|p| p.base.as_ref());
        match row {
            Row::Axis(i) => axes(base.unwrap_or(&Entity::default()), *i)
                .to_array()
                .map(|n| (n + 0.).to_string())
                .join(", "),
            Row::Field(c, k) => {
                let Some(field) = base
                    .map_or_else(|| self.templates.get(c), |b| b.components.get(c))
                    .and_then(|fields| fields.get(k))
                else {
                    return "remove local field".into();
                };
                match &field.value {
                    Value::Choice { selected, .. } => selected.clone(),
                    Value::Asset { path, .. } => path.clone(),
                    Value::Text(v) => v.clone(),
                    Value::Color(v) => hex(*v),
                    Value::Number(n) => precise(*n),
                    Value::Int { value, .. } => value.to_string(),
                    Value::Bool(v) => v.to_string(),
                    v => format!("{v:?}"),
                }
            }
            _ => String::new(),
        }
    }
    fn changed_row(&self, e: &Entity, row: &Row) -> bool {
        if e.prefab.is_some() {
            return row.star(e);
        }
        match row {
            Row::Axis(i) => axes(e, *i) != axes(&Entity::default(), *i),
            _ => self.default_value(e, row).is_some(),
        }
    }
    fn reset_row(&mut self, s: &mut dyn SceneAdapter, row: &Row) -> io::Result<()> {
        let mut doc = self.snapshots(s)?;
        row.check_frame(&doc)?;
        for (key, e) in &mut doc {
            if !placed_view(s, key).is_some_and(|v| self.changed_row(&v, row)) {
                continue;
            }
            if let Row::Axis(i) = row {
                let t = e
                    .prefab
                    .as_ref()
                    .map(|p| p.base.transform)
                    .unwrap_or_default();
                match i / 3 {
                    0 => {
                        e.transform.translation = amper_edit::Transform::at(prefab_offset(s, key))
                            .compose(t)
                            .translation;
                        if let Some(link) = &mut e.prefab {
                            for pinned in link.source_axes.iter_mut().flatten() {
                                *pinned = false;
                            }
                        }
                    }
                    1 => e.transform.rotation = t.rotation,
                    _ => e.transform.scale = t.scale,
                }
            } else if e.prefab.is_some() {
                row.revert(e)?;
            } else if let Row::Field(c, k) = row
                && let Some(v) = self.default_value(e, row)
            {
                field_mut(e, c, k)?.value = v;
            }
        }
        self.apply_selection(s, doc)
    }
}
#[test]
fn template_reset_undo_and_filter_history() {
    #[derive(Edit)]
    struct Lamp {
        power: u8,
    }
    let mut editor = Editor::default();
    editor.register_component("Lamp", Lamp { power: 2 }.fields());
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Lamp".into(), Lamp { power: 7 }.fields());
    editor.insert(&mut s, e.clone()).unwrap();
    let row = Row::Field("Lamp".into(), "power".into());
    assert!(editor.changed_row(&e, &row) && !row.star(&e));
    editor.reset_row(&mut s, &row).unwrap();
    assert!(!editor.changed_row(&s.entities["item-0001"], &row));
    editor.history.undo(&mut s).unwrap();
    assert_eq!(s.entities["item-0001"], e);
    let header = Row::Component("Lamp".into());
    editor.click(&mut s, header.clone()).unwrap();
    editor.inspector.filter = "Lamp/POW".into();
    editor.click(&mut s, header).unwrap();
    assert!(editor.folded_components.contains("Lamp"));
    assert_eq!(
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 24).rows.len(),
        2
    );
    editor.insert(&mut s, e).unwrap();
    editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 24);
    editor.inspector_header(&s, Vec2::new(20., 30.));
    assert_eq!(editor.selected.as_deref(), Some("item-0001"));
}
fn range_width(f: Option<&Field>, n: f64, width: f32) -> Option<f32> {
    let [lo, hi] = f?.range?;
    (hi > lo && n > lo).then(|| width * ((n - lo) / (hi - lo)).min(1.) as f32)
}
#[test]
fn slider_drag_is_absolute_and_undoable() {
    #[derive(Edit)]
    struct Lamp {
        #[edit(range(-10,10))]
        power: f32,
    }
    let mut editor = Editor::default();
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Lamp".into(), Lamp { power: 4. }.fields());
    editor.insert(&mut s, e.clone()).unwrap();
    editor
        .press_row(&mut s, Row::Field("Lamp".into(), "power".into()), 140., 0.)
        .unwrap();
    for x in [320., SPLIT + 91.5] {
        editor.sample_scrub(&mut s, x).unwrap();
    }
    editor.release_scrub(&mut s).unwrap();
    assert_eq!(
        s.entities["item-0001"].components["Lamp"]["power"].value,
        Value::Number(0.)
    );
    editor.history.undo(&mut s).unwrap();
    assert_eq!(s.entities["item-0001"], e);
}

struct Picker {
    entry: Entry,
    hsv: [f32; 3],
    color: [f32; 4],
    channel: Option<usize>,
    typing: bool,
}
pub(super) fn hsv([r, g, b, _]: [f32; 4]) -> [f32; 3] {
    let v = r.max(g).max(b);
    let d = v - r.min(g).min(b);
    if d == 0. {
        return [0., 0., v];
    }
    let h = if v == r {
        (g - b) / d
    } else if v == g {
        2. + (b - r) / d
    } else {
        4. + (r - g) / d
    };
    [h.rem_euclid(6.) / 6., d / v, v]
}
pub(super) fn rgba([h, s, v]: [f32; 3], alpha: f32) -> [f32; 4] {
    let channel = |n: f32| {
        let k = (n + h * 6.) % 6.;
        v * (1. - s * k.min(4. - k).clamp(0., 1.))
    };
    [channel(5.), channel(3.), channel(1.), alpha]
}
// DevOverlay lines are composited BEFORE panels. Use the image layer for
// authored sRGB bytes, with straight alpha, in both resource and node fields.
pub(super) fn swatch(color: [f32; 4]) -> u32 {
    u32::from_be_bytes(pixel(color))
}

#[test]
fn copper_swatch_preserves_straight_srgb() {
    assert_eq!(swatch([0.92, 0.38, 0.16, 1.]), 0xeb6129ff);
    assert_eq!(swatch([0.92, 0.38, 0.16, 0.5]), 0xeb612980);
}
fn pixel(color: [f32; 4]) -> [u8; 4] {
    color.map(|x| (x * 255.).round() as u8)
}
fn picker_bitmap(color: [f32; 4], hue: f32) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(300 * 264 * 4);
    for y in 0..264 {
        for x in 0..300 {
            let t = y as f32 / 231.;
            let c = match (x, y) {
                (0..232, 0..232) => rgba([hue, x as f32 / 231., 1. - t], 1.),
                (246..272, 0..232) => rgba([t, 1., 1.], 1.),
                (_, 244..264) => {
                    let bg = if (x / 10 + y / 10) % 2 == 0 { 0.4 } else { 0.8 };
                    let a = x as f32 / 299.;
                    let mut c = color.map(|n| n * a + bg * (1. - a));
                    c[3] = 1.;
                    c
                }
                _ => [0.; 4],
            };
            bytes.extend(pixel(c));
        }
    }
    bytes
}

impl Picker {
    fn new(mut entry: Entry, color: [f32; 4]) -> Self {
        entry.text = hex(color);
        Self {
            entry,
            hsv: hsv(color),
            color,
            channel: None,
            typing: false,
        }
    }
    fn paint(&self, frame: &mut DevOverlay, left: f32, recent: &[[f32; 4]]) {
        let mut image = |x, y, w, h, key: String| {
            frame
                .images
                .push((Rect::new(Vec2::new(left + x, y), Vec2::new(w, h)), key))
        };
        image(18., 132., 300., 264., "inspector/picker".into());
        let mut fill = |x, y, w, h, c: u32| image(x, y, w, h, format!("inspector/rgba/{c:08x}"));
        let mut text = |x, y, s: String| frame.labels.push((Vec2::new(left + x, y), s, INK));
        let [h, s, v] = self.hsv;
        let x = 18. + 231. * s;
        let y = 132. + 231. * (1. - v);
        for d in [-5., 5.] {
            fill(x - 6., y + d, 12., 2., 0xffffffff);
            fill(x + d, y - 6., 2., 12., 0xffffffff);
        }
        fill(260., 132. + 231. * h, 34., 3., 0xffffffff);
        fill(18. + 299. * self.color[3], 374., 3., 24., 0xffffffff);
        text(
            18.,
            98.,
            format!(
                "H {:.0}°   S {:.0}%   V {:.0}%",
                h * 360.,
                s * 100.,
                v * 100.
            ),
        );
        for i in 0..10 {
            for j in 0..3 {
                fill(
                    238. + 8. * i as f32,
                    96. + 8. * j as f32,
                    8.,
                    8.,
                    if (i + j) % 2 == 0 {
                        0x939393ff
                    } else {
                        0x555555ff
                    },
                );
            }
        }
        if let Some(Value::Color(original)) = self.entry.field().map(|f| &f.value) {
            fill(238., 96., 40., 24., u32::from_be_bytes(pixel(*original)));
        }
        fill(278., 96., 40., 24., u32::from_be_bytes(pixel(self.color)));
        fill(18., 407., 165., 28., 0x294861ff);
        text(
            24.,
            410.,
            format!("{}{}", self.entry.text, if self.typing { "_" } else { "" }),
        );
        text(197., 410., format!("Alpha  {:.0}%", 100. * self.color[3]));
        text(18., 449., "Recent".into());
        for (i, c) in recent.iter().enumerate() {
            fill(
                90. + 38. * i as f32,
                447.,
                34.,
                25.,
                u32::from_be_bytes(pixel(*c)),
            );
        }
        fill(192., 486., 126., 29., 0x245674ff);
        text(42., 490., "Cancel".into());
        text(234., 490., "Done".into());
    }
}
impl Editor {
    fn preview_color(&mut self, s: &mut dyn SceneAdapter) -> io::Result<()> {
        let p = self.inspector.picker.as_ref().ok_or_else(stale)?;
        let Row::Field(c, k) = &p.entry.row else {
            return Err(stale());
        };
        let mut doc = p.entry.original.clone();
        for e in doc.values_mut() {
            field_mut(e, c, k)?.value = Value::Color(p.color);
        }
        self.apply_batch(s, doc, true)
    }
    // Key events have no scene adapter. Resolve F3 before the next frame, even when hidden.
    pub(super) fn restore_closed_color(&mut self, s: &mut dyn SceneAdapter) -> io::Result<()> {
        if let Some(mut preview) = self.rollback.take() {
            preview.undo(s)?;
        }
        if self.inspector.closing_picker {
            self.finish_color(s, true)?;
        }
        Ok(())
    }
    pub(super) fn finish_color(
        &mut self,
        s: &mut dyn SceneAdapter,
        cancel: bool,
    ) -> io::Result<()> {
        let p = self.inspector.picker.as_ref().ok_or_else(stale)?;
        if cancel {
            self.apply_batch(s, p.entry.original.clone(), true)?;
        } else {
            if p.typing {
                parse_color(&p.entry.text)?;
            }
            let color = p.color;
            self.inspector.recent.retain(|v| *v != color);
            self.inspector.recent.insert(0, color);
            self.inspector.recent.truncate(6);
        }
        self.inspector.closing_picker = false;
        self.inspector.picker = None;
        self.history.end_drag();
        self.status.clear();
        Ok(())
    }
    pub(super) fn picker_key(
        &mut self,
        s: &mut dyn SceneAdapter,
        key: KeyStroke,
    ) -> io::Result<()> {
        let p = self.inspector.picker.as_mut().unwrap();
        use winit::keyboard::KeyCode::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
        match key.physical {
            PhysicalKey::Code(code @ (ArrowLeft | ArrowRight | ArrowUp | ArrowDown)) => {
                let sign = if matches!(code, ArrowRight | ArrowUp) {
                    1.
                } else {
                    -1.
                };
                if self.shift {
                    if matches!(code, ArrowLeft | ArrowRight) {
                        p.hsv[1] = (p.hsv[1] + sign / 100.).clamp(0., 1.);
                    } else {
                        p.color[3] = (p.color[3] + sign / 100.).clamp(0., 1.);
                    }
                } else if matches!(code, ArrowLeft | ArrowRight) {
                    p.hsv[0] = (p.hsv[0] + sign / 360.).rem_euclid(1.);
                } else {
                    p.hsv[2] = (p.hsv[2] + sign / 100.).clamp(0., 1.);
                }
                p.color = rgba(p.hsv, p.color[3]);
                p.entry.text = hex(p.color);
                p.typing = false;
                return self.preview_color(s);
            }
            PhysicalKey::Code(
                winit::keyboard::KeyCode::Enter | winit::keyboard::KeyCode::NumpadEnter,
            ) => return self.finish_color(s, false),
            PhysicalKey::Code(winit::keyboard::KeyCode::Escape) => {
                return self.finish_color(s, true);
            }
            PhysicalKey::Code(winit::keyboard::KeyCode::Backspace) => {
                p.entry.text.pop();
                p.typing = true;
            }
            _ => {
                if let Some(text) = key.text {
                    for c in text.chars().filter(|c| *c == '#' || c.is_ascii_hexdigit()) {
                        if !p.typing || c == '#' {
                            p.entry.text = "#".into();
                            p.typing = true;
                        }
                        if c != '#' && p.entry.text.len() < 9 {
                            p.entry.text.push(c);
                        }
                    }
                }
            }
        }
        if p.typing
            && let Ok(c) = parse_color(&p.entry.text)
        {
            p.color = c;
            p.hsv = hsv(c);
            self.preview_color(s)?;
        }
        Ok(())
    }
    pub(super) fn picker_pointer(
        &mut self,
        s: &mut dyn SceneAdapter,
        pos: Vec2,
        press: bool,
        held: bool,
    ) -> io::Result<()> {
        let p = self.inspector.picker.as_mut().unwrap();
        if press {
            let (x, y) = (pos.x, pos.y);
            if !(8. ..328.).contains(&x) || !(90. ..524.).contains(&y) {
                return self.finish_color(s, true);
            }
            if (486. ..516.).contains(&y) {
                return self.finish_color(s, x < 192.);
            }
            if (96. ..120.).contains(&y) && (238. ..278.).contains(&x) {
                return self.finish_color(s, true);
            }
            if (407. ..436.).contains(&y) {
                if p.typing {
                    parse_color(&p.entry.text)?;
                }
                p.typing = false;
                return Ok(());
            }
            if (447. ..472.).contains(&y)
                && x >= 90.
                && let Some(&c) = self.inspector.recent.get(((x - 90.) / 38.) as usize)
            {
                p.color = c;
                p.hsv = hsv(c);
                p.entry.text = hex(c);
                p.typing = false;
                return self.preview_color(s);
            }
            p.channel = match (x as i32, y as i32) {
                (18..250, 132..364) => Some(0),
                (264..290, 132..364) => Some(1),
                (18..318, 376..396) => Some(2),
                _ => None,
            };
        }
        if !held && !press {
            p.channel = None;
        }
        let t = ((pos.y - 132.) / 231.).clamp(0., 1.);
        match p.channel {
            Some(0) => {
                p.hsv[1] = ((pos.x - 18.) / 231.).clamp(0., 1.);
                p.hsv[2] = 1. - t;
            }
            Some(1) => p.hsv[0] = t,
            Some(2) => p.color[3] = ((pos.x - 18.) / 299.).clamp(0., 1.),
            _ => return Ok(()),
        }
        p.color = rgba(p.hsv, p.color[3]);
        p.entry.text = hex(p.color);
        p.typing = false;
        self.preview_color(s)
    }
}
#[test]
fn color_preview_is_one_step_or_cancels() {
    #[derive(Edit)]
    struct Paint {
        #[edit(color)]
        tint: [f32; 4],
    }
    let color = [0.9, 0.4, 0.2, 0.6];
    assert_eq!(pixel(rgba(hsv(color), color[3])), pixel(color));
    let mut editor = Editor::default();
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Paint".into(), Paint { tint: color }.fields());
    editor.insert(&mut s, e.clone()).unwrap();
    for cancel in [false, true] {
        editor
            .press_row(&mut s, Row::Field("Paint".into(), "tint".into()), 200., 0.)
            .unwrap();
        for pos in [
            Vec2::new(97., 191.),
            Vec2::new(270., 243.),
            Vec2::new(40., 386.),
        ] {
            editor.picker_pointer(&mut s, pos, true, true).unwrap();
        }
        assert_ne!(s.entities["item-0001"], e);
        if cancel {
            editor.cancel();
            editor.restore_closed_color(&mut s).unwrap();
        } else {
            editor.finish_color(&mut s, false).unwrap();
        }
        if cancel {
            editor.history.redo(&mut s).unwrap();
            assert_ne!(s.entities["item-0001"], e);
        }
        editor.history.undo(&mut s).unwrap();
        assert_eq!(s.entities["item-0001"], e);
    }
    editor
        .press_row(&mut s, Row::Field("Paint".into(), "tint".into()), 200., 0.)
        .unwrap();
    editor
        .picker_pointer(&mut s, Vec2::new(97., 191.), true, true)
        .unwrap();
    e.transform.translation = Vec3::X;
    s.apply("item-0001", e.clone()).unwrap();
    editor.reloaded();
    editor.restore_closed_color(&mut s).unwrap();
    assert_eq!(s.entities["item-0001"], e);
}

impl InspectorState {
    pub(super) fn anchor_choice(&mut self, y: f32, height: f32) {
        if let Some(p) = &mut self.choice {
            p.top = (y + ROW).min(height - 145. - ROW * p.height()).max(92.);
        }
    }
    pub(super) fn scroll_choice(&mut self, wheel: f32) -> bool {
        let Some(popup) = self.choice.as_mut() else {
            return false;
        };
        let end = popup.matches().count().saturating_sub(1);
        popup.cursor = popup
            .cursor
            .saturating_add_signed(-wheel.signum() as isize)
            .min(end);
        true
    }
    pub(super) fn choosing(&self) -> bool {
        self.choice.is_some()
    }
    pub(super) fn picking(&self) -> bool {
        self.picker.is_some()
    }
    pub(super) fn close(&mut self) {
        self.source = None;
        self.choice = None;
        self.copy_job = None;
        self.history_list = false;
        self.reorder = None;
        self.reorder_original = None;
        self.menu = None;
        self.closing_picker = self.picker.is_some();
        self.filtering = false;
    }
}
impl Row {
    fn clipboard_kind(&self, e: &Entity) -> io::Result<String> {
        Ok(match self {
            Self::Axis(3..=5) => "rotation".into(),
            Self::Axis(_) => "axis".into(),
            Self::Field(c, k) => {
                let f = e
                    .components
                    .get(c)
                    .and_then(|fields| fields.get(k))
                    .ok_or_else(stale)?;
                let path = self.pointer(e)?;
                let variant = path.split('/').nth(5).ok_or_else(stale)?;
                format!("{variant}/{}", f.kind.as_str())
            }
            _ => return Err(stale()),
        })
    }
    fn copy_value(&self, e: &Entity) -> io::Result<String> {
        let json = serde_json::to_value(e)?;
        let payload = json.pointer(&self.pointer(e)?).ok_or_else(stale)?;
        Ok(serde_json::json!({"amper_type":self.clipboard_kind(e)?,"value":payload}).to_string())
    }
    fn pointer(&self, e: &Entity) -> io::Result<String> {
        let escape = |s: &str| s.replace('~', "~0").replace('/', "~1");
        Ok(match self {
            Self::Axis(i) => match i / 3 {
                0 => format!("/transform/translation/{}", i % 3),
                1 => "/transform/rotation".into(),
                _ => format!("/transform/scale/{}", i % 3),
            },
            Self::Field(c, k) => {
                let field = e
                    .components
                    .get(c)
                    .and_then(|v| v.get(k))
                    .ok_or_else(stale)?;
                let path = match field.value {
                    Value::Int { .. } => "Int/value",
                    Value::Choice { .. } => "Choice/selected",
                    Value::Asset { .. } => "Asset/path",
                    Value::Number(_) => "Number",
                    Value::Bool(_) => "Bool",
                    Value::Text(_) => "Text",
                    Value::Vec2(_) => "Vec2",
                    Value::Vec3(_) => "Vec3",
                    Value::Color(_) => "Color",
                    Value::Dictionary { .. } => "Dictionary/items",
                    Value::Array { .. } => "Array/items",
                    Value::Group(_) => return Err(stale()),
                };
                format!("/components/{}/{}/value/{path}", escape(c), escape(k))
            }
            _ => return Err(stale()),
        })
    }
}
impl Editor {
    fn paste_value(&mut self, s: &mut dyn SceneAdapter, row: &Row, text: &str) -> io::Result<()> {
        let value: serde_json::Value = serde_json::from_str(text)?;
        let mut doc = self.snapshots(s)?;
        for e in doc.values_mut() {
            let payload = if let Some(kind) = value.get("amper_type") {
                if kind != &row.clipboard_kind(e)? {
                    return Err(io::Error::other("Incompatible property type"));
                }
                value.get("value").ok_or_else(stale)?
            } else {
                &value
            };
            let path = row.pointer(e)?;
            let mut json = serde_json::to_value(&*e)?;
            *json.pointer_mut(&path).ok_or_else(stale)? = payload.clone();
            let updated: Entity = serde_json::from_value(json)?;
            if let Row::Field(c, k) = row
                && let Some(f) = updated.components.get(c).and_then(|fields| fields.get(k))
                && f.node_component().is_some()
                && let Value::Text(path) = &f.value
                && !f.accepts_node(s, path)
            {
                return Err(io::Error::other("Incompatible node"));
            }
            if let Row::Field(c, k) = row
                && let Value::Asset { path, .. } = &updated.components[c][k].value
                && !path.is_empty()
            {
                self.inspector.validate_asset(path)?;
            }
            e.components = updated.components;
            e.transform = updated.transform;
        }
        self.apply_selection(s, doc)
    }
    pub(super) fn open_menu(&mut self, row: &Row, p: Vec2, height: f32) {
        if self.scrub.is_some() || self.drag.is_some() {
            return;
        }
        self.cancel();
        let menu_row = match row {
            Row::Axis(i) => Row::Axis(i + axis_at(p.x, 3)),
            Row::Field(..) => row.clone(),
            Row::Layers(c, k, _) => Row::Field(c.clone(), k.clone()),
            _ => return,
        };
        self.inspector_focus = true;
        self.property_focus = Some(if matches!(row, Row::Layers(..)) {
            self.focus_action = 0;
            row.clone()
        } else {
            menu_row.clone()
        });
        self.inspector.menu = Some((menu_row, p.y.min(height - 299.).max(92.)));
    }
    pub(super) fn menu_action(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        pos: Vec2,
    ) -> io::Result<()> {
        let (row, y) = self.inspector.menu.take().ok_or_else(stale)?;
        if pos.y < y || !(10. ..326.).contains(&pos.x) {
            return Ok(());
        }
        self.property_action(s, cx, row, ((pos.y - y) / ROW) as usize)
    }
    pub(super) fn property_action(
        &mut self,
        s: &mut dyn SceneAdapter,
        cx: &mut PresentCx<'_>,
        row: Row,
        action: usize,
    ) -> io::Result<()> {
        let row = match row {
            Row::Layers(c, k, _) => Row::Field(c, k),
            other => other,
        };
        let e = self
            .selected
            .as_ref()
            .and_then(|id| s.read(id))
            .ok_or_else(stale)?;
        let path = row.pointer(&e)?;
        match action {
            0 => {
                cx.clipboard.copy(&row.copy_value(&e)?);
                self.status = "Copied value".into();
            }
            1 => self.paste_value(
                s,
                &row,
                &cx.clipboard
                    .paste()
                    .ok_or_else(|| io::Error::other("Clipboard empty"))?,
            )?,
            2 if self
                .snapshots(s)?
                .keys()
                .any(|key| placed_view(s, key).is_some_and(|e| self.changed_row(&e, &row))) =>
            {
                self.reset_row(s, &row)?
            }
            3 => {
                cx.clipboard.copy(&path);
                self.status = "Copied property path".into();
            }
            4 => {
                if let Row::Field(c, k) = row {
                    self.inspector.toggle_pin(c, k)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
#[test]
fn value_clipboard_preserves_schema_and_escapes_pointer() {
    #[derive(Edit)]
    struct Count {
        amount: i64,
    }
    let mut e = Entity::default();
    e.components
        .insert("A/~".into(), Count { amount: 3 }.fields());
    let row = Row::Field("A/~".into(), "amount".into());
    assert_eq!(
        row.pointer(&e).unwrap(),
        "/components/A~1~0/amount/value/Int/value"
    );
    assert_eq!(Row::Axis(4).pointer(&e).unwrap(), "/transform/rotation");
    let mut editor = Editor::default();
    let mut s = JsonScene::new(Default::default(), Document::new());
    editor.insert(&mut s, e.clone()).unwrap();
    assert!(editor.paste_value(&mut s, &row, "false").is_err());
    let copied = row.copy_value(&e).unwrap();
    assert!(editor.paste_value(&mut s, &Row::Axis(0), &copied).is_err());
    editor.paste_value(&mut s, &row, "8").unwrap();
    editor.paste_value(&mut s, &row, &copied).unwrap();
    assert_eq!(s.entities["item-0001"], e);
    editor.history.undo(&mut s).unwrap();
    assert_eq!(
        s.entities["item-0001"].components["A/~"]["amount"].value,
        Value::Int { value: 8, step: 1 }
    );
    editor.history.undo(&mut s).unwrap();
    assert_eq!(s.entities["item-0001"], e);
}

#[test]
fn transform_wells_select_the_axis_in_each_row() {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor.insert(&mut scene, Entity::default()).unwrap();
    let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 24).rows;
    let vectors: Vec<_> = rows
        .iter()
        .filter_map(|(row, _, _)| match row {
            Row::Axis(i) => Some(*i),
            _ => None,
        })
        .collect();
    assert_eq!(vectors, [0, 3, 6]);
    for base in vectors {
        for j in 0..3 {
            let x = SPLIT + j as f32 * CELL + 25.;
            editor
                .press_at(&mut scene, Row::Axis(base), x, 0., 10.)
                .unwrap();
            assert!(editor.entry.take().unwrap().row == Row::Axis(base + j));
        }
    }
}

#[test]
fn changed_filter_previews_prefab_and_restores_fold() {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut base = Entity::default();
    base.transform.translation = Vec3::X;
    let mut instance = base.clone();
    instance.prefab = Some(Prefab {
        source_axes: Default::default(),
        child: Default::default(),
        file: "block.prefab".into(),
        base: Box::new(base),
    });
    instance.transform.translation.y = 2.;
    editor.insert(&mut scene, instance.clone()).unwrap();
    editor.inspector.fold_transform = true;
    editor.inspector.changed_only = true;
    let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 24).rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(editor.reset_preview(&instance, &rows[1].0), "1, 0, 0");
    editor.reset_row(&mut scene, &rows[1].0).unwrap();
    assert!(
        editor
            .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 24)
            .rows
            .is_empty()
    );
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"], instance);
    editor.inspector.changed_only = false;
    assert_eq!(
        editor
            .layout(&scene, Mat4::IDENTITY, Vec2::ONE, 24)
            .rows
            .len(),
        1
    );
}
#[test]
fn history_restores_each_offset() {
    let mut editor = Editor::default();
    let mut s = JsonScene::new(Default::default(), Document::new());
    for offset in [2, 1] {
        editor.insert(&mut s, Entity::default()).unwrap();
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
        editor.scroll = offset;
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
    }
    for (x, expected) in [(20., 2), (43., 1)] {
        editor.inspector_header(&s, Vec2::new(x, 30.));
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
        assert_eq!(editor.scroll, expected);
        editor.inspector_header(&s, Vec2::new(60., 60.));
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
        assert_eq!(editor.scroll, expected);
        editor.inspector.filter = "scale".into();
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
        editor.inspector.filter.clear();
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 2);
        assert_eq!(editor.scroll, expected);
    }
}

impl InspectorState {
    pub(super) fn workspace(&mut self, base: &std::path::Path) {
        let file = base.join(".scratch/inspector-pins.json");
        if self.workspace.as_ref() != Some(&file) {
            self.favorites = std::fs::read(&file)
                .ok()
                .and_then(|data| serde_json::from_slice(&data).ok())
                .unwrap_or_default();
            self.workspace = Some(file);
        }
    }
    fn toggle_pin(&mut self, c: String, k: String) -> io::Result<()> {
        let mut next = self.favorites.clone();
        if !next.remove(&(c.clone(), k.clone())) {
            next.insert((c, k));
        }
        if let Some(file) = &self.workspace {
            std::fs::create_dir_all(file.parent().ok_or_else(stale)?)?;
            let bytes = serde_json::to_vec(&next)?;
            #[cfg(not(target_arch = "wasm32"))]
            if file.try_exists()? {
                let disk = std::fs::read(file)?;
                if serde_json::from_slice::<std::collections::BTreeSet<(String, String)>>(&disk)?
                    != self.favorites
                {
                    return Err(io::Error::other(
                        "Pins changed on disk. Reopen the project.",
                    ));
                }
                save_if_unchanged(file, &disk, &bytes)?;
            } else {
                use std::io::Write;
                std::fs::File::create_new(file)?.write_all(&bytes)?;
            }
            #[cfg(target_arch = "wasm32")]
            std::fs::write(file, bytes)?;
        }
        self.favorites = next;
        Ok(())
    }
}

#[test]
fn pinned_field_stays_above_folded_component() {
    #[derive(Edit)]
    struct Lamp {
        power: u8,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Lamp".into(), Lamp { power: 4 }.fields());
    editor.insert(&mut scene, e).unwrap();
    editor.folded_components.insert("Lamp".into());
    editor
        .inspector
        .toggle_pin("Lamp".into(), "power".into())
        .unwrap();
    let rows = editor.layout(&scene, Mat4::IDENTITY, Vec2::ONE, 20).rows;
    assert!(matches!(&rows[1].0,Row::Field(_,key) if key=="power"));
    assert_eq!(
        rows.iter()
            .filter(|r| matches!(r.0, Row::Field(..)))
            .count(),
        1
    );
}

#[test]
fn step_clamps_before_commit_and_undo() {
    #[derive(Edit)]
    struct Limits {
        #[edit(range(0, 10))]
        count: i64,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    e.components
        .insert("Limits".into(), Limits { count: 6 }.fields());
    e.components
        .get_mut("Limits")
        .unwrap()
        .get_mut("count")
        .unwrap()
        .value = Value::Int { value: 6, step: 3 };
    editor.insert(&mut scene, e.clone()).unwrap();
    editor
        .press_at(
            &mut scene,
            Row::Field("Limits".into(), "count".into()),
            310.,
            0.,
            3.,
        )
        .unwrap();
    assert_eq!(
        scene.entities["item-0001"].components["Limits"]["count"].value,
        Value::Int { value: 9, step: 3 }
    );
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"], e);
}

struct ChoicePopup {
    top: f32,
    entry: Entry,
    variants: Vec<String>,
    query: String,
    cursor: usize,
}
impl ChoicePopup {
    fn matches(&self) -> impl Iterator<Item = &String> {
        let query = self.query.to_lowercase();
        self.variants
            .iter()
            .filter(move |v| v.to_lowercase().contains(&query))
    }
    fn height(&self) -> f32 {
        1. + self.matches().take(6).count().max(1) as f32
    }
    fn start(&self) -> usize {
        self.cursor.saturating_sub(5)
    }
}
impl Editor {
    pub(super) fn assign_tree_target(
        &mut self,
        s: &mut dyn SceneAdapter,
        id: &str,
    ) -> io::Result<bool> {
        let Some(popup) = self.inspector.choice.as_mut() else {
            return Ok(false);
        };
        let Some(f) = popup.entry.field().filter(|f| f.node_component().is_some()) else {
            return Ok(false);
        };
        if !f.accepts_node(s, id) {
            return Err(io::Error::other("Incompatible node"));
        }
        popup.query.clear();
        let i = popup
            .variants
            .iter()
            .position(|v| v == id)
            .ok_or_else(stale)?;
        self.commit_choice(s, i)?;
        Ok(true)
    }
    fn commit_choice(&mut self, s: &mut dyn SceneAdapter, index: usize) -> io::Result<()> {
        let popup = self.inspector.choice.take().ok_or_else(stale)?;
        let Some(choice) = popup.matches().nth(index) else {
            return Ok(());
        };
        let Row::Field(c, k) = &popup.entry.row else {
            return Err(stale());
        };
        let mut doc = self.snapshots(s)?;
        if doc != popup.entry.original {
            return Err(stale());
        }
        for entity in doc.values_mut() {
            let field = field_mut(entity, c, k)?;
            if field.accepts_node(s, choice) {
                field.value = Value::Text(choice.clone());
                continue;
            }
            let Value::Choice { selected, variants } = &mut field.value else {
                return Err(stale());
            };
            if !variants.contains(choice) {
                return Err(stale());
            }
            selected.clone_from(choice);
        }
        self.apply_selection(s, doc)
    }
    pub(super) fn choice_key(
        &mut self,
        s: &mut dyn SceneAdapter,
        key: KeyStroke,
    ) -> io::Result<()> {
        let popup = self.inspector.choice.as_mut().ok_or_else(stale)?;
        let PhysicalKey::Code(code) = key.physical else {
            return Ok(());
        };
        use winit::keyboard::KeyCode::{Backspace, Enter, Escape, NumpadEnter};
        match code {
            Escape => self.inspector.choice = None,
            Enter | NumpadEnter => {
                let index = popup.cursor;
                return self.commit_choice(s, index);
            }
            winit::keyboard::KeyCode::ArrowUp => popup.cursor = popup.cursor.saturating_sub(1),
            winit::keyboard::KeyCode::ArrowDown => {
                let end = popup.matches().count().saturating_sub(1);
                popup.cursor = (popup.cursor + 1).min(end);
            }
            Backspace => {
                popup.query.pop();
                popup.cursor = 0;
            }
            _ => {
                if let Some(t) = key.text {
                    popup.query.extend(t.chars().filter(|c| !c.is_control()));
                    popup.cursor = 0;
                }
            }
        }
        Ok(())
    }
    pub(super) fn choice_click(&mut self, s: &mut dyn SceneAdapter, p: Vec2) -> io::Result<()> {
        let popup = self.inspector.choice.as_ref().ok_or_else(stale)?;
        if (10. ..326.).contains(&p.x)
            && (popup.top..popup.top + popup.height() * ROW).contains(&p.y)
        {
            let i = ((p.y - popup.top) / ROW) as usize;
            if i == 0 {
                return Ok(());
            }
            return self.commit_choice(
                s,
                self.inspector.choice.as_ref().ok_or_else(stale)?.start() + i - 1,
            );
        }
        self.inspector.choice = None;
        Ok(())
    }
}

#[test]
fn nested_groups_remember_child_folds_when_parent_closes() {
    #[derive(Edit)]
    struct Lamp {
        power: f32,
    }
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut e = Entity::default();
    let mut fields = Lamp { power: 1. }.fields();
    let power = fields.remove("power").unwrap();
    fields.insert("light.spot.power".into(), power);
    e.components.insert("Appearance".into(), fields);
    editor.insert(&mut scene, e).unwrap();
    let group = |path: &str| Row::Group("Appearance".into(), path.into());
    let visible = |editor: &mut Editor, scene: &JsonScene| {
        editor
            .layout(scene, Mat4::IDENTITY, Vec2::ONE, 24)
            .rows
            .iter()
            .any(|(r, _, _)| matches!(r, Row::Field(..)))
    };
    editor.click(&mut scene, group("light")).unwrap();
    assert!(!visible(&mut editor, &scene));
    editor.click(&mut scene, group("light.spot")).unwrap();
    assert!(visible(&mut editor, &scene));
    editor.click(&mut scene, group("light")).unwrap();
    assert!(!visible(&mut editor, &scene));
    editor.click(&mut scene, group("light")).unwrap();
    assert!(visible(&mut editor, &scene));
}

#[test]
fn invalid_last_sample_discards_the_preview() {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor.insert(&mut scene, Entity::default()).unwrap();
    editor.press_row(&mut scene, Row::Axis(6), 20., 0.).unwrap();
    editor.sample_scrub(&mut scene, 120.).unwrap();
    assert!(editor.sample_scrub(&mut scene, -80.).is_err());
    editor.release_scrub(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"].transform.scale, Vec3::ONE);
}
fn mixed_range<'a>(mut values: impl Iterator<Item = &'a Value>) -> Option<String> {
    match values.next()? {
        Value::Int { value, .. } => {
            let (mut lo, mut hi) = (*value, *value);
            for v in values {
                let Value::Int { value, .. } = v else {
                    return None;
                };
                lo = lo.min(*value);
                hi = hi.max(*value);
            }
            Some(format!("{lo}..{hi}"))
        }
        Value::Number(n) => {
            let (mut lo, mut hi) = (*n, *n);
            for v in values {
                let Value::Number(n) = v else { return None };
                lo = lo.min(*n);
                hi = hi.max(*n);
            }
            Some(format!("{lo}..{hi}"))
        }
        _ => None,
    }
}

impl InspectorState {
    fn validate_asset(&self, text: &str) -> io::Result<()> {
        use std::path::{Component, Path};
        let normalized = text.replace('\\', "/");
        let relative = Path::new(&normalized);
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
            || normalized.contains(':')
        {
            return Err(io::Error::other("Use a project-relative path"));
        }
        if let Some(root) = self
            .workspace
            .as_deref()
            .and_then(|file| file.parent()?.parent())
        {
            let file = root.join(relative);
            if !file.is_file() || !file.canonicalize()?.starts_with(root.canonicalize()?) {
                return Err(io::Error::other("Choose an existing project file"));
            }
        }
        Ok(())
    }
}
#[test]
fn project_asset_paths_are_confined() {
    let mut state = InspectorState::default();
    state.workspace(std::path::Path::new(env!("CARGO_MANIFEST_DIR")));
    assert!(state.validate_asset("Cargo.toml").is_ok());
    for invalid in [
        "/tmp/file.png",
        "C:/test.png",
        "../Cargo.toml",
        "missing.png",
    ] {
        assert!(state.validate_asset(invalid).is_err());
    }
}

#[test]
fn history_excludes_deleted_parents_with_live_children() {
    let mut s = JsonScene::new(Default::default(), Document::new());
    let mut editor = Editor::default();
    for id in ["a", "a/b", "c"] {
        s.entities.insert(id.into(), Entity::default());
        editor.select_many([id.to_owned()]);
        editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 20);
    }
    s.entities.remove("a");
    editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 20);
    assert_eq!(editor.inspector.visits, ["a/b", "c"]);
    editor.inspector_header(&s, Vec2::new(258., 30.));
    let rows = editor.layout(&s, Mat4::IDENTITY, Vec2::ONE, 20).rows;
    editor
        .press_row(&mut s, rows[1].0.clone(), 160., 0.)
        .unwrap();
    assert_eq!(editor.selected.as_deref(), Some("a/b"));
    assert!(!editor.inspector.history_list);
}

#[test]
fn toggle_rolls_back_scrub_before_hidden_frame() {
    let mut editor = Editor {
        active: true,
        ..Default::default()
    };
    let mut scene = JsonScene::new(Default::default(), Document::new());
    editor.insert(&mut scene, Entity::default()).unwrap();
    editor.press_row(&mut scene, Row::Axis(6), 20., 0.).unwrap();
    editor.sample_scrub(&mut scene, 120.).unwrap();
    assert_ne!(scene.entities["item-0001"].transform.scale, Vec3::ONE);
    editor.key(&KeyStroke::text(winit::keyboard::KeyCode::F3, "", true));
    editor.restore_closed_color(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0001"].transform.scale, Vec3::ONE);
}

#[test]
fn node_chooser_filters_and_follows_moves() -> io::Result<()> {
    let mut editor = Editor::default();
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut lamp = Entity::default();
    lamp.components.insert("Light".into(), Component::new());
    scene.spawn("rig/key", lamp)?;
    let mut owner = Entity::default();
    owner.components.insert(
        "Rig".into(),
        [("target".into(), Field::node("", "Light"))].into(),
    );
    scene.spawn("camera", owner)?;
    editor.select_many(["camera".into()]);
    editor.press_row(
        &mut scene,
        Row::Field("Rig".into(), "target".into()),
        170.,
        0.,
    )?;
    assert_eq!(
        editor.inspector.choice.as_ref().unwrap().variants,
        ["", "rig/key"]
    );
    assert!(editor.assign_tree_target(&mut scene, "camera").is_err());
    assert!(editor.assign_tree_target(&mut scene, "rig/key")?);
    tree::rename(&mut scene, &mut editor.history, "rig", "studio")?;
    assert_eq!(
        scene.entities["camera"].components["Rig"]["target"].value,
        Value::Text("studio/key".into())
    );
    editor.history.undo(&mut scene)?;
    assert_eq!(
        scene.entities["camera"].components["Rig"]["target"].value,
        Value::Text("rig/key".into())
    );
    Ok(())
}

#[test]
fn signed_transform_readouts_preserve_neighboring_values() {
    for n in [-1234.567_f32, -1234.568, -0.000123, 0.00000123, 2.018634] {
        assert_eq!(compact_float(n).parse::<f32>().unwrap(), n);
    }
    assert_eq!(axis_digits(-0.123456), "-0.123");
    assert_eq!(axis_digits(-0.00001234), "-1.2e-5");
    assert_eq!(compact_float(-1234.567), "-1234.567");
    assert_eq!(compact_float(-0.000123), "-0.000123");
}

impl Editor {
    pub(super) fn row_axes(&self, s: &dyn SceneAdapter, row: &Row) -> usize {
        match row {
            Row::Axis(_) => 3,
            Row::Field(c, k) => self
                .selected
                .as_deref()
                .and_then(|id| s.inspect(id))
                .and_then(|e| {
                    e.components
                        .get(c)?
                        .get(k)
                        .and_then(|f| vector(&f.value))
                        .map(<[f32]>::len)
                })
                .unwrap_or(1),
            _ => 1,
        }
    }
    // Primary edit, then the same secondary buttons exposed to the pointer.
    pub(super) fn action_cells(&self, s: &dyn SceneAdapter, row: &Row) -> Vec<(f32, f32)> {
        let primary = (SPLIT + 25. + CELL * self.focus_axis as f32, 0.);
        let Some(e) = self.selected.as_deref().and_then(|id| s.inspect(id)) else {
            return vec![primary];
        };
        self.cells_for(row, &e, || {
            self.selection().any(|id| {
                s.inspect(id)
                    .is_some_and(|entity| self.changed_row(&entity, row))
            })
        })
    }
    fn cells_for(&self, row: &Row, e: &Entity, changed: impl FnOnce() -> bool) -> Vec<(f32, f32)> {
        let mut cells = vec![(SPLIT + 25. + CELL * self.focus_axis as f32, 0.)];
        match row {
            Row::Layers(_, _, 0) => {
                return LAYER_ACTIONS
                    .iter()
                    .map(|(x, w, _)| (x + w / 2., *w))
                    .chain([(301., 46.)])
                    .collect();
            }
            Row::Layers(..) => return (0..8).map(|col| (31.5 + 39. * col as f32, 39.)).collect(),
            Row::Resource(..) => cells[0] = (255., 100.),
            Row::Component(_) => cells.push((312., 24.)),
            Row::Element(..) => cells.extend([(60., 96.), (280., 24.), (310., 24.)]),
            Row::Key(..) => cells.extend([(60., 96.), (310., 24.)]),
            Row::Field(c, k) => {
                if let Some(f) = e.components.get(c).and_then(|m| m.get(k)) {
                    if matches!(f.value, Value::Asset { .. }) {
                        cells.push((60., 60.));
                    }
                    if collections::size(&f.value).is_some() {
                        cells.extend([(205., 22.), (270., 22.), (310., 24.)]);
                    }
                }
            }
            _ => {}
        }
        if matches!(row, Row::Axis(_) | Row::Field(..)) {
            if changed() {
                cells.push((105., 22.));
            }
            if self.inspector.keying && key_target(row, "", e).is_some() {
                cells.push((16., 16.));
            }
        }
        cells
    }
    pub(super) fn focus_ring(
        &self,
        s: &dyn SceneAdapter,
        rows: &[(Row, String, String)],
        left: f32,
        count: usize,
    ) -> Option<Rect> {
        if !self.inspector_focus || self.inspector.picking() || self.inspector.menu.is_some() {
            return None;
        }
        let key = self.property_focus.as_ref()?;
        let i = rows
            .iter()
            .position(|(r, _, _)| match (r, key) {
                (Row::Axis(a), Row::Axis(b)) => a / 3 == b / 3,
                _ => r == key,
            })?
            .checked_sub(self.scroll)?;
        if i >= count {
            return None;
        }
        let (x, width) =
            if self.focus_action > 0 || matches!(key, Row::Resource(..) | Row::Layers(..)) {
                let (x, w) = *self.action_cells(s, key).get(self.focus_action)?;
                (x - w / 2., w)
            } else if self.focus_vector {
                (SPLIT + self.focus_axis as f32 * CELL, CELL - 2.)
            } else {
                (9., 318.)
            };
        Some(Rect::new(
            Vec2::new(left + x, 92. + i as f32 * ROW),
            Vec2::new(width, 26.),
        ))
    }
}

// The debugger owns its drafts and commits. Share the inspector's rendering
// and color conversion without creating local scene history entries.
impl Editor {
    pub fn property_caption(name: &str) -> String {
        caption(name)
    }
    pub fn property_well(
        frame: &mut DevOverlay,
        pos: Vec2,
        width: f32,
        axis: Option<usize>,
        text: String,
        active: bool,
    ) {
        let mut fill = |x, y, w, h, c: u32| {
            frame.images.push((
                Rect::new(Vec2::new(x, y), Vec2::new(w, h)),
                format!("inspector/rgba/{c:08x}"),
            ))
        };
        let pad = if let Some(j) = axis {
            axis_well(
                &mut fill,
                &mut |x, y, t, c| frame.labels.push((Vec2::new(x, y), t, c)),
                pos.x,
                pos.y,
                width,
                j,
                active,
            );
            16.
        } else {
            fill(
                pos.x,
                pos.y - 2.,
                width,
                25.,
                if active { 0x294861ff } else { 0x222c3aff },
            );
            5.
        };
        frame
            .fitted_values
            .push((pos + Vec2::X * pad, text, INK, width - pad - 4.));
    }
    pub fn property_swatch(color: [f32; 4]) -> String {
        format!("inspector/rgba/{:08x}", swatch(color))
    }
    pub fn property_hsv(color: [f32; 4]) -> [f32; 3] {
        hsv(color)
    }
    pub fn property_picker(
        &mut self,
        frame: &mut DevOverlay,
        pos: Vec2,
        width: f32,
        hsv: [f32; 3],
        alpha: f32,
    ) -> [f32; 4] {
        let color = rgba(hsv, alpha);
        self.inspector.material_picker = Some((color, hsv[0]));
        frame.images.push((
            Rect::new(pos, Vec2::new(width, width * 0.88)),
            "inspector/picker".into(),
        ));
        let mut mark = |x, y, w, h| {
            frame.images.push((
                Rect::new(
                    pos + Vec2::new(x, y) * width / 300.,
                    Vec2::new(w, h) * width / 300.,
                ),
                "inspector/rgba/ffffffff".into(),
            ))
        };
        mark(231. * hsv[1] - 4., 231. * (1. - hsv[2]), 9., 2.);
        mark(242., 231. * hsv[0], 34., 2.);
        mark(299. * alpha, 242., 2., 22.);
        color
    }
}

fn axis_well(
    fill: &mut impl FnMut(f32, f32, f32, f32, u32),
    label: &mut impl FnMut(f32, f32, String, [f32; 4]),
    x: f32,
    y: f32,
    width: f32,
    j: usize,
    active: bool,
) {
    fill(
        x,
        y - 2.,
        width,
        25.,
        if active { 0x294861ff } else { 0x222c3aff },
    );
    fill(
        x,
        y - 2.,
        2.,
        25.,
        [0xe46c70ff, 0x75cf88ff, 0x619dfaff, 0xb49aeaff][j],
    );
    label(
        x + 3.,
        y,
        ["x", "y", "z", "w"][j].into(),
        AXES.get(j).copied().unwrap_or(INK),
    );
}

use crate::ui::accessibility::FieldKind;
pub(super) use crate::ui::accessibility::InspectorField;

impl Editor {
    pub(super) fn focused_field(&self, rows: &[(Row, String, String)]) -> Option<InspectorField> {
        if !self.inspector_focus {
            return None;
        }
        let key = self.property_focus.as_ref()?;
        self.accessible_fields
            .iter()
            .find(|f| {
                f.cell == self.focus_action
                    && (f.cell > 0 || f.axis == self.focus_axis)
                    && match (&rows[f.index].0, key) {
                        (Row::Axis(i), Row::Axis(j)) => i / 3 == j / 3,
                        (row, key) => row == key,
                    }
            })
            .cloned()
    }
    pub(super) fn invalidate_editor_drafts(&mut self) {
        self.inspector.history_generation = self.inspector.history_generation.wrapping_add(1);
        self.inspector.slot_edits.clear();
        self.inspector.array_generation.clear();
        self.accessible_edit = None;
    }
    fn array_slot(&self, owner: &str, c: &str, k: &str, index: usize, len: usize) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (
            owner,
            c,
            k,
            index,
            len,
            self.inspector
                .array_generation
                .get(&(owner.to_owned(), c.to_owned(), k.to_owned())),
        )
            .hash(&mut hash);
        hash.finish()
    }
    fn member_token(slot: u64, atom: &Atom) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        slot.hash(&mut hash);
        std::mem::discriminant(atom).hash(&mut hash);
        match atom {
            Atom::Bool(v) => v.hash(&mut hash),
            Atom::Int(v) => v.hash(&mut hash),
            Atom::Text(v) => v.hash(&mut hash),
            Atom::Number(v) => v.to_bits().hash(&mut hash),
        }
        hash.finish()
    }
    pub(super) fn access_fields(
        &self,
        s: &dyn SceneAdapter,
        rows: &[(Row, String, String)],
        left: f32,
        ratio: f32,
    ) -> Vec<InspectorField> {
        use FieldKind::*;
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        for id in self.selection() {
            id.hash(&mut hash)
        }
        self.inspector.history_generation.hash(&mut hash);
        let selection = hash.finish();
        let protected = self.selection().any(|id| self.protected_child(s, id));
        let mut fields = Vec::new();
        let Some(owner) = &self.selected else {
            return fields;
        };
        let Some(e) = s.inspect(owner) else {
            return fields;
        };
        let others: Vec<_> = self
            .selection()
            .filter(|id| *id != owner)
            .filter_map(|id| s.inspect(id))
            .collect();
        for (index, (row, label, display)) in rows.iter().enumerate() {
            if matches!(row, Row::Info) {
                continue;
            }
            let collection = match row {
                Row::Key(c, k, ..) | Row::Element(c, k, _) | Row::Field(c, k) => e
                    .components
                    .get(c)
                    .and_then(|m| m.get(k))
                    .map(|f| &f.value)
                    .filter(|v| collections::size(v).is_some()),
                _ => None,
            };
            let disabled = collection.is_some() && !others.is_empty()
                || protected && !matches!(row, Row::Group(..) | Row::Component(_));
            // Dictionary keys are stable. For arrays bind the DOM input to
            // the slot generation, independently of ordinary value commits.
            let revision = match (row, collection) {
                (Row::Element(c, k, i), Some(Value::Array { items, .. })) => {
                    let slot = self.array_slot(owner, c, k, *i, items.len());
                    let Some(atom) = items.get(*i) else { continue };
                    let current = Self::member_token(slot, atom);
                    Some(self.inspector.slot_edits.get(&slot).map_or(
                        current,
                        |&(expected, original)| {
                            if expected == current {
                                original
                            } else {
                                let mut hash = std::collections::hash_map::DefaultHasher::new();
                                (expected, current).hash(&mut hash);
                                hash.finish()
                            }
                        },
                    ))
                }
                _ => None,
            };
            let cells = self.cells_for(row, &e, || {
                self.changed_row(&e, row) || others.iter().any(|o| self.changed_row(o, row))
            });
            let axes_count = match row {
                Row::Axis(_) => 3,
                Row::Field(c, k) => e
                    .components
                    .get(c)
                    .and_then(|m| m.get(k))
                    .and_then(|f| vector(&f.value))
                    .map_or(1, <[f32]>::len),
                _ => 1,
            };
            let mut add =
                |axis: usize, cell: usize, name: String, value: String, kind: FieldKind| {
                    let (x, w) = if cell > 0 || matches!(row, Row::Resource(..)) {
                        let (center, w) = cells[cell];
                        (center - w / 2., w)
                    } else if axes_count > 1 {
                        (SPLIT + CELL * axis as f32, CELL)
                    } else {
                        match row {
                            Row::Element(..) => (SPLIT, 145.),
                            Row::Key(..) => (SPLIT, 175.),
                            Row::Component(_) => (9., 280.),
                            Row::Field(..) if collection.is_some() => (SPLIT, 72.),
                            Row::Field(..) => (SPLIT, 207.),
                            _ => (9., 318.),
                        }
                    };
                    let viewport = self.logical_height.max(92.);
                    let y = 92. + (index as f32 - self.scroll as f32) * ROW;
                    let top = y.clamp(92., viewport);
                    let bottom = (y + ROW).clamp(92., viewport);
                    let scale = self.dock_scale;
                    let bounds = crate::ui::accesskit::Rect::new(
                        ((left + x * ratio) * scale).into(),
                        (top * scale).into(),
                        ((left + (x + w) * ratio) * scale).into(),
                        (bottom * scale).into(),
                    );
                    fields.push(InspectorField {
                        disabled: disabled || protected && cell > 0,
                        selection,
                        revision,
                        owner: owner.clone(),
                        index,
                        axis,
                        cell,
                        name,
                        value,
                        kind,
                        bounds,
                    });
                };
            let name = match row {
                Row::Field(c, k) | Row::Group(c, k) => format!("{c} {k}"),
                Row::Element(c, k, i) => format!("{c} {k} item {i}"),
                Row::Key(c, k, _, _) => format!("{c} {k} key {label}"),
                Row::Resource(c, k) => format!("Make {c} {k} local"),
                _ => label.trim_start_matches("* ").trim().to_string(),
            };
            let mut value = display.clone();
            let kind = match row {
                Row::Transform => Fold(!self.inspector.fold_transform),
                Row::Component(c) => Fold(!self.folded_components.contains(c)),
                Row::Add => Fold(self.adding),
                Row::Group(c, k) => Fold(self.groups.contains(&(c.clone(), k.clone()))),
                Row::Field(c, k) => {
                    let Some(field) = e.components.get(c).and_then(|m| m.get(k)) else {
                        continue;
                    };
                    let mixed = others.iter().any(|o| {
                        o.components
                            .get(c)
                            .and_then(|m| m.get(k))
                            .is_none_or(|f| f.value != field.value)
                    });
                    if mixed {
                        value = "Mixed".into()
                    }
                    match &field.value {
                        Value::Bool(_) => Toggle,
                        Value::Choice { .. } => Button,
                        Value::Array { .. } | Value::Dictionary { .. } => {
                            Fold(!self.inspector.collapsed.contains(&(c.clone(), k.clone())))
                        }
                        Value::Asset { path, .. } if !mixed => {
                            value = path.clone();
                            Edit
                        }
                        Value::Group(_) => continue,
                        _ => Edit,
                    }
                }
                Row::Element(..) | Row::Key(..)
                    if matches!(
                        collection,
                        Some(
                            Value::Array {
                                element: Atom::Bool(_),
                                ..
                            } | Value::Dictionary {
                                element: Atom::Bool(_),
                                ..
                            }
                        )
                    ) =>
                {
                    Toggle
                }
                Row::Axis(_) | Row::Key(..) | Row::Element(..) => Edit,
                _ => Button,
            };
            if axes_count > 1 {
                for axis in 0..axes_count {
                    let read = |entity: &Entity| match row {
                        Row::Axis(i) => Some(axes(entity, *i)[axis]),
                        Row::Field(c, k) => vector(&entity.components.get(c)?.get(k)?.value)?
                            .get(axis)
                            .copied(),
                        _ => None,
                    };
                    let v = read(&e);
                    let value = if others.iter().any(|o| read(o) != v) {
                        "Mixed".into()
                    } else {
                        v.unwrap_or_default().to_string()
                    };
                    add(
                        axis,
                        0,
                        format!("{name} {}", ["X", "Y", "Z"][axis]),
                        value,
                        Edit,
                    );
                }
            } else {
                add(0, 0, name.clone(), value, kind);
            }
            if disabled {
                continue;
            }
            for (cell, &(x, _)) in cells.iter().enumerate().skip(1) {
                if let Row::Field(c, k) = row
                    && let Some(len) = collection.and_then(collections::size)
                {
                    let page = self
                        .inspector
                        .pages
                        .get(&(c.clone(), k.clone()))
                        .copied()
                        .unwrap_or_default();
                    if (x == 205. && page == 0)
                        || (x == 270. && (page + 1) * collections::PAGE >= len)
                    {
                        continue;
                    }
                }
                let (verb, kind, value) = match x as i32 {
                    16 => ("Insert keyframe", Button, String::new()),
                    105 => ("Reset", Button, String::new()),
                    60 if matches!(row, Row::Key(..)) => ("Rename", Edit, label.clone()),
                    60 if matches!(row, Row::Element(..)) => (
                        "Move to index",
                        Edit,
                        match row {
                            Row::Element(_, _, i) => i.to_string(),
                            _ => unreachable!(),
                        },
                    ),
                    60 => (
                        "Show uses of",
                        Fold(self.inspector.expanded_asset.as_ref() == Some(row)),
                        String::new(),
                    ),
                    205 => ("Previous page", Button, String::new()),
                    270 => ("Next page", Button, String::new()),
                    280 => ("Insert before", Button, String::new()),
                    310 if matches!(row,Row::Field(c,k) if matches!(e.components[c][k].value,Value::Dictionary{..})) => {
                        ("Add key", Edit, String::new())
                    }
                    310 if matches!(row, Row::Field(..)) => ("Append", Button, String::new()),
                    _ => ("Remove", Button, String::new()),
                };
                add(0, cell, format!("{verb} {name}"), value, kind);
            }
        }
        fields
    }

    pub(super) fn access_edit(
        &mut self,
        s: &mut dyn SceneAdapter,
        row: Row,
        field: InspectorField,
        value: Option<String>,
    ) -> io::Result<()> {
        // Keep the original token for successive edits from the same reader.
        // Out-of-band replacements, including undo, must not inherit a draft.
        let member = match (&row, field.cell, field.revision) {
            (Row::Element(c, k, i), 0, Some(token)) => {
                Some((field.owner.clone(), c.clone(), k.clone(), *i, token))
            }
            _ => None,
        };
        self.apply_access_edit(s, row, field, value)?;
        if let Some((owner, c, k, i, token)) = member
            && let Some(e) = s.inspect(&owner)
            && let Some(f) = e.components.get(&c).and_then(|m| m.get(&k))
            && let Value::Array { items, .. } = &f.value
            && let Some(atom) = items.get(i)
        {
            let slot = self.array_slot(&owner, &c, &k, i, items.len());
            self.inspector
                .slot_edits
                .insert(slot, (Self::member_token(slot, atom), token));
        }
        Ok(())
    }
    fn apply_access_edit(
        &mut self,
        s: &mut dyn SceneAdapter,
        mut row: Row,
        field: InspectorField,
        value: Option<String>,
    ) -> io::Result<()> {
        if let Some(text) = value {
            if field.cell > 0 {
                row = match row {
                    Row::Key(c, k, key, _) => Row::Key(c, k, key, true),
                    Row::Field(c, k) => Row::Key(c, k, None, true),
                    Row::Element(ref c, ref k, _) => {
                        let to = Row::Element(
                            c.clone(),
                            k.clone(),
                            text.parse().map_err(io::Error::other)?,
                        );
                        self.inspector.reorder_original = Some(self.snapshots(s)?);
                        return self.reorder_array(s, &row, &to);
                    }
                    _ => return Err(stale()),
                }
            }
            if let Row::Axis(i) = &mut row {
                *i += field.axis
            }
            return Entry {
                id: field.owner,
                original: self.snapshots(s)?,
                row,
                text,
                axis: field.axis,
            }
            .commit(s, self);
        }
        if matches!(row, Row::Element(..) | Row::Key(..)) && field.kind == FieldKind::Toggle {
            return self.collection_press(s, &row, 150.).map(|_| ());
        }
        if field.cell > 0
            || matches!(row, Row::Resource(..) | Row::Visit(_))
            || matches!(row, Row::Field(..)) && matches!(field.kind, FieldKind::Fold(_))
        {
            let x = self
                .action_cells(s, &row)
                .get(field.cell)
                .ok_or_else(stale)?
                .0;
            self.press_at(
                s,
                row,
                if field.cell == 0 && x != 255. {
                    145.
                } else {
                    x
                },
                0.,
                0.,
            )
        } else {
            self.click(s, row)
        }
    }
}

#[test]
fn accessible_transform_edits_only_the_requested_axis() {
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut editor = Editor::default();
    let mut e = Entity::default();
    editor.insert(&mut scene, e.clone()).unwrap();
    e.transform.translation.y = 2.;
    editor.insert(&mut scene, e).unwrap();
    editor.select_many(["item-0001".to_string(), "item-0002".to_string()]);
    let rows = [(Row::Axis(0), "Position".into(), String::new())];
    let fields = editor.access_fields(&scene, &rows, 800., 1.);
    assert_eq!(fields[1].name, "Position Y");
    assert_eq!(fields[1].value, "Mixed");
    assert_eq!(fields[0].value, "0");
    editor
        .access_edit(
            &mut scene,
            Row::Axis(0),
            fields[1].clone(),
            Some("4".into()),
        )
        .unwrap();
    for entity in scene.entities.values() {
        assert_eq!(entity.transform.translation, Vec3::Y * 4.)
    }
    editor.history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["item-0002"].transform.translation.y, 2.);
}

#[test]
fn accessible_editor_dispatch_tracks_focus_and_rejects_shifted_members() {
    use crate::ui::{
        Ui,
        accesskit::{Action, ActionData, ActionRequest, TreeId},
    };
    #[derive(Edit)]
    struct Settings {
        levels: Vec<i64>,
    }
    let mut scene = JsonScene::new(Default::default(), Document::new());
    let mut editor = Editor::default();
    let mut entity = Entity::default();
    entity.components.insert(
        "Settings".into(),
        Settings {
            levels: vec![10, 20, 30],
        }
        .fields(),
    );
    editor.insert(&mut scene, entity).unwrap();
    let mut ui = Ui::default();
    let layout = |editor: &mut Editor, scene: &mut JsonScene, ui: &mut Ui| {
        let size = Vec2::new(1200., 800.);
        let rows = editor.layout(scene, Mat4::IDENTITY, size, 24).rows;
        let edit = editor.accessible_edit.take();
        editor.dispatch_editor_edit(scene, &rows, 800., 1., edit);
        let rows = editor.layout(scene, Mat4::IDENTITY, size, 24).rows;
        editor.accessible_fields = editor.access_fields(scene, &rows, 800., 1.);
        editor.published_field = editor.focused_field(&rows);
        let frame = editor.sidebar(scene, size, None, 0.);
        editor.sync_accessibility(ui, &frame);
    };
    editor.inspector_focus = true;
    editor.property_focus = Some(Row::Axis(1));
    editor.focus_axis = 1;
    layout(&mut editor, &mut scene, &mut ui);
    let target = |ui: &Ui, label: &str| {
        ui.accessibility_tree()
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label))
            .unwrap_or_else(|| panic!("missing {label}"))
            .0
    };
    assert_eq!(ui.accessibility_tree().focus, target(&ui, "Position Y"));
    editor.focus_step = 1;
    layout(&mut editor, &mut scene, &mut ui);
    assert_eq!(ui.accessibility_tree().focus, target(&ui, "Position Z"));
    let icon = target(&ui, "Visible item-0001");
    assert!(ui.accessibility_action(ActionRequest {
        target_tree: TreeId::ROOT,
        target_node: icon,
        action: Action::Focus,
        data: None
    }));
    for _ in 0..2 {
        layout(&mut editor, &mut scene, &mut ui);
    }
    assert_eq!(ui.accessibility_tree().focus, icon);
    let draft = target(&ui, "Settings levels item 0");
    let change = |id| ActionRequest {
        target_tree: TreeId::ROOT,
        target_node: id,
        action: Action::SetValue,
        data: Some(ActionData::Value("11".into())),
    };
    assert!(ui.accessibility_action(change(draft)));
    for _ in 0..2 {
        layout(&mut editor, &mut scene, &mut ui);
    }
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![11_i64, 20, 30].reflect()
    );
    editor.tree_history(&mut scene, false).unwrap();
    layout(&mut editor, &mut scene, &mut ui);
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![10_i64, 20, 30].reflect()
    );
    assert!(!ui.accessibility_action(change(draft)));
    let old = target(&ui, "Settings levels item 0");
    for (label, value) in [
        ("Settings levels item 0", Some("11")),
        ("Settings levels item 1", Some("21")),
        ("Settings levels item 0", Some("12")),
        ("Remove Settings levels item 0", None),
        ("Locked item-0001", None),
        ("Settings levels item 0", Some("88")),
    ] {
        assert!(ui.accessibility_action(ActionRequest {
            target_tree: TreeId::ROOT,
            target_node: target(&ui, label),
            action: if value.is_some() {
                Action::SetValue
            } else {
                Action::Click
            },
            data: value.map(|s| ActionData::Value(s.into()))
        }));
    }
    for _ in 0..4 {
        layout(&mut editor, &mut scene, &mut ui);
    }
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![12_i64, 21, 30].reflect()
    );
    for _ in 0..4 {
        layout(&mut editor, &mut scene, &mut ui);
    }
    assert_ne!(target(&ui, "Settings levels item 0"), old);
    assert!(editor.locked.contains("item-0001"));
    assert!(!ui.accessibility_action(ActionRequest {
        target_tree: TreeId::ROOT,
        target_node: old,
        action: Action::SetValue,
        data: Some(ActionData::Value("99".into()))
    }));
    assert_eq!(
        scene.entities["item-0001"].components["Settings"]["levels"].value,
        vec![21_i64, 30].reflect()
    );
}

#[test]
fn local_transform_header_preserves_world_and_undo() -> io::Result<()> {
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    root.transform.scale.x = 2.;
    let mut child = Entity::default();
    child.transform.translation.x = 14.;
    let mut scene = JsonScene::new(
        Default::default(),
        [("p".into(), root), ("p/c".into(), child.clone())].into(),
    );
    let mut editor = Editor::default();
    editor.choose(Some("p/c".into()));
    editor.ctrl = true;
    editor.press_at(&mut scene, Row::Transform, 100., 0., 10.)?;
    assert_eq!(scene.entities["p/c"].transform.translation.x, 2.);
    assert_eq!(editor.transform_pivot(&scene), Some(Vec3::X * 14.));
    editor.history.undo(&mut scene)?;
    assert_eq!(scene.entities["p/c"], child);
    Ok(())
}

#[cfg(test)]
fn mismatched_axis(apply: bool) -> io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("amper-axis-{}-{apply}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let mut root = Entity::default();
    root.transform.translation.x = 10.;
    let mut child = Entity::default();
    child.transform.translation.x = 14.;
    let bytes = serde_json::to_vec(&serde_json::json!({"root":root,"children":{"c":child}}))?;
    std::fs::write(dir.join("base"), &bytes)?;
    let mut scene = JsonScene::parse(
        dir.join("scene"),
        br#"{"a":{"prefab":"base","overrides":{}},"b":{"prefab":"base","overrides":{}}}"#,
    )?;
    let mut editor = Editor::default();
    editor.sidebar.editable.insert("a".into());
    editor.choose(Some("a/c".into()));
    editor.ctrl = true;
    editor.press_at(&mut scene, Row::Transform, 100., 0., 10.)?;
    assert_eq!(scene.entities["a/c"].transform.translation.x, 4.);
    editor.shift = apply;
    let result = editor.press_at(&mut scene, Row::Axis(0), 100., 0., 10.);
    let saved = std::fs::read(dir.join("base"))?;
    std::fs::remove_dir_all(dir)?;
    assert_eq!(
        scene.world_entity("a/c").unwrap().transform.translation.x,
        14.
    );
    assert_eq!(
        scene.world_entity("b/c").unwrap().transform.translation.x,
        14.
    );
    assert_eq!(saved, bytes);
    assert!(result.unwrap_err().to_string().contains("Local/World"));
    Ok(())
}
#[test]
fn local_axis_apply() -> io::Result<()> {
    mismatched_axis(true)
}
#[test]
fn local_axis_revert() -> io::Result<()> {
    mismatched_axis(false)
}

#[test]
fn local_legacy_inspector_source_axes() -> io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("legacy-inspector-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let mut child = Entity::default();
    child.transform.translation.x = 4.;
    std::fs::write(
        dir.join("base"),
        serde_json::to_vec(&serde_json::json!({"root":Entity::default(),"children":{"c":child}}))?,
    )?;
    let mut scene=JsonScene::parse(dir.join("scene"),br#"{"a":{"prefab":"base","overrides":{"translation":{"0":10}}},"a/c":{"prefab":"base","child":"c","overrides":{}}}"#)?;
    let mut editor = Editor::default();
    editor.sidebar.editable.insert("a".into());
    editor.choose(Some("a/c".into()));
    editor.ctrl = true;
    assert!(!placed_override(&scene, "a/c", &Row::Axis(0)));
    for apply in [false, true] {
        scene
            .entities
            .get_mut("a/c")
            .unwrap()
            .transform
            .translation
            .x = 6.;
        editor.shift = apply;
        editor.press_at(&mut scene, Row::Axis(0), 100., 0., 10.)?;
        let expected = if apply { 6. } else { 4. };
        assert_eq!(scene.entities["a/c"].transform.translation.x, expected);
        assert_eq!(
            tree::read_branch(&dir.join("base"))?.1["c"]
                .transform
                .translation
                .x,
            expected
        );
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[test]
fn local_revert_pinned_source_axis() -> io::Result<()> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.scratch")
        .join(format!("legacy-revert-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let write = |x| -> io::Result<()> {
        let mut child = Entity::default();
        child.transform.translation.x = x;
        std::fs::write(
            dir.join("base"),
            serde_json::to_vec(
                &serde_json::json!({"root":Entity::default(),"children":{"c":child}}),
            )?,
        )
    };
    write(4.)?;
    let mut scene=JsonScene::parse(dir.join("scene"),br#"{"a":{"prefab":"base","overrides":{"translation":{"0":10,"1":2}}},"a/c":{"prefab":"base","child":"c","overrides":{"translation":{"0":4},"placement":{"1":2}}}}"#)?;
    let mut editor = Editor::default();
    editor.sidebar.editable.insert("a".into());
    editor.choose(Some("a/c".into()));
    editor.ctrl = true;
    let id = "a/c";
    assert!(placed_override(&scene, id, &Row::Axis(0)));
    scene.entities.get_mut(id).unwrap().transform.translation.x = 6.;
    editor.press_at(&mut scene, Row::Axis(0), 100., 0., 10.)?;
    assert!(!placed_override(&scene, id, &Row::Axis(0)));
    editor.history.undo(&mut scene)?;
    assert_eq!(
        scene.entities[id].prefab.as_ref().unwrap().source_axes[0],
        Some(true)
    );
    editor.history.redo(&mut scene)?;
    let saved = scene.encode()?;
    write(7.)?;
    let reopened = JsonScene::parse(scene.path, &saved)?;
    assert_eq!(
        reopened.entities[id].transform.translation,
        Vec3::new(7., 2., 0.)
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
