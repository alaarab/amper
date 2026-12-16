//! Collision handles and an isolated, fixed-step preview for native scenes.
use super::*;
use amper_2d::{Affine2, Transform2D};
use amper_physics::dim2::{
    Body2D, Body2D::*, Shape2D, World, canvas_transform, gizmo::CollisionShape2D,
    rapier::prelude::RigidBodyHandle,
};
use serde::{Deserialize, Serialize};

const PPM: f32 = 64.;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Fixture {
    body: Body2D,
    collider: CollisionShape2D,
}

#[derive(Default)]
pub(super) struct Preview {
    simulation: Option<Simulation>,
    grab: Option<(Vec2, Vec2)>,
    pub drag: Option<(usize, usize, Fixture)>,
}
struct Simulation {
    world: World,
    bodies: BTreeMap<usize, RigidBodyHandle>,
    start: Option<u64>,
    steps: u64,
}

fn rigid(matrix: Affine2) -> Result<Transform2D, &'static str> {
    let (scale, rotation, position) = matrix.to_scale_angle_translation();
    if !scale.abs_diff_eq(Vec2::ONE, 0.0001)
        || matrix.matrix2.x_axis.dot(matrix.matrix2.y_axis).abs() > 0.0001
    {
        return Err("Physics requires unit scale and no skew");
    }
    Ok(Transform2D {
        position,
        rotation,
        ..Default::default()
    })
}

impl Preview {
    /// Stop previewing and discard the simulated world.
    pub fn reset(&mut self) {
        self.simulation = None;
    }
    /// Whether a preview world is available to step.
    pub fn running(&self) -> bool {
        self.simulation.is_some()
    }
    /// Build an isolated physics world from tile collisions and scene fixtures.
    ///
    /// # Errors
    ///
    /// Rejects unsupported transforms and invalid tile or body collider data.
    pub fn start(&mut self, nodes: &scene::Nodes, map: &TileMap) -> Result<(), &'static str> {
        let mut world = World::new();
        for layer in &map.layers {
            world.attach_tiles(layer, &map.set, [i32::MIN; 2], [i32::MAX; 2], PPM)?;
        }
        let mut bodies = BTreeMap::new();
        for (i, n) in nodes.items.iter().enumerate() {
            if let Some(f) = &n.fixture {
                let (b, _) = f
                    .collider
                    .spawn(&mut world, f.body, rigid(nodes.world(i))?, PPM)?;
                bodies.insert(i, b);
            }
        }
        self.simulation = Some(Simulation {
            world,
            bodies,
            start: None,
            steps: 0,
        });
        Ok(())
    }
    /// Step at 60 Hz using an absolute millisecond timestamp, starting at the first call. Run at
    /// most eight steps and skip excess backlog.
    pub fn advance(&mut self, ms: u64) {
        let Some(s) = &mut self.simulation else {
            return;
        };
        let target = ms.saturating_sub(*s.start.get_or_insert(ms)) * 60 / 1000;
        for _ in s.steps..target.min(s.steps + 8) {
            s.world.step(&mut Vec::new());
        }
        s.steps = target;
    }
}

fn next_shape(shape: &Shape2D) -> Shape2D {
    use Shape2D::*;
    match shape {
        Rectangle(_) => Circle(0.5),
        Circle(_) => Capsule {
            radius: 0.3,
            half_segment: 0.4,
        },
        Capsule { .. } => ConvexPolygon(vec![Vec2::NEG_X, Vec2::NEG_Y, Vec2::X]),
        ConvexPolygon(_) => Segment([Vec2::NEG_X, Vec2::X]),
        Segment(_) => ConcavePolygon(vec![[Vec2::NEG_X, Vec2::Y], [Vec2::Y, Vec2::X]]),
        ConcavePolygon(_) => Rectangle(Vec2::splat(0.5)),
    }
}

