//! What the scene had when it was last the same as the rules' world.
use crate::{
    Effect, Error,
    table::{Edits, Table},
};
use amper_edit::{Document, Entity, History, JsonScene, SceneAdapter, Transform};
use glam::{Quat, Vec3};
use koob::{Script, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Position, rotation and scale, one after another, as a `Place` has them.
pub type Pose = [f32; 10];
fn pose(t: &Transform) -> Pose {
    let ([x, y, z], [a, b, c, d]) = (t.translation.to_array(), t.rotation.to_array());
    let [i, j, k] = t.scale.to_array();
    [x, y, z, a, b, c, d, i, j, k]
}
fn transform([x, y, z, a, b, c, d, i, j, k]: Pose) -> Transform {
    Transform {
        translation: Vec3::new(x, y, z),
        rotation: Quat::from_xyzw(a, b, c, d),
        scale: Vec3::new(i, j, k),
    }
}

/// Removed objects are kept, in case the rules go back to before that.
const REMOVED: usize = 4096;

#[derive(Clone, Default)]
pub(crate) struct View {
    /// The objects' names by number, which are "" for a number that is free.
    names: Arc<Vec<String>>,
    /// The numbers of all objects, in the order of their names.
    order: Arc<Vec<usize>>,
    poses: Arc<Vec<Pose>>,
    pub started: bool,
    removed: Arc<BTreeMap<String, Entity>>,
}

/// The scene's entities. Most scenes can lend them, and others have to copy them.
macro_rules! document {
    ($scene:expr, $copy:ident) => {
        if let Some(document) = $scene.reflected_document() {
            document
        } else {
            let ids = $scene.ids().into_iter();
            $copy = ids
                .filter_map(|id| Some((id.clone(), $scene.read(&id)?)))
                .collect();
            &$copy
        }
    };
}

// The first update must see objects from start before the host does.
pub(crate) fn stage(scene: &dyn SceneAdapter) -> JsonScene {
    let copy: Document;
    JsonScene::new(Default::default(), document!(scene, copy).clone())
}

pub(crate) fn commit(staged: JsonScene, scene: &mut dyn SceneAdapter) -> Result<(), Error> {
    let mut changes = BTreeMap::new();
    for id in scene.ids() {
        if !staged.entities.contains_key(&id) {
            changes.insert(id, None);
        }
    }
    for (id, entity) in staged.entities {
        if !scene.inspect(&id).is_some_and(|old| same(&old, &entity)) {
            changes.insert(id, Some(entity));
        }
    }
    write(scene, changes, &[])
}

/// A component that the rules don't know can hold a NaN, which isn't equal to itself.
fn same(a: &Entity, b: &Entity) -> bool {
    a == b || format!("{a:?}") == format!("{b:?}")
}

/// The names of an object's parents.
fn above(id: &str) -> impl Iterator<Item = &str> {
    id.match_indices('/').map(|(at, _)| &id[..at])
}

impl View {
    /// What a failed step goes back to. The cache of removed entities stays out of it: a second
    /// owner would make every removal copy the whole cache.
    pub fn checkpoint(&self) -> Self {
        Self {
            removed: Arc::default(),
            ..self.clone()
        }
    }

    /// Goes back to a checkpoint and keeps the cache of removed entities.
    pub fn go_back(&mut self, before: Self) {
        let removed = std::mem::take(&mut self.removed);
        *self = Self { removed, ..before };
    }

    fn remember(&mut self, removed: Vec<(String, Entity)>) {
        if !removed.is_empty() {
            let cache = Arc::make_mut(&mut self.removed);
            cache.extend(removed);
            while cache.len() > REMOVED {
                cache.pop_first();
            }
        }
    }

    fn set_names(&mut self, names: Vec<String>) {
        let all: BTreeSet<_> = names.iter().zip(0..).filter(|n| !n.0.is_empty()).collect();
        self.order = Arc::new(all.into_iter().map(|n| n.1).collect());
        self.names = Arc::new(names);
    }

    /// The objects' ids, by the number that the rules use.
    pub fn names(&self) -> Vec<String> {
        self.names.as_ref().clone()
    }

    /// Brings what else changed in the scene into the world. Returns whether other objects are
    /// there now.
    pub fn pull(
        &mut self,
        world: &mut Value,
        tables: &mut Arc<[Table]>,
        scene: &mut dyn SceneAdapter,
        script: &Script,
    ) -> Result<bool, Error> {
        let starting = !self.started;
        if starting {
            // Objects that `start` made.
            let names = settle(world, tables, scene.ids())?;
            self.publish(world, names, tables, scene)?;
            self.started = true;
        }
        let copy: Document;
        let document = document!(scene, copy);
        let known = self.order.iter().map(|&n| &self.names[n]);
        let renamed = !document.keys().eq(known);
        if renamed {
            let retired = self.number(document);
            if !retired.is_empty() {
                for table in Arc::make_mut(tables) {
                    table.retire(world, &retired)?;
                }
            }
        }
        let mut moved = renamed;
        let mut found = vec![vec![]; tables.len()];
        for (e, &n) in document.values().zip(self.order.iter()) {
            let now = pose(&e.transform);
            if self.poses[n] != now {
                Arc::make_mut(&mut self.poses)[n] = now;
                moved = true;
            }
            for (table, found) in tables.iter().zip(&mut found) {
                if let Some(component) = e.components.get(&table.row) {
                    found.push((n as i64, component));
                }
            }
        }
        if renamed {
            world.write("scene.names", "", self.names())?;
            let free = (0..self.names.len()).rev();
            let free = free.filter(|&n| self.names[n].is_empty());
            world.write("scene.free", "", free.map(|n| n as i64).collect())?;
        }
        if moved {
            world.write("scene.places", "", self.poses.as_ref().clone())?;
        }
        for (k, rows) in found.iter().enumerate() {
            if !tables[k].matches(rows) {
                Arc::make_mut(tables)[k].pull(world, rows, script)?;
            }
        }
        Ok(starting || renamed)
    }

    /// Gives each new object the lowest free number, and frees those of objects that are gone.
    fn number(&mut self, document: &Document) -> Vec<i64> {
        let names = Arc::make_mut(&mut self.names);
        let poses = Arc::make_mut(&mut self.poses);
        let order = Arc::make_mut(&mut self.order);
        let mut old: BTreeMap<String, usize> = order
            .iter()
            .map(|&n| (std::mem::take(&mut names[n]), n))
            .collect();
        let known: Vec<_> = document.keys().map(|id| old.remove(id)).collect();
        for (id, n) in document.keys().zip(&known) {
            if let Some(n) = n {
                names[*n].clone_from(id);
            }
        }
        let mut free = 0;
        order.clear();
        for (id, n) in document.keys().zip(known) {
            let n = n.unwrap_or_else(|| {
                while names.get(free).is_some_and(|name| !name.is_empty()) {
                    free += 1;
                }
                if free == names.len() {
                    names.push(String::new());
                    poses.push([0.; 10]);
                }
                names[free].clone_from(id);
                free
            });
            order.push(n);
        }
        let mut retired: Vec<_> = old.into_values().map(|n| n as i64).collect();
        retired.sort_unstable();
        retired
    }

    /// The inspector may have moved or removed objects since the last pull.
    /// Reconcile the saved state with the scene as it is now. Only objects that differ are copied.
    pub fn restore(
        &mut self,
        world: &Value,
        tables: &mut Arc<[Table]>,
        scene: &mut dyn SceneAdapter,
    ) -> Result<(), Error> {
        let names: Vec<String> = world.read("scene.names", "")?;
        let poses: Vec<Pose> = world.read("scene.places", "")?;
        if names.len() != poses.len() {
            return Err(Error(
                "the saved scene has different numbers of places and names".into(),
            ));
        }
        // Standalone steps change the world and leave the tables as they were.
        let mut next = vec![];
        let mut edits = vec![];
        for (k, table) in tables.iter().enumerate().filter(|t| !t.1.stale()) {
            if let Some(new) = table.publish(world, &mut edits)? {
                next.push((k, new));
            }
        }
        let rows: Vec<_> = tables.iter().map(Table::places).collect();
        let mut order: Vec<_> = (0..names.len()).filter(|&n| !names[n].is_empty()).collect();
        order.sort_unstable_by_key(|&n| &names[n]);
        let mut changes = BTreeMap::new();
        let mut moved = vec![];
        // A parent and its children have to change together, and so has a prefab.
        let mut together = vec![];
        let mut still = vec![];
        let nested = names.iter().filter(|id| id.contains('/'));
        let parents: BTreeSet<&str> = nested.flat_map(|id| above(id)).collect();
        for n in order {
            let id = &names[n];
            let row = |k: usize| rows[k].get(&(n as i64)).copied();
            let old = scene.inspect(id);
            if let Some(e) = &old {
                let mut each = tables.iter().enumerate();
                if each.all(|(k, table)| table.holds(row(k), &e.components)) {
                    let child = e.prefab.as_ref().is_some_and(|p| p.child.is_some());
                    let tied = e.local || e.prefab.is_some() || id.contains('/');
                    let to = (id.as_str(), transform(poses[n]));
                    if pose(&e.transform).map(f32::to_bits) == poses[n].map(f32::to_bits) {
                        if child {
                            still.push(to);
                        }
                    } else if tied || parents.contains(id.as_str()) {
                        together.push(to);
                    } else {
                        moved.push(to);
                    }
                    continue;
                }
            }
            let old = old.map(std::borrow::Cow::into_owned);
            let mut e = old
                .or_else(|| self.removed.get(id).cloned())
                .unwrap_or_default();
            e.transform = transform(poses[n]);
            for (k, table) in tables.iter().enumerate() {
                table.restore(row(k), &mut e.components);
            }
            changes.insert(id.clone(), Some(e));
        }
        for (thing, component, edit) in edits {
            let id = usize::try_from(thing).ok().and_then(|n| names.get(n));
            let Some(id) = id.filter(|id| !id.is_empty()) else {
                if matches!(edit, Edits::Gone) {
                    continue;
                }
                return Err(Error(format!(
                    "a row of {component} belongs to object {thing}, which doesn't exist"
                )));
            };
            if !changes.contains_key(id) {
                let mut e = scene.read(id).unwrap_or_default();
                e.transform = transform(poses[thing as usize]);
                changes.insert(id.clone(), Some(e));
            }
            if let Some(Some(e)) = changes.get_mut(id) {
                edit.apply(&component, &mut e.components);
            }
        }
        let known: BTreeSet<_> = names.iter().collect();
        let mut removed = vec![];
        for id in scene.ids() {
            if !known.contains(&id) {
                removed.extend(scene.read(&id).map(|e| (id.clone(), e)));
                changes.insert(id, None);
            }
        }
        // What moved alone takes the way of a tick, which doesn't check the rest of an object.
        let include = |id: &str, pose, changes: &mut BTreeMap<_, _>| {
            if let Some(mut e) = scene.read(id).filter(|_| !changes.contains_key(id)) {
                e.transform = pose;
                changes.insert(id.to_owned(), Some(e));
            }
        };
        for (id, pose) in together {
            include(id, pose, &mut changes);
        }
        // A prefab takes the children along that aren't in the batch, also those that are right.
        for (id, pose) in still {
            if above(id).any(|parent| changes.contains_key(parent)) {
                include(id, pose, &mut changes);
            }
        }
        moved.retain(|(id, _)| !changes.contains_key(*id));
        write(scene, changes, &moved)?;
        self.remember(removed);
        self.set_names(names);
        self.started = true;
        self.poses = Arc::new(poses);
        for (k, table) in next {
            Arc::make_mut(tables)[k] = table;
        }
        Ok(())
    }

    /// Changes the scene to what the world has. If that fails, nothing changes. `names` are the
    /// world's names, if they may differ from the scene's.
    pub fn publish(
        &mut self,
        world: &Value,
        names: Option<Vec<String>>,
        tables: &mut Arc<[Table]>,
        scene: &mut dyn SceneAdapter,
    ) -> Result<(), Error> {
        let poses: Vec<Pose> = world.read("scene.places", "")?;
        let names = names.filter(|names| names != self.names.as_ref());
        let mut changes: BTreeMap<String, Option<Entity>> = BTreeMap::new();
        if let Some(names) = &names {
            let mut unique = BTreeSet::new();
            if names.iter().any(|id| !id.is_empty() && !unique.insert(id)) {
                return Err(Error("two objects have the same name".into()));
            }
            if poses.len() != names.len() {
                return Err(Error(format!(
                    "the scene has {} places and {} names",
                    poses.len(),
                    names.len()
                )));
            }
            let new = |n: &usize| names.get(*n).map_or("", String::as_str);
            let old = |n: &usize| self.names.get(*n).map_or("", String::as_str);
            let all = 0..names.len().max(self.names.len());
            for n in all.filter(|n| new(n) != old(n)) {
                if !old(&n).is_empty() {
                    changes.entry(old(&n).into()).or_insert(None);
                }
                if !new(&n).is_empty() {
                    let e = Entity {
                        transform: transform(poses[n]),
                        ..Entity::default()
                    };
                    changes.insert(new(&n).into(), Some(e));
                }
            }
        } else if poses.len() != self.names.len() {
            return Err(Error(
                "the rules changed how many places there are. Use `Amper.add` and `Amper.remove`"
                    .into(),
            ));
        }
        let all = names.as_deref().unwrap_or(&self.names);
        let name_of = |n: i64| usize::try_from(n).ok().and_then(|n| all.get(n));
        let mut next = vec![];
        let mut edits = vec![];
        for (k, table) in tables.iter().enumerate() {
            if let Some(new) = table.publish(world, &mut edits)? {
                next.push((k, new));
            }
        }
        for (thing, component, edit) in edits {
            let Some(name) = name_of(thing).filter(|name| !name.is_empty()) else {
                if matches!(edit, Edits::Gone) {
                    continue;
                }
                return Err(Error(format!(
                    "a row of {component} belongs to object {thing}, which doesn't exist"
                )));
            };
            if !changes.contains_key(name) {
                let mut e = scene
                    .read(name)
                    .ok_or_else(|| Error(format!("{name} is gone")))?;
                e.transform = transform(poses[thing as usize]);
                changes.insert(name.clone(), Some(e));
            }
            if let Some(Some(e)) = changes.get_mut(name) {
                edit.apply(&component, &mut e.components);
            }
        }
        let moved: Vec<(&str, Transform)> = if poses == *self.poses {
            vec![]
        } else {
            // An older moment can have fewer places. What had the others is gone.
            let order = self.order.iter().filter(|&&n| {
                poses.get(n).is_some_and(|pose| *pose != self.poses[n])
                    && !changes.contains_key(&self.names[n])
            });
            order
                .map(|&n| (self.names[n].as_str(), transform(poses[n])))
                .collect()
        };
        let mut removed = vec![];
        for (name, e) in &changes {
            if e.is_none() {
                removed.extend(scene.read(name).map(|e| (name.clone(), e)));
            }
        }
        write(scene, changes, &moved)?;

        self.poses = Arc::new(poses);
        self.remember(removed);
        if let Some(names) = names {
            self.set_names(names);
        }
        for (k, table) in next {
            Arc::make_mut(tables)[k] = table;
        }
        Ok(())
    }
}

koob::cases! {
    /// What a command is for. The names and their order are those of the rules' `Act`.
    #[allow(non_camel_case_types)]
    pub(crate) enum Act { play, blend, audio, spatial, stop, scene, signal, impulse }
}

koob::fields! {
    struct Position { x: f32, y: f32, z: f32 }
    struct Rotation { x: f32, y: f32, z: f32, w: f32 }
    pub(crate) struct Place { position: Position, rotation: Rotation, scale: Position }
    pub(crate) struct Command { act: Act, thing: i64, name: String, value: f64, at: Position }
}

/// What a command is for the engine, and the number of the object that it is for.
pub(crate) fn effect(
    Command {
        act,
        thing,
        name,
        value,
        at,
    }: Command,
) -> Option<(i64, Effect)> {
    let effect = match act {
        Act::play => Effect::Animate(name),
        Act::blend => Effect::Blend(name, value),
        Act::audio => Effect::Audio(name),
        Act::spatial => Effect::Spatial(name, Vec3::new(at.x, at.y, at.z)),
        Act::stop => Effect::Stop(name),
        Act::scene => Effect::Scene(name),
        Act::signal => Effect::Signal(name),
        Act::impulse => {
            let axis = ["x", "y", "z"].iter().position(|axis| *axis == name)?;
            // Amper.impulse packs the integer into the unused position. Older
            // commands and scripts that change value still use the scalar.
            let exact = at.x as i64 | ((at.y as i64) << 24) | ((at.z as i64) << 48);
            let amount = if exact as f64 == value || f64::from(exact as f32) == value {
                exact
            } else {
                value as i64
            };
            Effect::Impulse(axis, amount)
        }
    };
    Some((thing, effect))
}

/// Writes all of it or nothing.
fn write(
    scene: &mut dyn SceneAdapter,
    changes: BTreeMap<String, Option<Entity>>,
    moved: &[(&str, Transform)],
) -> Result<(), Error> {
    let mut history = History::default();
    let first = !changes.is_empty();
    if first {
        history.batch(scene, changes, false)?;
    }
    if moved.is_empty() || scene.move_many(moved) {
        return Ok(());
    }
    let mut rest = BTreeMap::new();
    let mut result = Ok(());
    for (name, pose) in moved {
        let Some(mut e) = scene.read(name) else {
            result = Err(Error(format!("{name} is gone")));
            break;
        };
        e.transform = *pose;
        rest.insert((*name).to_owned(), Some(e));
    }
    if result.is_ok() {
        result = history.batch(scene, rest, false).map_err(Error::from);
    }
    if result.is_err() && first {
        history.undo(scene)?;
    }
    result
}

/// Names the objects that the rules added, and takes out the ones that they removed. Returns
/// all names if there were any.
pub(crate) fn settle(
    world: &mut Value,
    tables: &[Table],
    reserved: Vec<String>,
) -> Result<Option<Vec<String>>, Error> {
    let changed = world.len_at("scene.added")? + world.len_at("scene.removed")?;
    if changed == 0 {
        return Ok(None);
    }
    let tick = world.get("scene.tick")?.int();
    let mut names: Vec<String> = world.read("scene.names", "")?;
    let exists = |names: &[String], n: i64| {
        usize::try_from(n).is_ok_and(|n| names.get(n).is_some_and(|name| !name.is_empty()))
    };
    let mut used: BTreeSet<_> = reserved.into_iter().chain(names.iter().cloned()).collect();
    for n in world.read::<i64>("scene.added", "")? {
        // The same step gives the same names, also when it runs again after going back.
        let slot = usize::try_from(n).ok().and_then(|n| names.get_mut(n));
        let slot = slot.ok_or_else(|| Error(format!("there is no place {n} to add")))?;
        if !slot.is_empty() {
            return Err(Error(format!("place {n} is already occupied")));
        }
        let base = format!("made-{tick}-{n}");
        *slot = base.clone();
        for suffix in 1..=used.len() {
            if !used.contains(slot) {
                break;
            }
            *slot = format!("{base}-{suffix}");
        }
        used.insert(slot.clone());
    }
    let mut gone: Vec<i64> = world.read("scene.removed", "")?;
    gone.sort_unstable();
    gone.dedup();
    gone.retain(|&n| exists(&names, n));
    let mut free: Vec<i64> = world.read("scene.free", "")?;
    for &n in &gone {
        names[n as usize].clear();
        free.push(n);
    }
    world.arrange("scene.added", &[])?;
    world.arrange("scene.removed", &[])?;
    world.write("scene.names", "", names.clone())?;
    world.write("scene.free", "", free)?;
    if !gone.is_empty() {
        for table in tables {
            table.drop_rows(world, &gone)?;
        }
    }
    Ok(Some(names))
}
