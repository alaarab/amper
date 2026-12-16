//! Seeded world-space brush. Commit all dabs from a pointer drag together.
#![allow(
    clippy::disallowed_methods,
    reason = "editor placement runs outside deterministic simulation"
)]
use crate::{Entity, History, SceneAdapter, Transform};
use glam::{Quat, Vec3};
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Settings for painting repeated model instances.
pub struct Brush {
    /// Positive sampling and erasing radius in metres.
    pub radius: f32,
    /// Attempts per square metre.
    pub density: f32,
    /// Positive minimum and maximum uniform scale factors applied to the prototype.
    pub scale: [f32; 2],
    /// Endpoints of the random yaw interval in radians.
    pub yaw: [f32; 2],
    /// Orient instances to the surface normal.
    pub align: bool,
    /// Keep the prototype’s Collision component on painted copies.
    pub collision: bool,
    /// Seed for repeatable placement.
    pub seed: u64,
}

impl Default for Brush {
    fn default() -> Self {
        Self {
            radius: 2.,
            density: 1.,
            scale: [0.8, 1.2],
            yaw: [0., std::f32::consts::TAU],
            align: true,
            collision: false,
            seed: 1,
        }
    }
}

#[derive(Clone, Copy)]
/// Surface sampled by the placement brush.
pub struct Hit {
    /// World position under the pointer.
    pub position: Vec3,
    /// Direction away from the hit surface.
    pub normal: Vec3,
}

/// Project each candidate onto the selected mesh or terrain. Return None for gaps.
impl Brush {
    /// Scatters copies of the prototype at projected hits and counts placements as one history
    /// batch.
    ///
    /// # Errors
    /// Fails for invalid settings, strokes exceeding 8192 attempts or rejected edits.
    pub fn paint(
        &self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
        prototype: &Entity,
        centers: &[Hit],
        mut project: impl FnMut(Vec3, Vec3) -> Option<Hit>,
    ) -> io::Result<usize> {
        let attempts = std::f32::consts::PI * self.radius * self.radius * self.density;
        if !(0.0..=8192.).contains(&(attempts.ceil() * centers.len().max(1) as f32))
            || self.density < 0.
            || self.radius <= 0.
            || self.scale[0] <= 0.
            || self.scale[1] < self.scale[0]
            || !self.scale.into_iter().chain(self.yaw).all(f32::is_finite)
        {
            return Err(io::Error::other(
                "Invalid brush or stroke exceeds 8192 samples",
            ));
        }
        let mut state = self.seed;
        let mut random = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 40) as f32 / 16777216.
        };
        let mut edits = BTreeMap::new();
        let mut next = scene.ids().len();
        for center in centers {
            let Some(axis) = center.normal.try_normalize() else {
                continue;
            };
            let plane = Quat::from_rotation_arc(Vec3::Y, axis);
            for _ in 0..(attempts.floor() as usize + usize::from(random() < attempts.fract())) {
                let r = self.radius * random().sqrt();
                let (s, c) = (random() * std::f32::consts::TAU).sin_cos();
                let yaw = self.yaw[0] + random() * (self.yaw[1] - self.yaw[0]);
                let scale = self.scale[0] + random() * (self.scale[1] - self.scale[0]);
                let Some(hit) =
                    project(center.position + plane * Vec3::new(c * r, 0., s * r), -axis)
                else {
                    continue;
                };
                let Some(n) = hit.normal.try_normalize() else {
                    continue;
                };
                let up = if self.align { n } else { Vec3::Y };
                let mut item = prototype.clone();
                item.transform = Transform {
                    translation: hit.position,
                    rotation: Quat::from_rotation_arc(Vec3::Y, up)
                        * Quat::from_rotation_y(yaw)
                        * prototype.transform.rotation,
                    scale: prototype.transform.scale * scale,
                };
                if !self.collision {
                    item.components.remove("Collision");
                }
                item.components.remove("Scatter brush");
                item.components.entry("Scatter".into()).or_default();
                let id = loop {
                    let id = format!("scatter-{next:04}-{:x}", self.seed);
                    next += 1;
                    if scene.read(&id).is_none() {
                        break id;
                    }
                };
                edits.insert(id, Some(item));
            }
        }
        let count = edits.len();
        history.batch(scene, edits, false)?;
        Ok(count)
    }

    /// Removes and counts entities whose world origins are within the brush radius of any center,
    /// including the boundary. Each must have a `scatter-` ID prefix, a `Scatter` component
    /// and its own hidden flag clear.
    ///
    /// # Errors
    /// Propagates failures applying the removal batch.
    pub fn erase(
        &self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
        centers: &[Vec3],
    ) -> io::Result<usize> {
        self.erase_where(scene, history, centers, |_, _| true)
    }

    /// Like [`Self::erase`], removes and counts matching placements, limited to those accepted by `allowed`.
    /// Use the predicate to enforce editor visibility and locking rules.
    ///
    /// # Errors
    /// Propagates failures applying the removal batch.
    pub fn erase_where(
        &self,
        scene: &mut dyn SceneAdapter,
        history: &mut History,
        centers: &[Vec3],
        allowed: impl Fn(&str, &Entity) -> bool,
    ) -> io::Result<usize> {
        let mut edits = BTreeMap::new();
        for id in scene.ids() {
            if id.starts_with("scatter-")
                && let Some(item) = scene.world_entity(&id)
                && !item.hidden
                && allowed(&id, &item)
                && item.components.contains_key("Scatter")
                && centers
                    .iter()
                    .any(|p| p.distance(item.transform.translation) <= self.radius)
            {
                edits.insert(id, None);
            }
        }
        let count = edits.len();
        history.batch(scene, edits, false)?;
        Ok(count)
    }
}