impl Tiles {
    pub(super) fn display_matrix(&self, i: usize) -> Affine2 {
        if let Some(s) = &self.physics.simulation
            && let Some(b) = s.bodies.get(&i)
        {
            return canvas_transform(&s.world.bodies[*b], PPM).affine();
        }
        let n = &self.nodes.items[i];
        n.parent
            .map_or(Affine2::IDENTITY, |p| self.display_matrix(p))
            * n.node.transform.affine()
    }
    pub(super) fn record_fixture(&mut self, i: usize, old: Option<Fixture>) {
        self.nodes.items[i].fixture_changed = true;
        self.undo.push(Patch {
            node: Some(i),
            physics: Some((i, old)),
            layer: self.layer,
            ..Default::default()
        });
        self.redo.clear();
        self.dirty = true;
    }
    pub(super) fn physics_panel(&mut self, cx: &mut PanelCx<'_>, b: Bounds, y: f32) {
        let i = self.nodes.selected.unwrap();
        use amper_client::ui::accessibility::FieldKind::{Button, Toggle};
        let mut top = y + 32.;
        let row = |y| Bounds { y: b.y + y, ..b };
        let node_id = self.nodes.items[i].id.clone();
        let node = &self.nodes.items[i].node;
        cx.inspector_section(
            row(top),
            &format!(
                "{}   /   {}",
                if node.sprite.is_some() {
                    "Sprite2D"
                } else {
                    "Node2D"
                },
                node.name
            ),
        );
        top += 30.;
        if !self.physics.running() {
            top = self.transform_panel(cx, b, top);
        }
        cx.inspector_section(row(top), "Physics");
        top += 29.;
        let mut action = None;
        let mut field = |index, name, value: &str, kind| {
            if top + 24. <= b.height
                && cx
                    .inspector_field(row(top), &node_id, name, value, kind, false)
                    .is_some()
            {
                action = Some(index);
            }
            top += 29.;
        };
        field(
            2,
            "Preview",
            if self.physics.running() {
                "Reset"
            } else {
                "Simulate"
            },
            Button,
        );
        if !self.physics.running() {
            if let Some(f) = &self.nodes.items[i].fixture {
                let name = match f.collider.shape {
                    Shape2D::Circle(_) => "Circle",
                    Shape2D::Rectangle(_) => "Rectangle",
                    Shape2D::Capsule { .. } => "Capsule",
                    Shape2D::ConvexPolygon(_) => "Convex",
                    Shape2D::Segment(_) => "Segment",
                    Shape2D::ConcavePolygon(_) => "Concave",
                };

                field(3, "Body", &format!("{:?}", f.body), Button);
                field(4, "Shape", name, Button);
                if !matches!(f.body, Area2D) {
                    field(
                        5,
                        "One-way",
                        if f.collider.one_way { "On" } else { "Off" },
                        Toggle,
                    );
                }
                field(
                    6,
                    "Disabled",
                    if f.collider.disabled { "On" } else { "Off" },
                    Toggle,
                );
                field(7, "Collider", "Remove physics", Button);
            } else {
                field(7, "Collider", "Add physics", Button);
            }
        }
        let Some(j) = action else { return };
        if j == 2 {
            if self.physics.running() {
                self.physics.reset()
            } else if let Err(e) = self.physics.start(&self.nodes, &self.map) {
                self.status = e.into()
            } else {
                self.view.select = true;
                self.anchor = None;
                self.draft = Draft::default();
            }
            return;
        }
        if self.nodes.items[i].fixture.is_none()
            && let Err(e) = rigid(self.nodes.world(i))
        {
            self.status = e.into();
            return;
        }
        let state = &mut self.nodes.items[i].fixture;
        let old = state.clone();
        if let Some(f) = state {
            match j {
                3 => {
                    f.body = match f.body {
                        StaticBody2D => RigidBody2D,
                        RigidBody2D => CharacterBody2D,
                        CharacterBody2D => Area2D,
                        Area2D => StaticBody2D,
                    };
                    if matches!(f.body, Area2D) {
                        f.collider.one_way = false;
                    }
                }
                4 => f.collider.shape = next_shape(&f.collider.shape),
                5 if !matches!(f.body, Area2D) => f.collider.one_way ^= true,
                6 => f.collider.disabled ^= true,
                7 => *state = None,
                _ => return,
            }
        } else {
            *state = Some(Fixture::new(Shape2D::Rectangle(Vec2::splat(0.5))));
        }
        self.record_fixture(i, old);
    }
    fn edit_vertex(&mut self, i: usize, cursor: Vec2, remove: bool) -> bool {
        let Some(old) = self.nodes.items[i].fixture.as_ref() else {
            return false;
        };
        let Ok(t) = rigid(self.nodes.world(i)) else {
            return false;
        };
        let pointer = t.affine().inverse().transform_point2(cursor) / PPM;
        let cursor = if remove {
            cursor
        } else {
            self.view.snapped(cursor, self.map.set.size)
        };
        let p = t.affine().inverse().transform_point2(cursor) / PPM;
        let Some(shape) = vertex(
            &old.collider.shape,
            pointer,
            p,
            9. / (PPM * self.view.zoom),
            remove,
        ) else {
            self.status = "Choose a valid hull point or a nearby edge or vertex".into();
            return false;
        };
        self.status.clear();
        let mut next = old.clone();
        next.collider.shape = shape;
        let old = self.nodes.items[i].fixture.replace(next);
        self.record_fixture(i, old);
        true
    }
    pub(super) fn shape_input(
        &mut self,
        cx: &mut PanelCx<'_>,
        camera: Affine2,
        mouse: Option<Vec2>,
    ) -> bool {
        if self.physics.drag.is_none()
            && !self.view.dragging()
            && self.draft.target.is_none()
            && let (Some(i), Some(m)) = (self.nodes.selected, mouse)
            && let Some(remove) = cx
                .keys
                .iter()
                .filter(|k| k.pressed && !k.repeat)
                .find_map(|k| match k.physical {
                    PhysicalKey::Code(KeyI) => Some(false),
                    PhysicalKey::Code(KeyU) => Some(true),
                    _ => None,
                })
        {
            return self.edit_vertex(i, camera.inverse().transform_point2(m), remove);
        }
        let ppm = PPM * self.view.zoom;
        if cx.pressed
            && let Some(i) = self.nodes.selected
            && let Some(f) = &self.nodes.items[i].fixture
            && let Ok(mut t) = rigid(self.nodes.world(i))
        {
            t.position = camera.transform_point2(t.position);
            if let Some(m) = mouse
                && let Ok(g) = f.collider.shape.gizmo(t, ppm)
                && let Some(k) = g.pick(m, 8.)
            {
                self.physics.grab = Some((m, g.handles[k] - m));
                self.physics.drag = Some((i, k, f.clone()));
            }
        }
        let Some((i, k, old)) = &self.physics.drag else {
            return false;
        };
        let i = *i;
        if cx
            .keys
            .iter()
            .any(|key| key.pressed && key.physical == PhysicalKey::Code(Escape))
        {
            self.nodes.items[i].fixture = Some(old.clone());
            self.physics.drag = None;
            return true;
        }
        if let (Some(m), Some((start, _))) = (mouse, self.physics.grab)
            && m.distance(start) < 2.
        {
            self.nodes.items[i].fixture = Some(old.clone());
        } else if let Some(m) = mouse
            && let Some((start, offset)) = self.physics.grab
            && m.distance(start) >= 2.
            && let Ok(t) = rigid(self.nodes.world(i))
            && let Some(shape) = old.collider.shape.drag(
                t,
                PPM,
                *k,
                self.view.snapped(
                    camera.inverse().transform_point2(m + offset),
                    self.map.set.size,
                ),
            )
            && let Some(fixture) = &mut self.nodes.items[i].fixture
        {
            fixture.collider.shape = shape;
        }
        if !cx.held {
            let (_, _, old) = self.physics.drag.take().unwrap();
            if self.nodes.items[i]
                .fixture
                .as_ref()
                .is_some_and(|f| f.collider.shape != old.collider.shape)
            {
                self.record_fixture(i, Some(old));
            }
        }
        true
    }
    pub(super) fn pick_outline(&self, camera: Affine2, point: Vec2) -> Option<usize> {
        if self.view.hide_shapes {
            return None;
        }
        self.nodes
            .draw_order()
            .into_iter()
            .rev()
            .find_map(|(i, _)| {
                let shape = &self.nodes.items[i].fixture.as_ref()?.collider.shape;
                let mut t = rigid(self.nodes.world(i)).ok()?;
                t.position = camera.transform_point2(t.position);
                let g = shape.gizmo(t, PPM * self.view.zoom).ok()?;
                g.lines
                    .iter()
                    .any(|&[a, b]| {
                        let d = b - a;
                        point.distance(
                            a + d * ((point - a).dot(d) / d.length_squared()).clamp(0., 1.),
                        ) <= 5.
                    })
                    .then_some(i)
            })
    }
    pub(super) fn draw_shapes(
        &self,
        mut line: impl FnMut(Vec2, Vec2, f32, [f32; 4]),
        camera: Affine2,
        min: Vec2,
        max: Vec2,
    ) {
        if self.view.hide_shapes {
            return;
        }
        let inside = |p: Vec2| p.cmpge(min).all() && p.cmple(max).all();
        for (i, n) in self.nodes.items.iter().enumerate() {
            let Some(f) = &n.fixture else { continue };
            let Ok(mut t) = rigid(self.display_matrix(i)) else {
                continue;
            };
            t.position = camera.transform_point2(t.position);
            let Ok(g) = f.collider.shape.gizmo(t, PPM * self.view.zoom) else {
                continue;
            };
            let color = if f.collider.disabled {
                [0.5, 0.5, 0.5, 1.]
            } else {
                g.stroke_rgba.map(|v| v as f32 / 255.)
            };
            for [a, b] in g.lines {
                if let Some([a, b]) = clip(a, b, min, max) {
                    line(a, b, g.stroke_width, color);
                }
            }
            if self.view.select && self.nodes.selected == Some(i) && !self.physics.running() {
                for p in g.handles.into_iter().filter(|p| inside(*p)) {
                    line(p, p, 9., [1., 0.55, 0.2, 1.]);
                }
            }
        }
    }
}

