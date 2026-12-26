//! Scene editing independent of the renderer. Entity ids are keys, never array offsets.
pub mod rules;
pub mod scatter;
pub use amper_derive::Edit;
use glam::{Affine3A, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};
/// Inspector fields keyed by property name, with dotted keys for nested groups.
pub type Component = BTreeMap<String, Field>;
/// Scene entities keyed by their full hierarchy paths.
pub type Document = BTreeMap<String, Entity>;

/// Exposes a component to the inspector. Derive `Edit` on a struct to collect its fields.
pub trait Edit {
    /// Builds a snapshot of editable values and their inspector metadata.
    fn fields(&self) -> Component;
}
/// Converts a property into the inspector's portable value representation.
pub trait Reflect {
    /// Type label for the field, by default the last segment of the Rust type name.
    fn kind() -> &'static str {
        std::any::type_name::<Self>().rsplit("::").next().unwrap()
    }
    /// Captures the current property for inspection without borrowing the source.
    fn reflect(&self) -> Value;
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
/// Inspector payload for a [`Field`]. The field kind can further constrain the representation.
pub enum Value {
    /// A finite scalar that can also represent smaller integer types.
    Number(
        /// Magnitude subject to the field's type and inclusive bounds.
        f64,
    ),
    /// An exact 64-bit integer with an editing increment.
    Int {
        /// Signed magnitude retained without rounding through a float.
        value: i64,
        /// Positive increment for a single adjustment.
        step: i64,
    },
    /// A pair of coordinates with shared range constraints.
    Vec2(
        /// Finite components in x, y order.
        [f32; 2],
    ),
    /// Three coordinates with shared range constraints.
    Vec3(
        /// Finite components in x, y, z order.
        [f32; 3],
    ),
    /// A color with opacity.
    Color(
        /// Red, green, blue and alpha channels, each in `0..=1`.
        [f32; 4],
    ),
    /// A file reference with an optional extension filter.
    Asset {
        /// Asset location, empty to clear the reference.
        path: String,
        /// Allowed suffixes without dots, matched case-insensitively. An empty list allows all.
        extensions: Vec<String>,
    },
    /// An ordered collection of one scalar type.
    Array {
        /// Prototype that fixes the entry type even when the list is empty.
        element: Atom,
        /// Entries in display order, each matching the prototype variant.
        items: Vec<Atom>,
    },
    /// A keyed collection of one scalar type.
    Dictionary {
        /// Prototype defining the permitted variant for every value.
        element: Atom,
        /// Entries keyed by strings that must contain non-whitespace text.
        items: BTreeMap<String, Atom>,
    },
    /// Nested properties expanded by [`Field::insert`] before validation.
    Group(
        /// Child fields whose names receive the group's dotted prefix.
        Component,
    ),
    /// A two-state inspector control.
    Bool(
        /// Current checked state.
        bool,
    ),
    /// An editable string, also used for node references.
    Text(
        /// UTF-8 contents or target path for a node field.
        String,
    ),
    /// A single selection from named alternatives.
    Choice {
        /// Current name, which must occur in the alternatives.
        selected: String,
        /// Names offered by the inspector.
        variants: Vec<String>,
    },
}
macro_rules! numbers {
    ($($t:ty),*)=>{$(impl Reflect for $t {fn reflect(&self)->Value{Value::Number((*self).into())}})*}
}
numbers!(u8, u16, u32, i8, i16, i32, f32, f64);
impl Reflect for i64 {
    fn reflect(&self) -> Value {
        Value::Int {
            value: *self,
            step: 1,
        }
    }
}
macro_rules! vectors {
    ($variant:ident,$n:literal,$ty:ty) => {
        impl Reflect for [f32; $n] {
            fn reflect(&self) -> Value {
                Value::$variant(*self)
            }
        }
        impl Reflect for $ty {
            fn reflect(&self) -> Value {
                Value::$variant(self.to_array())
            }
        }
    };
}
vectors!(Vec2, 2, glam::Vec2);
vectors!(Vec3, 3, Vec3);
vectors!(Color, 4, glam::Vec4);
impl Reflect for bool {
    fn reflect(&self) -> Value {
        Value::Bool(*self)
    }
}
impl Reflect for String {
    fn reflect(&self) -> Value {
        Value::Text(self.clone())
    }
}
/// Reflected type and its optional display unit. Keep both keys at field level in JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldKind {
    #[serde(rename = "kind")]
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional label for the magnitude, without any conversion of the stored value.
    pub unit: Option<String>,
}
impl From<String> for FieldKind {
    fn from(name: String) -> Self {
        Self { name, unit: None }
    }
}
impl From<&str> for FieldKind {
    fn from(name: &str) -> Self {
        Self {
            name: name.into(),
            unit: None,
        }
    }
}
impl PartialEq<&str> for FieldKind {
    fn eq(&self, name: &&str) -> bool {
        self.name == *name
    }
}
impl FieldKind {
    /// Type identifier used for validation and widget selection, excluding the unit.
    pub fn as_str(&self) -> &str {
        &self.name
    }
    /// Sets or clears the display unit while preserving the type name.
    pub fn with_unit(mut self, unit: Option<String>) -> Self {
        self.unit = unit;
        self
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// An editable property with its type, constraints and inspector help.
pub struct Field {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// Optional help text shown alongside the property.
    pub doc: Option<String>,
    #[serde(flatten)]
    /// Reflected type name and optional display unit.
    pub kind: FieldKind,
    /// Inclusive minimum and maximum for scalar values or each vector coordinate.
    pub range: Option<[f64; 2]>,
    /// Current inspector representation checked by [`Field::valid`].
    pub value: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Scale, rotation and translation applied in that order in the node's chosen frame.
pub struct Transform {
    /// Unit quaternion applied after scaling.
    pub rotation: Quat,
    /// Nonzero multipliers along local x, y and z. Negative values mirror an axis.
    pub scale: Vec3,
    /// Position of the node origin in parent or world units.
    pub translation: Vec3,
}
/// A scene path. Use Field::node for a reference restricted to a component.
#[derive(Clone, Default)]
pub struct NodeRef(
    /// Target entity path, or an empty string for no target.
    pub String,
);
impl Reflect for NodeRef {
    fn kind() -> &'static str {
        "NodeRef"
    }
    fn reflect(&self) -> Value {
        Value::Text(self.0.clone())
    }
}
impl Field {
    /// Reserve the version key for component serialization across all schemas.
    pub fn inspector_visible(key: &str) -> bool {
        !key.eq_ignore_ascii_case("version")
    }

    /// Builds a scene reference restricted to nodes with the named component.
    pub fn node(path: impl Into<String>, component: &str) -> Self {
        Self {
            doc: None,
            kind: format!("NodeRef:{component}").into(),
            value: Value::Text(path.into()),
            range: None,
        }
    }
    /// Required component name, empty for unrestricted references or `None` for other fields.
    pub fn node_component(&self) -> Option<&str> {
        let kind = self.kind.as_str();
        if kind == "NodeRef" {
            Some("")
        } else {
            kind.strip_prefix("NodeRef:")
        }
    }
    /// Checks a node reference against the target's components. An empty path clears the
    /// reference.
    pub fn accepts_node(&self, s: &dyn SceneAdapter, path: &str) -> bool {
        self.node_component().is_some_and(|c| {
            path.is_empty()
                || s.inspect(path)
                    .is_some_and(|e| c.is_empty() || e.components.contains_key(c))
        })
    }

    /// Check the value against the same constraints used for scene mutations.
    pub fn valid(&self) -> bool {
        match &self.value {
            Value::Number(n) => {
                n.is_finite()
                    && match self.kind.as_str() {
                        "u8" => n.fract() == 0. && (0.0..=255.).contains(n),
                        "u16" => n.fract() == 0. && (0.0..=65535.).contains(n),
                        "u32" => n.fract() == 0. && (0.0..=u32::MAX as f64).contains(n),
                        "i8" => n.fract() == 0. && (-128.0..=127.).contains(n),
                        "i16" => n.fract() == 0. && (-32768.0..=32767.).contains(n),
                        "i32" => n.fract() == 0. && (i32::MIN as f64..=i32::MAX as f64).contains(n),
                        "f32" => (*n as f32).is_finite(),
                        _ => true,
                    }
                    && self
                        .range
                        .is_none_or(|[a, b]| a.is_finite() && b.is_finite() && a <= *n && *n <= b)
            }
            Value::Int { value, step } => {
                *step > 0
                    && self.range.is_none_or(|[a, b]| {
                        // Round the bounds inward, never the submitted integer.
                        a.is_finite()
                            && b.is_finite()
                            && (a.ceil() as i128..=b.floor() as i128).contains(&i128::from(*value))
                    })
            }
            Value::Vec2(v) => v.iter().all(|x| {
                x.is_finite()
                    && self
                        .range
                        .is_none_or(|[a, b]| a <= *x as f64 && *x as f64 <= b)
            }),
            Value::Vec3(v) => v.iter().all(|x| {
                x.is_finite()
                    && self
                        .range
                        .is_none_or(|[a, b]| a <= *x as f64 && *x as f64 <= b)
            }),
            Value::Color(v) => v.iter().all(|x| (0.0..=1.).contains(x)),
            Value::Asset { path, extensions } => {
                path.is_empty()
                    || extensions.is_empty()
                    || Path::new(path)
                        .extension()
                        .and_then(|v| v.to_str())
                        .is_some_and(|ext| extensions.iter().any(|v| v.eq_ignore_ascii_case(ext)))
            }
            Value::Array { element, items } => {
                element.valid() && items.iter().all(|v| v.valid() && v.same_type(element))
            }
            Value::Dictionary { element, items } => {
                element.valid()
                    && items
                        .iter()
                        .all(|(k, v)| !k.trim().is_empty() && v.valid() && v.same_type(element))
            }
            Value::Group(_) => false,
            Value::Choice { selected, variants } => variants.contains(selected),
            _ => true,
        }
    }

    /// Whether the inspector should restrict input to whole numbers, including integers stored as
    /// numbers.
    pub fn integer(&self) -> bool {
        matches!(self.value, Value::Int { .. })
            || matches!(
                self.kind.as_str(),
                "u8" | "u16" | "u32" | "i8" | "i16" | "i32"
            )
    }
    /// Adds this field under the key, expanding a group into dotted child keys and replacing
    /// collisions.
    pub fn insert(self, fields: &mut Component, key: &str) {
        if let Value::Group(children) = self.value {
            for (name, field) in children {
                fields.insert(format!("{key}.{name}"), field);
            }
        } else {
            fields.insert(key.into(), self);
        }
    }
}
impl Default for Transform {
    fn default() -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }
}
impl Transform {
    /// A pose must be finite and invertible before use as a parent.
    pub fn valid(self) -> bool {
        self.translation.is_finite()
            && self.scale.is_finite()
            && self.scale.abs().min_element() > 0.
            && self.rotation.is_normalized()
    }
    /// Prefab placement and captured group origins carry only translation.
    pub fn at(translation: Vec3) -> Self {
        Self {
            translation,
            ..Self::default()
        }
    }

