//! Selection and gizmo gestures shared by live and standalone editors.
#![allow(
    clippy::disallowed_methods,
    reason = "editor UI runs outside deterministic simulation"
)]
use crate::{Document, Entity, SceneAdapter, Transform, viewport::*};
use glam::{Mat4, Quat, Vec2, Vec3};

#[derive(Default)]
/// Active scene node, secondary selections and gesture modifiers.
pub struct Selection {
    /// Primary path used for the inspector and active pivot.
    pub selected: Option<String>,
    /// Additional paths participating in group edits.
    pub others: Vec<String>,
    /// Toggle membership when selecting a node.
    pub ctrl: bool,
    /// Preserve existing members when choosing another node.
    pub shift: bool,
    /// Use the active origin as pivot instead of the selection centroid.
    pub active_pivot: bool,
}
impl Selection {
    /// Replaces selection, adds with Shift or toggles with Ctrl. An unmodified miss clears it.
    pub fn choose(&mut self, id: Option<String>) {
        if !self.ctrl && !self.shift {
            self.others.clear();
            self.selected = id;
            return;
        }
        let Some(id) = id else { return };
        if self.ctrl {
            if self.selected.as_ref() == Some(&id) {
                self.selected = self.others.pop();
                return;
            }
            if let Some(i) = self.others.iter().position(|v| v == &id) {
                self.others.remove(i);
                return;
            }
        }
        if let Some(old) = self.selected.replace(id.clone())
            && old != id
        {
            self.others.push(old);
        }
        self.others.retain(|v| v != &id);
    }

    /// Keeps the supplied pose unless centering is enabled, then averages its translation with
    /// secondary world positions. Missing secondary entities count as positions at the origin.
    pub fn pivot(&self, s: &dyn SceneAdapter, mut pose: Transform) -> Transform {
        if !self.active_pivot && !self.others.is_empty() {
            let mut sum = pose.translation;
            for id in &self.others {
                if let Some(e) = s.world_entity(id) {
                    sum += e.transform.translation
                }
            }
            pose.translation = sum / (self.others.len() + 1) as f32;
        }
        pose
    }
    /// Selects projected origins inside the inclusive rectangle and clip depth range.
    /// Shift adds hits to the selection and Ctrl toggles them.
    pub fn marquee(&mut self, s: &dyn SceneAdapter, vp: Mat4, size: Vec2, a: Vec2, b: Vec2) {
        self.marquee_where(s, vp, size, a, b, |_| true);
    }
    /// Applies rectangle selection only to paths accepted by the predicate, using the same pixel
    /// units for corners and viewport size.
    pub fn marquee_where(
        &mut self,
        s: &dyn SceneAdapter,
        vp: Mat4,
        size: Vec2,
        a: Vec2,
        b: Vec2,
        allowed: impl Fn(&str) -> bool,
    ) {
        let mut hits = Vec::new();
        for id in s.ids() {
            if !allowed(&id) {
                continue;
            }
            let Some(e) = s.world_entity(&id) else {
                continue;
            };
            let h = vp * e.transform.translation.extend(1.);
            if h.w <= 0. || h.z < 0. || h.z > h.w {
                continue;
            }
            let p = (h.truncate().truncate() / h.w * Vec2::new(1., -1.) + Vec2::ONE) * size * 0.5;
            if p.cmpge(a.min(b)).all() && p.cmple(a.max(b)).all() {
                hits.push(id)
            }
        }
        if !self.ctrl && !self.shift {
            self.selected = None;
            self.others.clear()
        }
        let shift = self.shift;
        self.shift = true;
        for id in hits {
            self.choose(Some(id))
        }
        self.shift = shift;
    }
}
/// Press-time selection and gizmo state for computing repeatable drag previews.
pub struct Drag {
    /// Initial entities used for every sample to avoid accumulating rounding errors.
    pub original: Document,
    /// Active node when the gesture began.
    pub id: String,
    /// Pointer coordinates in viewport pixels at press time.
    pub start: Vec2,
    /// Screen-space unit vector along which cursor movement counts.
    pub direction: Vec2,
    /// Unit basis axis before applying the selected coordinate space.
    pub axis: Vec3,
    /// Shared pivot and orientation at pointer press.
    pub pose: Transform,
}
impl Drag {
    /// Projects 100 pixels of travel to one unit of delta. Unless free, snaps rotation to 15
    /// degrees and other tools to quarter units.
    pub fn snapped(
        &self,
        space: Space,
        tool: Tool,
        cursor: Vec2,
        free: bool,
    ) -> std::collections::BTreeMap<String, Option<Entity>> {
        let delta = (cursor - self.start).dot(self.direction) / 100.;
        let step = if free {
            0.
        } else if tool == Tool::Rotate {
            15f32.to_radians()
        } else {
            0.25
        };
        self.sample(space, tool, delta, step)
    }