fn clip(a: Vec2, b: Vec2, min: Vec2, max: Vec2) -> Option<[Vec2; 2]> {
    let d = b - a;
    let (mut enter, mut exit) = (0f32, 1f32);
    for axis in 0..2 {
        if d[axis] == 0. {
            if !(min[axis]..=max[axis]).contains(&a[axis]) {
                return None;
            }
        } else {
            let l = (min[axis] - a[axis]) / d[axis];
            let h = (max[axis] - a[axis]) / d[axis];
            enter = enter.max(l.min(h));
            exit = exit.min(l.max(h));
        }
    }
    (enter <= exit).then_some([a + d * enter, a + d * exit])
}

fn vertex(
    shape: &Shape2D,
    pointer: Vec2,
    p: Vec2,
    tolerance: f32,
    remove: bool,
) -> Option<Shape2D> {
    use Shape2D::*;
    let mut next = shape.clone();
    match &mut next {
        ConvexPolygon(points) if remove => {
            let (i, _) = points
                .iter()
                .enumerate()
                .filter(|(_, v)| v.distance(p) <= tolerance)
                .min_by(|(_, a), (_, b)| a.distance(p).total_cmp(&b.distance(p)))?;
            points.remove(i);
        }
        ConvexPolygon(points) => points.push(p),
        ConcavePolygon(edges) if remove => {
            let v = *edges
                .iter()
                .flatten()
                .filter(|v| v.distance(p) <= tolerance)
                .min_by(|a, b| a.distance(p).total_cmp(&b.distance(p)))?;
            let adjacent: Vec<_> = edges
                .iter()
                .filter(|e| e.contains(&v))
                .map(|e| if e[0] == v { e[1] } else { e[0] })
                .collect();
            if adjacent.len() > 2 {
                return None;
            }
            edges.retain(|e| !e.contains(&v));
            if let [a, b] = adjacent[..] {
                edges.push([a, b]);
            }
        }
        ConcavePolygon(edges) => {
            let project = |point: Vec2, [a, b]: [Vec2; 2]| {
                let d = b - a;
                a + d * ((point - a).dot(d) / d.length_squared()).clamp(0., 1.)
            };
            let (i, &[a, b]) = edges.iter().enumerate().min_by(|(_, a), (_, b)| {
                pointer
                    .distance_squared(project(pointer, **a))
                    .total_cmp(&pointer.distance_squared(project(pointer, **b)))
            })?;
            let split = project(p, [a, b]);
            if pointer.distance(project(pointer, [a, b])) > tolerance
                || p.distance(split) > tolerance
                || split == a
                || split == b
            {
                return None;
            }
            edges[i] = [a, split];
            edges.insert(i + 1, [split, b]);
        }
        _ => return None,
    }
    let _ = next.builder().ok()?;
    Some(next)
}