    /// Convert between parent frames. None denotes world space.
    pub fn in_frame(self, from: Option<Self>, to: Option<Self>) -> Self {
        let world = match from {
            None => self,
            Some(p) => Self {
                translation: p.translation + p.rotation * (p.scale * self.translation),
                rotation: (p.rotation * self.rotation).normalize(),
                scale: p.scale * self.scale,
            },
        };
        let Some(p) = to else { return world };
        let inverse = p.rotation.inverse();
        Self {
            translation: (inverse * (world.translation - p.translation)) / p.scale,
            rotation: (inverse * world.rotation).normalize(),
            scale: world.scale / p.scale,
        }
    }

    /// Combine a child pose with this parent in the shear-free TRS model.
    pub fn compose(self, child: Self) -> Self {
        child.in_frame(Some(self), None)
    }
    /// Express this world pose in a parent’s coordinates.
    pub fn relative_to(self, parent: Self) -> Self {
        self.in_frame(None, Some(parent))
    }

    /// Combines this pose into an affine map without resolving ancestor transforms.
    pub fn affine(self) -> Affine3A {
        Affine3A::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// One scene node with its authored pose, component data and optional prefab link.
pub struct Entity {
    /// Inherit the nearest explicit ancestor’s transform.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// Explicit sibling rank, then ranks of implicit parents, nearest first.
    /// Zero retains the default alphabetical tie break.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sibling_order: Vec<i64>,
    /// Hide this branch in the scene. The editor also has a separate session mask.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// Make Local distinguishes a detached child from an older unlinked placement.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
    #[serde(skip)]
    /// Source and inherited values used to compute overrides, absent for independent nodes.
    pub prefab: Option<Prefab>,
    /// Adapter-owned state retained through removal, undo and duplication.
    /// Exclude the entity id so copies can receive a fresh key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque: Vec<u8>,
    /// Reflected properties grouped by component name.
    pub components: BTreeMap<String, Component>,
    /// Pose in the nearest explicit parent's frame when local, otherwise in world space.
    pub transform: Transform,
}
impl Entity {
    fn valid(&self) -> bool {
        self.valid_after(None)
    }

    // A live adapter may expose several invalid fields. Permit an unchanged
    // invalid sibling during repair, but validate every new or modified field.
    fn valid_after(&self, previous: Option<&Self>) -> bool {
        self.transform.valid()
            && self.components.iter().all(|(name, fields)| {
                fields.iter().all(|(key, field)| {
                    field.valid()
                        || previous
                            .and_then(|e| e.components.get(name))
                            .and_then(|c| c.get(key))
                            == Some(field)
                })
            })
    }
}

mod render;
pub use render::{Environment, LightKind, RenderDescription, SceneLight};

/// Implement mutations atomically. An error must leave the live scene unchanged.
/// The default save writes exactly the bytes returned to the file watcher.
pub trait SceneAdapter {
    /// Source edits and their undo must exclude temporary simulation fields.
    fn authored_view(&self) -> Option<&dyn SceneAdapter> {
        None
    }
    /// Access the stored scene for prefab publication and history replay during play.
    fn authored_scene(&mut self) -> Option<&mut dyn SceneAdapter> {
        None
    }
    /// Recover the authored pose for toggle history when inspection includes simulation.
    fn authored_transform(&self, _id: &str) -> Option<Transform> {
        None
    }
    /// Adapters with a fixed coordinate system cannot persist a frame switch.
    fn fixed_frame(&self) -> Option<&'static str> {
        None
    }
    /// Convert the stored pose independently of temporary simulation offsets.
    fn switched_transform(&self, id: &str) -> io::Result<Transform> {
        if let Some(frame) = self.fixed_frame() {
            return Err(io::Error::other(format!("Transform is fixed to {frame}")));
        }
        let e = self
            .read(id)
            .ok_or_else(|| io::Error::other("Missing entity"))?;
        if e.local {
            return Ok(self.world_transform(id, &e));
        }
        let parent = tree::parent(id, |p| self.inspect(p).is_some())
            .and_then(|p| self.world_entity(p))
            .ok_or_else(|| io::Error::other("Select a child with a parent entity"))?;
        Ok(e.transform.relative_to(parent.transform))
    }
    /// Pose used when composing descendants. Simulation adapters can supply
    /// live parent rotations without editing the parent's authored fields.
    fn parent_frame(&self, id: &str) -> Option<(bool, Transform)> {
        self.inspect(id).map(|v| (v.local, v.transform))
    }
    /// Resolve an inspected entity for rendering or picking.
    fn world_transform(&self, id: &str, e: &Entity) -> Transform {
        tree::world(id, e, |p| self.parent_frame(p))
    }
    /// Read-only world values can include independent simulation rotation.
    fn display_transform(&self, id: &str, e: &Entity) -> Transform {
        self.world_transform(id, e)
    }
    /// Inspect an entity with its pose expressed in world coordinates.
    fn world_entity(&self, id: &str) -> Option<Entity> {
        let mut e = self.read(id)?;
        e.transform = self.display_transform(id, &e);
        Some(e)
    }
    /// Returns the animation draft for scenes that support editing animation tracks.
    #[cfg(not(target_arch = "wasm32"))]
    fn animation_draft(&self) -> Option<&tree::AnimationDraft> {
        None
    }
    /// Returns the cinematic sequence draft for scenes that stage unsaved sequence targets.
    #[cfg(not(target_arch = "wasm32"))]
    fn sequence_draft(&self) -> Option<&tree::AnimationDraft> {
        None
    }

    /// Session adapters can distinguish successive objects at one path.
    fn history_identity(&self, _id: &str) -> Option<u64> {
        None
    }
    /// Set the poses of many entities at once, in ascending order of their ids. Returns `false`
    /// and changes nothing if this adapter or one of the entities needs [`History::batch`].
    fn move_many(&mut self, _moved: &[(&str, Transform)]) -> bool {
        false
    }
    /// Undo a removal, including a removal in a rolled-back batch.
    fn restore_removed(&mut self, id: &str, e: Entity) -> io::Result<()> {
        self.spawn(id, e)
    }

    /// A simulation can rebase a field edit when unrelated properties advanced.
    fn replay_changed(&mut self, _id: &str, _from: &Entity, _to: &Entity) -> io::Result<()> {
        Err(io::Error::other("scene changed outside editor"))
    }

    /// Transient overlays can forbid copying or restructuring their runtime rows.
    fn check_structure(&self) -> io::Result<()> {
        Ok(())
    }

    /// Optional viewport resources and lighting for one entity.
    fn render(&self, _id: &str) -> Option<RenderDescription> {
        None
    }
    /// Scene-wide lighting and fog overrides, if supplied by this adapter.
    fn environment(&self) -> Option<Environment> {
        None
    }
    /// Entity keys available for inspection and hierarchy construction.
    fn ids(&self) -> Vec<String>;
    /// Borrow a document in draw order if it supplies both the inspected
    /// entities and the standard component-based render descriptions.
    fn reflected_document(&self) -> Option<&Document> {
        None
    }
    /// Candidates for component-driven passes, in document order. Other
    /// adapters can synthesize render data independently of their fields.
    /// An empty filter selects every entity with any component.
    fn component_ids(&self, names: &[&str]) -> Vec<String> {
        match self.reflected_document() {
            Some(doc) => doc
                .iter()
                .filter(|(_, e)| {
                    !e.components.is_empty()
                        && (names.is_empty()
                            || names.iter().any(|name| e.components.contains_key(*name)))
                })
                .map(|(id, _)| id.clone())
                .collect(),
            None => self.ids(),
        }
    }
    /// A changed document invalidates cached comparisons. None opts out of caching.
    fn edit_revision(&self) -> Option<u64> {
        None
    }
    /// Changes when references can change. Adapters without revisions refresh on expansion.
    fn asset_revision(&self) -> u64 {
        0
    }
    /// Copies a node in its stored coordinate frame, or yields `None` for an unknown key.
    fn read(&self, id: &str) -> Option<Entity>;
    /// Fast path for a cached hierarchy whose paths have no explicit sibling ranks.
    /// False asks the editor to compare the full path and rank lists.
    fn matches_unranked_ids(&self, _ids: &[String]) -> bool {
        false
    }
    /// Adapters can skip copying component data while building the hierarchy.
    fn sibling_order(&self, id: &str) -> Vec<i64> {
        self.read(id).map(|e| e.sibling_order).unwrap_or_default()
    }
    /// Borrow large collections for display when the adapter stores reflected entities.
    fn inspect(&self, id: &str) -> Option<std::borrow::Cow<'_, Entity>> {
        self.read(id).map(std::borrow::Cow::Owned)
    }
    /// Replaces an existing node's editable state under the same key.
    ///
    /// # Errors
    /// Adapters may reject invalid replacement data. [`JsonScene`] rejects missing keys.
    fn apply(&mut self, id: &str, entity: Entity) -> io::Result<()>;
    /// Adds an entity under a new scene key.
    ///
    /// # Errors
    /// [`JsonScene`] rejects duplicate keys. Other adapters may forbid structural edits.
    fn spawn(&mut self, id: &str, entity: Entity) -> io::Result<()>;
    /// Deletes one node by key. Branch operations handle descendants separately.
    ///
    /// # Errors
    /// [`JsonScene`] rejects missing keys. Other adapters may forbid deletion entirely.
    fn remove(&mut self, id: &str) -> io::Result<()>;
    /// Backing file used by the default save operation.
    fn path(&self) -> &Path;
    /// Serializes the scene without writing it to disk.
    ///
    /// # Errors
    /// Fails if the adapter cannot represent the current scene in its storage format.
    fn encode(&self) -> io::Result<Vec<u8>>;
    /// Refresh an externally changed document without discarding local edits.
    /// Return true only when the editor must invalidate its history.
    fn reload_if_clean(&mut self) -> io::Result<bool> {
        Ok(false)
    }
    /// Writes the scene and supplies the exact bytes for file watcher comparisons.
    ///
    /// # Errors
    /// Propagates encoding and file replacement errors. Checked scenes can also reject external
    /// changes, interrupted saves, invalid animation edits or failures saving related files.
    fn save(&self) -> io::Result<Vec<u8>> {
        let bytes = self.encode()?;
        #[cfg(not(target_arch = "wasm32"))]
        text::replace(self.path(), |file| std::io::Write::write_all(file, &bytes))?;
        #[cfg(target_arch = "wasm32")]
        std::fs::write(self.path(), &bytes)?;
        Ok(bytes)
    }
}
/// Stable resolved node data for editor and runtime occlusion checks.
/// Includes inherited prefab properties, which are absent from the saved overrides.
pub fn occlusion_inputs(scene: &dyn SceneAdapter) -> io::Result<Vec<u8>> {
    let mut ids = scene.ids();
    ids.sort();
    let mut bytes = Vec::new();
    for id in ids {
        let mut node = scene.world_entity(&id).ok_or_else(missing)?;
        node.local = false;
        serde_json::to_writer(&mut bytes, &(id, node))?;
    }
    Ok(bytes)
}

mod prefab;
mod text;
use prefab::Stored;
pub use prefab::{ComponentPreset, Prefab, prefab_offset, source_file as prefab_source};
#[cfg(not(target_arch = "wasm32"))]
pub use prefab::{ParkedPrefabs, apply_to_prefab, save_prefab, save_prefab_with_history};
type Storage = BTreeMap<String, Stored>;
pub use text::patch_json;
#[cfg(not(target_arch = "wasm32"))]
pub use text::{replace as replace_file, save_if_unchanged};
fn validate_hierarchy(doc: &Document) -> io::Result<()> {
    for (id, e) in doc {
        if e.local
            && !tree::world(id, e, |p| {
                doc.get(p).map(|parent| (parent.local, parent.transform))
            })
            .valid()
        {
            return Err(io::Error::other(format!(
                "Invalid inherited transform on {id}"
            )));
        }
    }
    Ok(())
}
/// JSON-backed [`SceneAdapter`] that resolves prefab inheritance for editing.
pub struct JsonScene {
    edit_revision: u64,
    asset_revision: u64,
    source: Option<Vec<u8>>,
    // Explicit overrides equal to the base disappear from a fresh snapshot.
    original_prefab_scene: Option<Vec<u8>>,
    #[cfg(not(target_arch = "wasm32"))]
    expected: Option<std::sync::Mutex<Vec<u8>>>,
    #[cfg(not(target_arch = "wasm32"))]
    animation: tree::AnimationDraft,
    #[cfg(not(target_arch = "wasm32"))]
    sequence: tree::AnimationDraft,
    /// Scene file used for saving and resolving relative sources.
    pub path: PathBuf,
    /// Live document including inherited values. Use adapter mutations to track revisions.
    pub entities: Document,
}
impl JsonScene {
    /// Only resolved snapshots are allowed on the clipboard. Never load files
    /// named by untrusted clipboard contents.
    pub fn clipboard(text: &str) -> io::Result<Document> {
        let doc = text::document(text.as_bytes())?
            .into_iter()
            .map(|(id, e)| match e {
                Stored::Plain(e) if e.valid() => Ok((id, e)),
                _ => Err(io::Error::other("Invalid clipboard entity")),
            })
            .collect::<io::Result<Document>>()?;
        validate_hierarchy(&doc)?;
        Ok(doc)
    }
    /// Wraps an in-memory document and assigns its save path without reading the file.
    pub fn new(path: PathBuf, entities: Document) -> Self {
        Self {
            path,
            entities,
            edit_revision: 0,
            asset_revision: 0,
            source: None,
            original_prefab_scene: None,
            #[cfg(not(target_arch = "wasm32"))]
            expected: None,
            #[cfg(not(target_arch = "wasm32"))]
            animation: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            sequence: Default::default(),
        }
    }
    /// Direct dependencies of an on-disk scene, even when an input is missing.
    pub fn prefab_inputs(path: &Path) -> io::Result<Vec<PathBuf>> {
        Ok(text::document(&std::fs::read(path)?)?
            .into_values()
            .filter_map(|entry| match entry {
                Stored::Instance { prefab, .. } => prefab::source_file(path, &prefab).ok(),
                Stored::Plain(_) => None,
            })
            .collect())
    }