    /// Samples the original poses using world units, radians or additive scale increments.
    /// Scaling a group also stretches offsets from the pivot proportionally along the axis.
    pub fn sample(
        &self,
        space: Space,
        tool: Tool,
        delta: f32,
        step: f32,
    ) -> std::collections::BTreeMap<String, Option<Entity>> {
        let axis = space.axis(self.pose, self.axis);
        let amount = snap(delta, step);
        self.original
            .iter()
            .map(|(id, original)| {
                let mut e = original.clone();
                let t = &mut e.transform;
                let offset = t.translation - self.pose.translation;
                if amount != 0. {
                    if self.original.len() == 1 {
                        *t = space.drag(*t, tool, self.axis, delta, step);
                    } else {
                        match tool {
                            Tool::Move => t.translation += amount * axis,
                            Tool::Rotate => {
                                let r = Quat::from_axis_angle(axis, amount);
                                t.translation = self.pose.translation + r * offset;
                                t.rotation = (r * t.rotation).normalize();
                            }
                            Tool::Scale => {
                                let stretch = amount.max(-0.99);
                                t.translation += axis * offset.dot(axis) * stretch;
                                t.scale =
                                    Space::World.drag(*t, Tool::Scale, axis, amount, 0.).scale;
                            }
                        }
                    }
                }
                (id.clone(), Some(e))
            })
            .collect()
    }
}
/// Chooses the nearest supplied hit or forward intersection with y = 0. Only the ground point
/// snaps to quarter units unless free.
pub fn placement(
    o: Vec3,
    d: Vec3,
    hits: impl Iterator<Item = (f32, Vec3)>,
    free: bool,
) -> Option<Vec3> {
    let ground = (d.y.abs() > 1e-7).then(|| -o.y / d.y).filter(|v| *v >= 0.);
    let ground = ground.map(|dist| {
        let p = o + d * dist;
        (dist, if free { p } else { (p * 4.).round() * 0.25 })
    });
    hits.chain(ground)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|v| v.1)
}

/// Move a path and all its descendants as one reversible edit.
pub use crate::tree::rename as move_path;

/// Rewrites selected paths under a moved root, preserving each descendant suffix.
pub fn remap<'a>(ids: impl Iterator<Item = &'a mut String>, from: &str, to: &str) {
    for id in ids {
        if let Some(tail) = id.strip_prefix(from)
            && (tail.is_empty() || tail.starts_with('/'))
        {
            *id = format!("{to}{tail}");
        }
    }
}