impl Hit {
    /// Sample the frontmost visible triangle, respecting alpha coverage and mirrored scale.
    pub fn mesh(
        mesh: &crate::viewport::PickMesh,
        t: Transform,
        origin: Vec3,
        direction: Vec3,
    ) -> Option<Self> {
        let (distance, triangle) = mesh.intersection(t, origin, direction)?;
        let [a, b, c] = triangle.map(|p| t.affine().transform_point3(p));
        let normal = (b - a).cross(c - a).try_normalize()?;
        Some(Self {
            position: origin + distance * direction,
            normal: if normal.dot(direction) > 0. {
                -normal
            } else {
                normal
            },
        })
    }

    /// Samples height at x and z and estimates the normal using neighbors one step away in world
    /// units. Missing samples or a degenerate normal yield no hit.
    pub fn terrain(
        x: f32,
        z: f32,
        step: f32,
        height: impl Fn(f32, f32) -> Option<f32>,
    ) -> Option<Self> {
        let normal = Vec3::new(
            height(x - step, z)? - height(x + step, z)?,
            2. * step,
            height(x, z - step)? - height(x, z + step)?,
        )
        .try_normalize()?;
        Some(Self {
            position: Vec3::new(x, height(x, z)?, z),
            normal,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsonScene;
    #[test]
    fn seeded_stroke() {
        let mut scene = JsonScene::new("test.json".into(), Default::default());
        let mut history = History::default();
        let mut prop = Entity::default();
        prop.components
            .insert("Collision".into(), Default::default());
        let brush = Brush::default();
        let paint = |scene: &mut JsonScene, history: &mut History| {
            brush
                .paint(
                    scene,
                    history,
                    &prop,
                    &[Hit {
                        position: Vec3::ZERO,
                        normal: Vec3::Y,
                    }],
                    |position, _| {
                        Some(Hit {
                            position,
                            normal: Vec3::X,
                        })
                    },
                )
                .unwrap()
        };
        assert!(paint(&mut scene, &mut history) >= 12);
        let snapshot = |scene: &JsonScene| {
            scene
                .ids()
                .iter()
                .map(|id| scene.read(id).unwrap())
                .collect::<Vec<_>>()
        };
        let before = snapshot(&scene);
        assert!(
            before
                .iter()
                .all(|e| !e.components.contains_key("Collision")
                    && (e.transform.rotation * Vec3::Y).distance(Vec3::X) < 1e-5)
        );
        brush
            .erase(&mut scene, &mut history, &[Vec3::ZERO])
            .unwrap();
        assert!(scene.ids().is_empty());
        history.undo(&mut scene).unwrap();
        assert_eq!(before, snapshot(&scene));
        history.undo(&mut scene).unwrap();
        paint(&mut scene, &mut history);
        assert_eq!(before, snapshot(&scene));
    }

    #[test]
    fn mesh_and_terrain_round_trip() {
        let mesh = crate::viewport::PickMesh::new(vec![[
            Vec3::new(-4., 0., -4.),
            Vec3::new(4., 0., -4.),
            Vec3::new(0., 0., 4.),
        ]]);
        let center = Hit::mesh(&mesh, Transform::default(), Vec3::Y, -Vec3::Y).unwrap();
        assert_eq!(center.normal, Vec3::Y);
        let mut scene = JsonScene::new("scatter.json".into(), Default::default());
        let mut history = History::default();
        let mut source = Entity::default();
        source
            .components
            .insert("Collision".into(), Default::default());
        let brush = Brush {
            collision: true,
            ..Default::default()
        };
        let count = brush
            .paint(&mut scene, &mut history, &source, &[center], |p, _| {
                Hit::terrain(p.x, p.z, 0.1, |x, z| Some(x + z))
            })
            .unwrap();
        assert!(count > 0);
        let bytes = scene.encode().unwrap();
        history.undo(&mut scene).unwrap();
        assert!(scene.ids().is_empty());
        history.redo(&mut scene).unwrap();
        assert_eq!(scene.encode().unwrap(), bytes);
        let restored = JsonScene::parse("scatter.json".into(), &bytes).unwrap();
        assert_eq!(restored.ids().len(), count);
        for e in restored.entities.values() {
            assert!(e.components.contains_key("Collision"));
            let p = e.transform.translation;
            assert!((p.y - p.x - p.z).abs() < 1e-5);
        }
    }
}

#[test]
fn round6_erase_uses_world_distance() {
    let mut scene = crate::JsonScene::new(Default::default(), Default::default());
    scene
        .entities
        .entry("scatter-root".into())
        .or_default()
        .transform
        .translation
        .x = 100.;
    let row = scene
        .entities
        .entry("scatter-root/leaf".into())
        .or_default();
    row.local = true;
    row.components.insert("Scatter".into(), Default::default());
    assert_eq!(
        Brush::default()
            .erase(&mut scene, &mut History::default(), &[Vec3::X * 100.])
            .unwrap(),
        1
    );
}