    /// Refuse to overwrite changes made by another writer since load or the last save.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_checked(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let bytes = std::fs::read(&path)?;
        let mut scene = Self::parse(path, &bytes)?;
        scene.expected = Some(std::sync::Mutex::new(bytes));
        Ok(scene)
    }
    /// Reads and resolves a scene without enabling the external change check of
    /// [`Self::load_checked`].
    ///
    /// # Errors
    /// Fails on file errors, malformed scenes or unresolved prefabs.
    pub fn load(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        Self::parse(path.clone(), &std::fs::read(path)?)
    }
    /// Decodes scene bytes and resolves prefab sources relative to the given path.
    ///
    /// # Errors
    /// Fails on malformed data, invalid fields or transforms, or prefab resolution errors.
    pub fn parse(path: PathBuf, bytes: &[u8]) -> io::Result<Self> {
        let entities = prefab::scene_entities(&path, text::document(bytes)?)?;
        if !entities.values().all(Entity::valid) {
            return Err(io::Error::other("invalid scene"));
        }
        validate_hierarchy(&entities)?;
        let original_prefab_scene = entities
            .values()
            .any(|e| e.prefab.is_some())
            .then(|| canonical_scene(&entities))
            .transpose()?;
        Ok(Self {
            path,
            entities,
            original_prefab_scene,
            edit_revision: 0,
            asset_revision: 0,
            source: Some(bytes.to_vec()),
            #[cfg(not(target_arch = "wasm32"))]
            expected: None,
            #[cfg(not(target_arch = "wasm32"))]
            animation: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            sequence: Default::default(),
        })
    }
}
fn asset_paths(e: &Entity) -> impl Iterator<Item = &str> {
    e.components
        .values()
        .flat_map(|c| c.values())
        .filter_map(|f| match &f.value {
            Value::Asset { path, .. } => Some(path.as_str()),
            _ => None,
        })
}
impl SceneAdapter for JsonScene {
    #[cfg(not(target_arch = "wasm32"))]
    fn animation_draft(&self) -> Option<&tree::AnimationDraft> {
        self.expected.as_ref().map(|_| &self.animation)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn sequence_draft(&self) -> Option<&tree::AnimationDraft> {
        self.expected.as_ref().map(|_| &self.sequence)
    }

    fn reflected_document(&self) -> Option<&Document> {
        Some(&self.entities)
    }
    fn environment(&self) -> Option<Environment> {
        let settings = self
            .entities
            .values()
            .find_map(|e| e.components.get("Environment"))?;
        let rgb = |key: &str, default| match settings.get(key).map(|f| &f.value) {
            Some(Value::Color([r, g, b, _])) => [*r, *g, *b],
            _ => default,
        };
        let fog_density = match settings.get("fog_density").map(|f| &f.value) {
            Some(Value::Number(v)) => *v as f32,
            _ => 0.,
        };
        Some(Environment {
            sky: rgb("sky", [0.035, 0.05, 0.08]),
            ambient: rgb("ambient", [0.36; 3]),
            fog_density,
        })
    }
    fn render(&self, id: &str) -> Option<RenderDescription> {
        RenderDescription::from_entity(self.entities.get(id)?)
    }
    fn matches_unranked_ids(&self, ids: &[String]) -> bool {
        self.entities.len() == ids.len()
            && self
                .entities
                .iter()
                .zip(ids)
                .all(|((id, e), cached)| id == cached && e.sibling_order.is_empty())
    }
    fn sibling_order(&self, id: &str) -> Vec<i64> {
        self.entities
            .get(id)
            .map(|e| e.sibling_order.clone())
            .unwrap_or_default()
    }
    fn edit_revision(&self) -> Option<u64> {
        Some(self.edit_revision)
    }
    fn asset_revision(&self) -> u64 {
        self.asset_revision
    }
    fn ids(&self) -> Vec<String> {
        self.entities.keys().cloned().collect()
    }
    fn inspect(&self, id: &str) -> Option<std::borrow::Cow<'_, Entity>> {
        self.entities.get(id).map(std::borrow::Cow::Borrowed)
    }
    fn read(&self, id: &str) -> Option<Entity> {
        self.entities.get(id).cloned()
    }
    fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
        let old = self.entities.get_mut(id).ok_or_else(missing)?;
        if asset_paths(old).ne(asset_paths(&e))
            || old.prefab.as_ref().map(|p| &p.file) != e.prefab.as_ref().map(|p| &p.file)
        {
            self.asset_revision = self.asset_revision.wrapping_add(1);
        }
        self.edit_revision = self.edit_revision.wrapping_add(1);
        *old = e;
        Ok(())
    }
    fn move_many(&mut self, moved: &[(&str, Transform)]) -> bool {
        /// Steps through the document and the moved entities together, both in order.
        fn each<'d, T>(
            mut doc: impl Iterator<Item = (&'d String, T)>,
            moved: &[(&str, Transform)],
            mut f: impl FnMut(&str, T, Transform) -> bool,
        ) -> bool {
            moved.iter().all(|(id, pose)| {
                doc.find(|(key, _)| key.as_str() >= *id)
                    .is_some_and(|(key, e)| key == id && f(key, e, *pose))
            })
        }
        // An entity with children, a parent or a prefab has rules that `batch` checks.
        let nested = self.entities.keys().any(|key| key.contains('/'));
        let has_children = |id: &str| {
            let child = format!("{id}/");
            let mut after = self.entities.range(child.clone()..);
            after.next().is_some_and(|(key, _)| key.starts_with(&child))
        };
        let alone =
            |id: &str, e: &Entity| !e.local && e.prefab.is_none() && !(nested && has_children(id));
        if !each(self.entities.iter(), moved, |id, e, pose| {
            pose.valid() && alone(id, e)
        }) {
            return false;
        }
        each(self.entities.iter_mut(), moved, |_, e, pose| {
            e.transform = pose;
            true
        });
        self.edit_revision = self.edit_revision.wrapping_add(1);
        true
    }
    fn spawn(&mut self, id: &str, e: Entity) -> io::Result<()> {
        if self.entities.contains_key(id) {
            return Err(io::Error::other("duplicate id"));
        }
        self.asset_revision = self.asset_revision.wrapping_add(1);
        self.edit_revision = self.edit_revision.wrapping_add(1);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(draft) = self.sequence_draft() {
            draft.mark_path(id);
        }
        self.entities.insert(id.into(), e);
        Ok(())
    }
    fn remove(&mut self, id: &str) -> io::Result<()> {
        self.entities.remove(id).ok_or_else(missing)?;
        self.edit_revision = self.edit_revision.wrapping_add(1);
        self.asset_revision = self.asset_revision.wrapping_add(1);
        Ok(())
    }
    fn path(&self) -> &Path {
        &self.path
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn reload_if_clean(&mut self) -> io::Result<bool> {
        let Some(expected) = &self.expected else {
            return Ok(false);
        };
        let mut next = Self::load_checked(&self.path)?;
        let saved = expected
            .lock()
            .map_err(|_| io::Error::other("Save interrupted"))?;
        if next.source.as_ref() == Some(&*saved) && next.entities == self.entities {
            return Ok(false);
        }
        if self.animation.is_pending() || self.sequence.is_pending() || self.encode()? != *saved {
            return Err(io::Error::other(
                "External changes pending. Local edits kept.",
            ));
        }
        drop(saved);
        next.edit_revision = self.edit_revision.wrapping_add(1);
        next.asset_revision = self.asset_revision.wrapping_add(1);
        *self = next;
        Ok(true)
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn save(&self) -> io::Result<Vec<u8>> {
        let bytes = self.encode()?;
        if let Some(expected) = &self.expected {
            tree::check_pending_animation(self)?;
            let mut previous = expected
                .lock()
                .map_err(|_| io::Error::other("Save interrupted"))?;
            self.animation
                .save(&self.path.with_extension("anim.json"), || {
                    self.sequence
                        .save(&self.path.with_extension("sequence.json"), || {
                            save_if_unchanged(self.path(), &previous, &bytes)
                        })
                })?;
            previous.clone_from(&bytes);
        } else {
            text::replace(self.path(), |file| std::io::Write::write_all(file, &bytes))?;
        }
        Ok(bytes)
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        if !self.entities.values().all(Entity::valid) {
            return Err(io::Error::other("invalid scene"));
        }
        validate_hierarchy(&self.entities)?;
        let bytes = canonical_scene(&self.entities)?;
        if let Some(source) = &self.source {
            if self.original_prefab_scene.as_ref() == Some(&bytes) {
                return Ok(source.clone());
            }
            return text::preserve(source, &bytes);
        }
        Ok(bytes)
    }
}
fn canonical_scene(entities: &Document) -> io::Result<Vec<u8>> {
    // Pretty JSON uses shortest round-tripping decimals, one scalar per line.
    let stored: Storage = entities
        .iter()
        .map(|(id, e)| Ok((id.clone(), prefab::scene_snapshot(id, e, entities)?)))
        .collect::<io::Result<_>>()?;
    let mut bytes = serde_json::to_vec_pretty(&stored)?;
    bytes.push(b'\n');
    Ok(bytes)
}
fn missing() -> io::Error {
    io::Error::other("unknown entity")
}

#[derive(Clone)]
struct Change {
    identity: Option<u64>,
    id: String,
    before: Option<Entity>,
    after: Option<Entity>,
}
impl Change {
    fn write(&self, scene: &mut dyn SceneAdapter, forward: bool) -> io::Result<()> {
        let (old, new) = if forward {
            (&self.before, &self.after)
        } else {
            (&self.after, &self.before)
        };
        // Compare against the stored entity without cloning every component.
        // Live adapters can expose a separate view for inspection.
        let unchanged = match scene.reflected_document() {
            Some(doc) => doc.get(&self.id) == old.as_ref(),
            None => scene.read(&self.id) == *old,
        };
        if !unchanged {
            if let (Some(from), Some(to)) = (old, new) {
                return scene.replay_changed(&self.id, from, to);
            }
            return Err(io::Error::other("scene changed outside editor"));
        }
        match (old, new) {
            (Some(_), Some(e)) => scene.apply(&self.id, e.clone()),
            (None, Some(e)) if !forward => scene.restore_removed(&self.id, e.clone()),
            (None, Some(e)) => scene.spawn(&self.id, e.clone()),
            _ => scene.remove(&self.id),
        }
    }
}
/// A live field changed after the edit. Only the conflicting group is obsolete.
#[derive(Debug)]
pub struct HistoryConflict;
impl std::fmt::Display for HistoryConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Skipped edit because gameplay changed the same field")
    }
}
impl std::error::Error for HistoryConflict {}

