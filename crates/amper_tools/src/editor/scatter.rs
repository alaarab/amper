//! Hold B over a surface to paint the selected prop. Shift+B erases.
use super::*;
use amper_edit::scatter::{Brush, Hit};
use std::io;

pub(super) struct Pointer {
    pub cursor: Option<Vec2>,
    pub held: bool,
    pub vp: glam::Mat4,
    pub size: Vec2,
}
#[derive(Default)]
pub(super) struct Stroke {
    brush: Brush,
    erase: bool,
    centers: Vec<Hit>,
    source: String,
    target: String,
}
impl Stroke {
    pub fn hint(&self) -> String {
        let mode = if self.erase { "Erase" } else { "Paint" };
        format!(
            "{mode}    [ ] {:.2} m    - + {:.2}/m²    Release B to apply    Esc cancel",
            self.brush.radius, self.brush.density
        )
    }
    pub fn adjust(&mut self, code: KeyCode) -> bool {
        let b = &mut self.brush;
        match code {
            BracketLeft => b.radius = (b.radius / 1.25).max(0.05),
            BracketRight => b.radius = (b.radius * 1.25).min(100.),
            Minus => b.density = (b.density / 1.25).max(0.01),
            Equal => b.density = (b.density * 1.25).min(1000.),
            Escape => self.centers.clear(),
            _ => return false,
        }
        true
    }
    pub fn active(&self) -> bool {
        !self.centers.is_empty()
    }
    pub fn update<'a>(
        &mut self,
        editor: &mut Editor,
        scene: &mut dyn SceneAdapter,
        terrain: Option<&terrain::Shared>,
        shape: impl std::ops::Fn(&str, &amper_edit::Entity) -> &'a PickMesh,
        pointer: Pointer,
    ) -> io::Result<()> {
        let Pointer {
            cursor,
            held,
            vp,
            size,
        } = pointer;
        if held && cursor.is_none() {
            return Ok(());
        }
        if !self.active() {
            if !held {
                return Ok(());
            }
            self.erase = editor.brush_modifiers().0;
            self.brush = Brush::default();
            self.source = editor
                .selected
                .clone()
                .ok_or_else(|| io::Error::other("Select a prop before painting"))?;
            self.target.clear();
            if let Some(item) = scene.inspect(&self.source)
                && let Some(fields) = item.components.get("Scatter brush")
            {
                self.brush = settings(fields)?;
            } else if let Some(root) = editor.project.as_ref().and_then(|p| p.scene_roots.first()) {
                match std::fs::read(root.join("scatter.json")) {
                    Ok(bytes) => self.brush = serde_json::from_slice(&bytes)?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
        }
        let sample = |id: &str, o: Vec3, d: Vec3| -> Option<Hit> {
            if !editor.visible(id) || id == self.source {
                return None;
            }
            let item = scene.world_entity(id)?;
            if item.components.contains_key("Terrain") {
                return terrain?.scatter_hit(o, d);
            }
            if item.components.contains_key("Scatter")
                || !item.components.contains_key("Mesh") && scene.render(id)?.model.is_none()
            {
                return None;
            }
            Hit::mesh(shape(id, &item), item.transform, o, d)
        };
        if let Some(p) = cursor {
            let ndc = (p / size * 2. - Vec2::ONE) * Vec2::new(1., -1.);
            let inv = vp.inverse();
            let origin = inv.project_point3(ndc.extend(0.));
            let d = inv.project_point3(ndc.extend(0.5)) - origin;
            let hit = if self.target.is_empty() {
                let Some((id, hit)) = scene
                    .ids()
                    .into_iter()
                    .filter_map(|id| Some((sample(&id, origin, d)?, id)))
                    .min_by(|a, b| {
                        a.0.position
                            .distance_squared(origin)
                            .total_cmp(&b.0.position.distance_squared(origin))
                    })
                    .map(|(hit, id)| (id, hit))
                else {
                    return Ok(());
                };
                self.target = id;
                hit
            } else {
                let Some(hit) = sample(&self.target, origin, d) else {
                    return Ok(());
                };
                hit
            };
            if self
                .centers
                .last()
                .is_none_or(|prev| prev.position.distance(hit.position) > self.brush.radius * 0.7)
            {
                self.centers.push(hit);
            }
            let plane = Quat::from_rotation_arc(Vec3::Y, hit.normal);
            let point = |i: f32| {
                let (s, c) = (i * std::f32::consts::TAU / 48.).sin_cos();
                vp * (hit.position + plane * Vec3::new(s, 0., c) * self.brush.radius).extend(1.)
            };
            let colour = if self.erase {
                [1., 0.3, 0.1, 1.]
            } else {
                [0.3, 1., 0.6, 1.]
            };
            for i in 0..48 {
                let [a, b] = [point(i as f32), point((i + 1) as f32)];
                if a.w > 0. && b.w > 0. {
                    let screen = |p: glam::Vec4| {
                        (p.truncate().truncate() / p.w * Vec2::new(1., -1.) + Vec2::ONE)
                            * size
                            * 0.5
                    };
                    editor
                        .viewport_lines
                        .push((screen(a), screen(b), 2., colour));
                }
            }
            return Ok(());
        }
        let centers = std::mem::take(&mut self.centers);
        let tag = Component::from([
            (
                "source".into(),
                field("String", Value::Text(self.source.clone())),
            ),
            (
                "surface".into(),
                field("String", Value::Text(self.target.clone())),
            ),
        ]);
        if self.erase {
            let allowed: BTreeSet<_> = scene
                .ids()
                .into_iter()
                .filter(|id| editor.visible(id) && !editor.locked.contains(id))
                .collect();
            self.brush.erase_where(
                scene,
                &mut editor.history,
                &centers.iter().map(|h| h.position).collect::<Vec<_>>(),
                |id, e| allowed.contains(id) && e.components.get("Scatter") == Some(&tag),
            )?;
        } else {
            let Some(mut prototype) = scene.world_entity(&self.source) else {
                return Err(io::Error::other("Missing scatter source"));
            };
            prototype.local = false;
            prototype.components.insert("Scatter".into(), tag);
            let surface = scene
                .world_entity(&self.target)
                .ok_or_else(|| io::Error::other("Missing scatter surface"))?;
            let mesh = shape(&self.target, &surface);
            let radius = self.brush.radius;
            self.brush
                .paint(scene, &mut editor.history, &prototype, &centers, |p, d| {
                    let origin = p - d * radius;
                    let hit = if surface.components.contains_key("Terrain") {
                        terrain?.scatter_hit(origin, d)?
                    } else {
                        Hit::mesh(mesh, surface.transform, origin, d)?
                    };
                    (hit.position.distance(p) <= radius).then_some(hit)
                })?;
        }
        Ok(())
    }
}

use amper_edit::{Component, Field, Value};
fn field(kind: &str, value: Value) -> Field {
    Field {
        doc: None,
        kind: kind.into(),
        range: None,
        value,
    }
}
pub(super) fn configure(editor: &mut Editor, scene: &mut dyn SceneAdapter) -> io::Result<()> {
    let id = editor
        .selected
        .as_ref()
        .ok_or_else(|| io::Error::other("Select a prop first"))?;
    let mut entity = scene
        .read(id)
        .ok_or_else(|| io::Error::other("Missing prop"))?;
    let b = Brush::default();
    entity
        .components
        .entry("Scatter brush".into())
        .or_insert_with(|| {
            Component::from([
                (
                    "radius".into(),
                    field("f32", Value::Number(b.radius.into())),
                ),
                (
                    "density".into(),
                    field("f32", Value::Number(b.density.into())),
                ),
                ("scale".into(), field("Vec2", Value::Vec2(b.scale))),
                ("yaw".into(), field("Vec2", Value::Vec2(b.yaw))),
                ("align".into(), field("bool", Value::Bool(b.align))),
                ("collision".into(), field("bool", Value::Bool(b.collision))),
                (
                    "seed".into(),
                    field("i64", Value::Int { value: 1, step: 1 }),
                ),
            ])
        });
    editor.history.set(scene, id, Some(entity))
}
fn settings(c: &Component) -> io::Result<Brush> {
    let mut b = Brush::default();
    for (k, v) in c {
        match (k.as_str(), &v.value) {
            ("radius", Value::Number(n)) => b.radius = *n as f32,
            ("density", Value::Number(n)) => b.density = *n as f32,
            ("scale", Value::Vec2(v)) => b.scale = *v,
            ("yaw", Value::Vec2(v)) => b.yaw = *v,
            ("align", Value::Bool(v)) => b.align = *v,
            ("collision", Value::Bool(v)) => b.collision = *v,
            ("seed", Value::Int { value, .. }) => b.seed = *value as u64,
            _ => return Err(io::Error::other(format!("Invalid scatter field {k}"))),
        }
    }
    Ok(b)
}

#[derive(Default)]
pub(super) struct Layer {
    pub items: Vec<amper_render::multimesh::Placement>,
    pub radius: f32,
    pub batch: Option<std::sync::Arc<amper_render::multimesh::MultiMesh>>,
}

#[test]
fn round6_scatter_samples_world_surface() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    scene
        .entities
        .entry("root".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    let row = scene.entities.entry("root/floor".into()).or_default();
    row.local = true;
    row.transform.translation.x = -10.;
    row.components.insert("Mesh".into(), Default::default());
    let mesh = PickMesh::new(vec![[
        Vec3::new(-1., -1., 0.25),
        Vec3::new(0., 1., 0.25),
        Vec3::new(1., -1., 0.25),
    ]]);
    let mut editor = Editor::default();
    editor.selected = Some("prop".into());
    let mut stroke = Stroke::default();
    stroke
        .update(
            &mut editor,
            &mut scene,
            None,
            |_, _| &mesh,
            Pointer {
                cursor: Some(Vec2::ONE),
                held: true,
                vp: glam::Mat4::IDENTITY,
                size: Vec2::splat(2.),
            },
        )
        .unwrap();
    assert_eq!(stroke.target, "root/floor");
}