impl crate::History {
    /// Undoes a group and maps selected paths back across branch moves.
    ///
    /// # Errors
    /// Propagates undo errors before changing the supplied paths.
    pub fn undo_selected<'a>(
        &mut self,
        scene: &mut dyn SceneAdapter,
        ids: impl Iterator<Item = &'a mut String>,
    ) -> std::io::Result<()> {
        if self.undo.is_empty() {
            return Ok(());
        }
        self.undo(scene)?;
        for id in ids {
            if let Some((to, from)) = self
                .redo
                .last()
                .unwrap()
                .moved
                .iter()
                .filter(|(_, from)| crate::tree::within(id, from))
                .max_by_key(|(_, from)| from.len())
            {
                remap(std::iter::once(id), from, to);
            }
        }
        Ok(())
    }
    /// Replays the next group and updates selected paths for moved branches.
    ///
    /// # Errors
    /// Propagates replay errors before remapping selection.
    pub fn redo_selected<'a>(
        &mut self,
        scene: &mut dyn SceneAdapter,
        ids: impl Iterator<Item = &'a mut String>,
    ) -> std::io::Result<()> {
        if self.redo.is_empty() {
            return Ok(());
        }
        self.redo(scene)?;
        for id in ids {
            if let Some((from, to)) = self
                .undo
                .last()
                .unwrap()
                .moved
                .iter()
                .filter(|(from, _)| crate::tree::within(id, from))
                .max_by_key(|(from, _)| from.len())
            {
                remap(std::iter::once(id), from, to);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{History, JsonScene};

    #[test]
    fn move_subtree_and_undo() {
        let original: Document = ["a", "a/b", "ab", "room/table"]
            .into_iter()
            .map(|id| (id.into(), Entity::default()))
            .collect();
        let mut scene = JsonScene::new(Default::default(), original.clone());
        let mut history = History::default();
        for invalid in ["a/b/c", "room", "ab", "/empty"] {
            assert!(move_path(&mut scene, &mut history, "a", invalid).is_err());
        }
        move_path(&mut scene, &mut history, "a", "room/chair").unwrap();
        assert_eq!(
            scene.ids(),
            ["ab", "room/chair", "room/chair/b", "room/table"]
        );
        let mut ids = [
            "room/chair".to_string(),
            "room/chair/b".to_string(),
            "ab".to_string(),
        ];
        history.undo_selected(&mut scene, ids.iter_mut()).unwrap();
        assert_eq!(ids, ["a", "a/b", "ab"]);
        assert_eq!(scene.entities, original);
        history.redo_selected(&mut scene, ids.iter_mut()).unwrap();
        assert_eq!(ids, ["room/chair", "room/chair/b", "ab"]);
    }

    #[test]
    fn redo_follows_a_child_moved_apart_from_its_parent() {
        let original: Document = ["a", "a/c", "b"]
            .into_iter()
            .map(|id| (id.into(), Entity::default()))
            .collect();
        let mut scene = JsonScene::new(Default::default(), original);
        let mut history = History::default();
        let changes = [
            ("a".into(), None),
            ("a/c".into(), None),
            ("b/a".into(), Some(Entity::default())),
            ("c".into(), Some(Entity::default())),
        ]
        .into();
        // The parent comes first, so the child's own move is not the first match.
        let moves = vec![("a".into(), "b/a".into()), ("a/c".into(), "c".into())];
        crate::tree::commit_move(&mut scene, &mut history, changes, moves, None).unwrap();
        let mut ids = ["b/a".to_string(), "c".to_string()];
        history.undo_selected(&mut scene, ids.iter_mut()).unwrap();
        assert_eq!(ids, ["a", "a/c"]);
        history.redo_selected(&mut scene, ids.iter_mut()).unwrap();
        assert_eq!(ids, ["b/a", "c"]);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[test]
fn snapped_drag_saves_one_line() -> std::io::Result<()> {
    use crate::{History, JsonScene};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("studio.json");
    let source = include_str!("../../../examples/editor/scenes/studio.json");
    std::fs::write(&path, source)?;
    let mut scene = JsonScene::load_checked(&path)?;
    let id = "stage/block".to_owned();
    let entity = scene.read(&id).unwrap();
    let drag = Drag {
        pose: entity.transform,
        original: [(id.clone(), entity)].into(),
        id,
        start: Vec2::ZERO,
        direction: Vec2::X,
        axis: Vec3::X,
    };
    let mut history = History::default();
    history.batch(
        &mut scene,
        drag.snapped(Space::World, Tool::Move, Vec2::X * 28., false),
        true,
    )?;
    scene.save()?;
    assert_eq!(
        std::fs::read_to_string(&path)?,
        source.replace("[1.0, -0.185, 0.0]", "[1.25, -0.185, 0.0]")
    );
    scene.save()?;
    history.undo(&mut scene)?;
    scene.save()?;
    assert_eq!(std::fs::read_to_string(&path)?, source);
    std::fs::write(&path, "{}")?;
    assert!(scene.save().is_err());
    assert_eq!(std::fs::read_to_string(&path)?, "{}");
    Ok(())
}

#[test]
fn rejected_reparent_rolls_back_all_changes() {
    use crate::{History, JsonScene};
    use std::{io, path::Path};
    struct Restricted(JsonScene);
    impl SceneAdapter for Restricted {
        fn ids(&self) -> Vec<String> {
            self.0.ids()
        }
        fn read(&self, id: &str) -> Option<Entity> {
            self.0.read(id)
        }
        fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
            self.0.apply(id, e)
        }
        fn spawn(&mut self, id: &str, e: Entity) -> io::Result<()> {
            if id == "z/child" {
                return Err(io::Error::other("reserved path"));
            }
            self.0.spawn(id, e)
        }
        fn remove(&mut self, id: &str) -> io::Result<()> {
            self.0.remove(id)
        }
        fn path(&self) -> &Path {
            self.0.path()
        }
        fn encode(&self) -> io::Result<Vec<u8>> {
            self.0.encode()
        }
    }
    let original: Document = ["a", "a/child"]
        .into_iter()
        .map(|id| (id.into(), Entity::default()))
        .collect();
    let mut scene = Restricted(JsonScene::new(Default::default(), original.clone()));
    let mut history = History::default();
    assert!(move_path(&mut scene, &mut history, "a", "z").is_err());
    assert_eq!(scene.0.entities, original);
    assert!(history.undo.is_empty());
}