#[derive(Clone)]
struct EditGroup {
    #[cfg(not(target_arch = "wasm32"))]
    publication: Option<(PathBuf, Vec<u8>, Vec<u8>)>,
    #[cfg(not(target_arch = "wasm32"))]
    sequence: Option<(PathBuf, Vec<u8>, Vec<u8>)>,
    #[cfg(not(target_arch = "wasm32"))]
    detached_tracks: Option<(Vec<u8>, Vec<u8>)>,
    created_roots: Vec<String>,
    changes: Vec<Change>,
    moved: Vec<(String, String)>,
}

#[derive(Default, Clone)]
/// Groups scene edits into reversible steps, coalescing changes during a drag.
pub struct History {
    undo: Vec<EditGroup>,
    redo: Vec<EditGroup>,
    drag: bool,
    plugin_gesture: Option<String>,
    gesture_changed: bool,
}
impl History {
    /// Applied count and chronological operations, including the redo branch.
    pub fn timeline(&self) -> (usize, impl Iterator<Item = String> + '_) {
        (
            self.undo.len(),
            self.undo.iter().chain(self.redo.iter().rev()).map(|group| {
                #[cfg(not(target_arch = "wasm32"))]
                if group.moved.is_empty()
                    && let Some((path, _, _)) = &group.publication
                {
                    return format!(
                        "Publish {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    );
                }
                let Some(first) = group.changes.first() else {
                    return "Edit scene".into();
                };
                let verb = if !group.moved.is_empty() {
                    "Move"
                } else if first.before.is_none() {
                    "Create"
                } else if first.after.is_none() {
                    "Remove"
                } else {
                    "Edit"
                };
                let more = group.changes.len() - 1;
                if more == 0 {
                    format!("{verb}  {}", first.id)
                } else {
                    format!("{verb}  {}  +{more}", first.id)
                }
            }),
        )
    }

    /// Associate newly created roots with the batch for selection on redo.
    pub fn create_branches(
        &mut self,
        scene: &mut dyn SceneAdapter,
        changes: BTreeMap<String, Option<Entity>>,
        roots: &[String],
    ) -> io::Result<()> {
        let before = self.undo.len();
        self.batch(scene, changes, false)?;
        if self.undo.len() > before
            && let Some(group) = self.undo.last_mut()
        {
            group.created_roots = roots.to_vec();
        }
        Ok(())
    }
    /// Branch roots explicitly recorded by `create_branches` for the next redo, or an empty
    /// slice if none were recorded.
    pub fn redo_roots(&self) -> &[String] {
        self.redo.last().map_or(&[], |g| g.created_roots.as_slice())
    }
    /// A drag that returned to its starting point has no pending changes.
    pub fn has_preview(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Adopt edits made in an isolated preview only when the gesture completes.
    pub fn commit_preview(&mut self, preview: Self) {
        if preview.has_preview() {
            self.end_drag();
            self.redo.clear();
            self.plugin_gesture = None;
            self.undo.extend(preview.undo);
        }
    }

    /// Some creates or replaces, None removes. Use a fresh id for duplication.
    pub fn set(
        &mut self,
        scene: &mut dyn SceneAdapter,
        id: &str,
        after: Option<Entity>,
    ) -> io::Result<()> {
        self.end_drag();
        self.record(scene, id, after, false)
    }
    /// Consecutive samples for one entity share an undo entry until end_drag.
    pub fn drag(&mut self, scene: &mut dyn SceneAdapter, id: &str, e: Entity) -> io::Result<()> {
        if scene.read(id).is_none() {
            return Err(missing());
        }
        self.record(scene, id, Some(e), true)
    }
    /// Closes the current drag and clears redo if the drag left changes.
    pub fn end_drag(&mut self) {
        // A preview that returns to its original state never branches history.
        if self.drag {
            self.redo.clear();
        }
        self.drag = false
    }
    fn record(
        &mut self,
        scene: &mut dyn SceneAdapter,
        id: &str,
        after: Option<Entity>,
        drag: bool,
    ) -> io::Result<()> {
        self.batch(scene, [(id.to_owned(), after)].into(), drag)
    }
    /// Resume a named plugin gesture across frames. Other edits break the chain.
    pub fn plugin_sample(
        &mut self,
        scene: &mut dyn SceneAdapter,
        key: String,
        changes: BTreeMap<String, Option<Entity>>,
    ) -> io::Result<()> {
        if changes.is_empty() {
            if self.plugin_gesture.as_ref() != Some(&key) {
                self.close_plugin_gesture();
                self.gesture_changed = false;
                self.plugin_gesture = Some(key);
            }
            return Ok(());
        }
        let resume = self.plugin_gesture.as_ref() == Some(&key) && self.gesture_changed;
        if resume
            && !self
                .undo
                .last()
                .is_some_and(|g| g.changes.iter().map(|c| &c.id).eq(changes.keys()))
        {
            return Err(io::Error::other("Gesture targets changed"));
        }
        self.end_drag();
        if resume {
            self.plugin_gesture = None;
        }
        self.drag = resume;
        if let Err(e) = self.batch(scene, changes, true) {
            self.drag = false;
            if resume {
                self.plugin_gesture = Some(key)
            }
            return Err(e);
        }
        self.gesture_changed = self.drag;
        self.plugin_gesture = Some(key);
        self.drag = false;
        Ok(())
    }
    /// Complete the current plugin edit before a new operation.
    pub fn close_plugin_gesture(&mut self) {
        if self.plugin_gesture.take().is_some() && self.gesture_changed {
            self.redo.clear()
        }
        self.gesture_changed = false;
    }
    /// Commits or cancels edits for a matching plugin gesture.
    ///
    /// # Errors
    /// Fails if the gesture expired or its changes cannot be reversed.
    pub fn finish_plugin_gesture(
        &mut self,
        scene: &mut dyn SceneAdapter,
        key: &str,
        cancel: bool,
    ) -> io::Result<()> {
        if self.plugin_gesture.as_deref() != Some(key) {
            return Err(io::Error::other("Gesture expired"));
        }
        if !self.gesture_changed {
            self.plugin_gesture = None;
            return Ok(());
        }
        if cancel {
            let group = self.undo.last_mut().ok_or_else(missing)?;
            group.restore(scene, false)?;
            self.undo.pop();
        } else {
            self.redo.clear()
        }
        self.plugin_gesture = None;
        Ok(())
    }
    /// One gesture or paste is a single undo step.
    pub fn batch(
        &mut self,
        scene: &mut dyn SceneAdapter,
        items: BTreeMap<String, Option<Entity>>,
        drag: bool,
    ) -> io::Result<()> {
        self.batch_inner(scene, items, drag, false)
    }
    fn batch_inner(
        &mut self,
        scene: &mut dyn SceneAdapter,
        mut items: BTreeMap<String, Option<Entity>>,
        drag: bool,
        _moving: bool,
    ) -> io::Result<()> {
        self.close_plugin_gesture();
        self.instance_motion(scene, &mut items, drag);
        // A finite parent edit can overflow or collapse an unchanged descendant.
        // Check the proposed subtree before writing any part of the gesture.
        if let Some(doc) = scene.reflected_document() {
            let proposed = |id: &str| match items.get(id) {
                Some(next) => next.as_ref(),
                None => doc.get(id),
            };
            let validate = |id: &str| -> io::Result<()> {
                if let Some(e) = proposed(id)
                    && e.local
                    && !tree::world(id, e, |p| proposed(p).map(|v| (v.local, v.transform))).valid()
                {
                    return Err(io::Error::other(format!(
                        "Invalid inherited transform on {id}"
                    )));
                }
                Ok(())
            };
            for (id, next) in &items {
                if next.as_ref().map(|e| (e.local, e.transform))
                    == doc.get(id).map(|e| (e.local, e.transform))
                {
                    continue;
                }
                validate(id)?;
                let prefix = format!("{id}/");
                for (key, _) in doc
                    .range(prefix.clone()..)
                    .take_while(|(key, _)| key.starts_with(&prefix))
                {
                    validate(key)?;
                }
            }
        }
        let changes: Vec<_> = items
            .into_iter()
            .map(|(id, after)| {
                let mut before = scene.read(&id);
                if let (Some(old), Some(new)) = (&mut before, &after)
                    && old.local != new.local
                    && let Some(pose) = scene.authored_transform(&id)
                {
                    old.transform = pose;
                }
                Change {
                    identity: scene.history_identity(&id),
                    before,
                    id,
                    after,
                }
            })
            .collect();
        if !drag {
            self.end_drag()
        }
        if changes.iter().all(|c| c.before == c.after) {
            return Ok(());
        }
        // Validate proposed edits before writing anything. Undo and rollback must
        // also be able to restore snapshots taken from an invalid live adapter.
        if changes.iter().any(|c| {
            c.before != c.after
                && c.after
                    .as_ref()
                    .is_some_and(|e| !e.valid_after(c.before.as_ref()))
        }) {
            return Err(io::Error::other("invalid entity"));
        }
        write_group(&changes, scene, true)?;
        #[cfg(not(target_arch = "wasm32"))]
        let mut detached_tracks = None;
        #[cfg(not(target_arch = "wasm32"))]
        if !_moving
            && let Err(error) =
                tree::replay_entity_tracks(scene, &changes, &mut detached_tracks, true)
        {
            write_group(&changes, scene, false)?;
            return Err(error);
        }
        // A canceled drag leaves the previous redo chain available.
        if drag
            && self.drag
            && let Some(EditGroup { changes: last, .. }) = self.undo.last_mut()
            && last.len() == changes.len()
            && last
                .iter()
                .zip(&changes)
                .all(|(a, b)| a.id == b.id && a.identity == b.identity && a.after == b.before)
        {
            for (a, b) in last.iter_mut().zip(changes) {
                a.after = b.after
            }
            if last.iter().all(|c| c.before == c.after) {
                self.undo.pop();
                self.drag = false;
            }
        } else {
            if !drag || self.drag {
                self.redo.clear();
            }
            self.undo.push(EditGroup {
                #[cfg(not(target_arch = "wasm32"))]
                publication: None,
                #[cfg(not(target_arch = "wasm32"))]
                sequence: None,
                changes,
                moved: Vec::new(),
                #[cfg(not(target_arch = "wasm32"))]
                detached_tracks,
                created_roots: Vec::new(),
            });
            self.drag = drag
        }
        Ok(())
    }
    /// Reverses the latest group if available, closing any active gesture first.
    ///
    /// # Errors
    /// Fails on conflicts, rejected edits or errors restoring related files.
    /// Stale entries and edits that conflict with gameplay are discarded.
    pub fn undo(&mut self, scene: &mut dyn SceneAdapter) -> io::Result<()> {
        self.end_drag();
        self.close_plugin_gesture();
        replay_group(&mut self.undo, &mut self.redo, scene, false)
    }
    /// Reapplies the most recently undone group if available.
    ///
    /// # Errors
    /// Fails on conflicts, rejected edits or errors updating related files.
    /// Stale entries and edits that conflict with gameplay are discarded.
    pub fn redo(&mut self, scene: &mut dyn SceneAdapter) -> io::Result<()> {
        self.end_drag();
        self.close_plugin_gesture();
        replay_group(&mut self.redo, &mut self.undo, scene, true)
    }
}
fn replay_group(
    stack: &mut Vec<EditGroup>,
    destination: &mut Vec<EditGroup>,
    scene: &mut dyn SceneAdapter,
    forward: bool,
) -> io::Result<()> {
    reject_stale(stack, scene)?;
    if let Some(group) = stack.last_mut() {
        if let Err(error) = group.restore(scene, forward) {
            if error.get_ref().is_some_and(|e| e.is::<HistoryConflict>()) {
                stack.pop();
            }
            return Err(error);
        }
        destination.push(stack.pop().unwrap());
    }
    Ok(())
}
// One key press addresses exactly one group, even when gameplay replaced a row.
fn reject_stale(stack: &mut Vec<EditGroup>, scene: &dyn SceneAdapter) -> io::Result<()> {
    if let Some(change) = stack.last().and_then(|g| {
        g.changes
            .iter()
            .find(|c| c.identity.is_some() && scene.history_identity(&c.id) != c.identity)
    }) {
        let message = format!("Skipped edit because {} was removed or replaced", change.id);
        stack.pop();
        return Err(io::Error::other(message));
    }
    Ok(())
}
impl EditGroup {
    fn restore(&mut self, scene: &mut dyn SceneAdapter, forward: bool) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if self.publication.is_some()
            && let Some(base) = scene.authored_scene()
        {
            return self.restore(base, forward);
        }
        write_group(&self.changes, scene, forward)?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let result = if !self.moved.is_empty() {
                tree::replay_tracks(scene, self, forward)
            } else if let Some((file, before, after)) = &self.publication {
                let (expected, next) = if forward {
                    (before, after)
                } else {
                    (after, before)
                };
                save_if_unchanged(file, expected, next)
            } else {
                tree::replay_entity_tracks(scene, &self.changes, &mut self.detached_tracks, forward)
            };
            if let Err(error) = result {
                write_group(&self.changes, scene, !forward)?;
                return Err(error);
            }
        }
        Ok(())
    }
}
fn write_group(group: &[Change], scene: &mut dyn SceneAdapter, forward: bool) -> io::Result<()> {
    for (i, c) in group.iter().enumerate() {
        if c.before != c.after
            && let Err(err) = c.write(scene, forward)
        {
            for prev in group[..i].iter().rev().filter(|v| v.before != v.after) {
                prev.write(scene, !forward)?
            }
            return Err(err);
        }
    }
    Ok(())
}
#[cfg(not(target_arch = "wasm32"))]
pub mod packages;
pub mod panels;
pub mod project;
pub mod selection;
pub mod tree;
pub mod viewport;