impl Fixture {
    pub(super) fn new(shape: Shape2D) -> Self {
        Self {
            body: StaticBody2D,
            collider: CollisionShape2D::new(shape),
        }
    }
    #[cfg(test)]
    pub(super) fn shape(&self) -> &Shape2D {
        &self.collider.shape
    }
}

#[test]
fn insert_and_remove_vertices() {
    use Shape2D::*;
    let edge = ConcavePolygon(vec![[Vec2::NEG_X, Vec2::X]]);
    assert!(vertex(&edge, Vec2::ZERO, Vec2::Y, 0.1, false).is_none());
    for shape in [
        ConvexPolygon(vec![Vec2::NEG_X, Vec2::Y, Vec2::X]),
        ConcavePolygon(vec![[Vec2::NEG_X, Vec2::X]]),
    ] {
        assert!(
            vertex(&shape, Vec2::NEG_Y, Vec2::NEG_Y, 0.1, false).is_none()
                || matches!(shape, ConvexPolygon(_))
        );
        let more = vertex(&shape, Vec2::NEG_Y, Vec2::NEG_Y, 1.1, false).unwrap();
        let inserted = if matches!(shape, ConcavePolygon(_)) {
            Vec2::ZERO
        } else {
            Vec2::NEG_Y
        };
        assert_eq!(
            vertex(&more, inserted, inserted, 0.1, true),
            Some(shape.clone())
        );
        assert!(vertex(&shape, Vec2::X, Vec2::X, 0.1, true).is_none());
    }
}