#[test]
fn invalid_original_can_be_restored_after_repair() {
    let mut broken = Entity::default();
    broken.transform.scale.x = 0.;
    let valid = Entity::default();
    let mut scene = JsonScene::new(
        Default::default(),
        [
            ("first".into(), broken.clone()),
            ("second".into(), valid.clone()),
        ]
        .into(),
    );
    let mut history = History::default();
    let batch = [
        ("first".into(), Some(valid.clone())),
        ("second".into(), Some(broken.clone())),
    ]
    .into();
    assert!(history.batch(&mut scene, batch, false).is_err());
    assert_eq!(scene.entities["first"], broken);
    history
        .set(&mut scene, "first", Some(valid.clone()))
        .unwrap();
    history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["first"], broken);
    history.redo(&mut scene).unwrap();
    assert_eq!(scene.entities["first"], valid);
}

#[test]
fn integer_range_validation_preserves_low_bits() {
    let bound = 1_i64 << 53;
    let field = |value| Field {
        value: Value::Int { value, step: 1 },
        kind: "i64".into(),
        doc: None,
        range: Some([-(bound as f64), bound as f64]),
    };
    assert!(field(bound).valid());
    assert!(!field(bound + 1).valid());
    assert!(!field(-bound - 1).valid());
}

#[test]
fn repair_independent_fields_and_undo_each() {
    let field = |n| Field {
        value: Value::Number(n),
        kind: "f64".into(),
        range: Some([0., 1.]),
        doc: None,
    };
    let make = |x, y| {
        let mut entity = Entity::default();
        entity.components.insert(
            "Light".into(),
            [("x".into(), field(x)), ("y".into(), field(y))].into(),
        );
        entity
    };
    let mut scene = JsonScene::new(Default::default(), [("key".into(), make(2., 3.))].into());
    let mut history = History::default();
    assert!(history.set(&mut scene, "key", Some(make(4., 3.))).is_err());
    history.set(&mut scene, "key", Some(make(1., 3.))).unwrap();
    history.set(&mut scene, "key", Some(make(1., 0.))).unwrap();
    assert!(scene.entities["key"].valid());
    history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["key"], make(1., 3.));
    history.undo(&mut scene).unwrap();
    assert_eq!(scene.entities["key"], make(2., 3.));
}
/// Scalar collection entries retain their type even when the collection is empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Atom {
    /// An exact signed integer entry.
    Int(
        /// The full 64-bit value, preserved without floating-point conversion.
        i64,
    ),
    /// A floating-point collection entry.
    Number(
        /// A finite scalar for a valid collection.
        f64,
    ),
    /// A string entry, including empty text.
    Text(
        /// The entry's UTF-8 contents.
        String,
    ),
    /// A switch in a homogeneous collection.
    Bool(
        /// Whether this entry is enabled.
        bool,
    ),
}
impl Atom {
    /// Tests whether both entries use the same variant, ignoring their contents.
    pub fn same_type(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
    fn valid(&self) -> bool {
        !matches!(self,Self::Number(n) if !n.is_finite())
    }
}
macro_rules! collection {
    ($ty:ty,$kind:ident) => {
        impl Reflect for BTreeMap<String, $ty> {
            fn reflect(&self) -> Value {
                Value::Dictionary {
                    element: Atom::$kind(Default::default()),
                    items: self
                        .iter()
                        .map(|(k, v)| (k.clone(), Atom::$kind(v.clone())))
                        .collect(),
                }
            }
        }
        impl Reflect for Vec<$ty> {
            fn reflect(&self) -> Value {
                Value::Array {
                    element: Atom::$kind(Default::default()),
                    items: self.iter().cloned().map(Atom::$kind).collect(),
                }
            }
        }
    };
}
collection!(i64, Int);
collection!(f64, Number);
collection!(bool, Bool);
collection!(String, Text);

#[test]
fn stale_history_never_applies_an_earlier_group() {
    let mut scene = JsonScene::new("history.json".into(), Document::new());
    let group = |id: &str, identity| EditGroup {
        #[cfg(not(target_arch = "wasm32"))]
        publication: None,
        #[cfg(not(target_arch = "wasm32"))]
        sequence: None,
        changes: vec![Change {
            identity,
            id: id.into(),
            before: Some(Entity::default()),
            after: None,
        }],
        #[cfg(not(target_arch = "wasm32"))]
        detached_tracks: None,
        created_roots: vec![],
        moved: vec![],
    };
    let mut history = History::default();
    history.undo.push(group("first", None));
    history.undo.push(group("second", Some(1)));
    assert!(history.undo(&mut scene).is_err());
    assert!(scene.read("first").is_none());
    history.undo(&mut scene).unwrap();
    assert!(scene.read("first").is_some());
    history.redo.push(group("second", Some(2)));
    assert!(history.redo(&mut scene).is_err());
    assert!(scene.read("first").is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn external_reload_keeps_pending_sidecars_even_with_unchanged_scene_bytes() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    for extension in ["anim.json", "sequence.json"] {
        let mut disk = JsonScene::new(path.clone(), Default::default());
        disk.spawn("a", Entity::default())?;
        let saved = disk.save()?;
        let mut scene = JsonScene::load_checked(&path)?;
        let draft = |scene: &JsonScene| {
            if extension == "anim.json" {
                scene.animation_draft().unwrap().clone()
            } else {
                scene.sequence_draft().unwrap().clone()
            }
        };
        let keys = br#"{"tracks":[]}"#;
        draft(&scene).stage(&path.with_extension(extension), None, keys)?;
        assert_eq!(scene.encode()?, saved);
        disk.spawn("b", Entity::default())?;
        disk.save()?;
        assert!(scene.reload_if_clean().is_err());
        assert!(scene.read("b").is_none());
        assert_eq!(draft(&scene).pending()?.as_deref(), Some(keys.as_slice()));
    }
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn external_scene_reload_preserves_dirty_edits_and_rejects_invalid_input() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("scene.json");
    let mut disk = JsonScene::new(path.clone(), Default::default());
    disk.spawn("a", Entity::default())?;
    let initial = disk.save()?;
    let mut scene = JsonScene::load_checked(&path)?;
    assert!(!scene.reload_if_clean()?);
    std::fs::write(&path, b"{")?;
    assert!(scene.reload_if_clean().is_err());
    assert!(scene.read("a").is_some());
    disk.spawn("b", Entity::default())?;
    disk.save()?;
    assert!(scene.reload_if_clean()?);
    assert!(scene.read("b").is_some());
    scene.remove("a")?;
    std::fs::write(&path, initial)?;
    assert!(scene.reload_if_clean().is_err());
    assert_eq!(scene.ids(), ["b"]);
    assert!(scene.save().is_err());
    Ok(())
}
