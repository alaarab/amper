//! Physics authoring and transient scene playback.
use super::*;
use amper_edit::{Entity, Transform};
use amper_physics::{
    World,
    rapier::prelude::{
        ColliderSet, DebugRenderBackend, DebugRenderObject, DebugRenderPipeline, Point,
        RigidBodySet,
    },
    scene::{self, Collider, Constraint, Joint, PhysicsComponent, RigidBody, Shape},
};
use std::collections::BTreeMap;

pub(super) fn step_attached(
    s: &dyn SceneAdapter,
    world: &mut World,
    ids: &scene::BodyMap,
    events: &mut Vec<amper_physics::rapier::prelude::CollisionEvent>,
) {
    // Carry the solver's displacement through the nearest simulated
    // ancestor. Sorted scene paths put parents before their children.
    let mut attachments = Vec::new();
    for (id, &h) in ids.iter() {
        let mut path = id.as_str();
        while s.inspect(path).is_some_and(|e| e.local) {
            let Some(p) = amper_edit::tree::parent(path, |key| s.inspect(key).is_some()) else {
                break;
            };
            if let Some(&parent) = ids.get(p) {
                attachments.push((h, parent, *world.bodies[parent].position()));
                break;
            }
            path = p;
        }
    }
    world.step(events);
    let mut moved = false;
    for (child, parent, previous) in attachments {
        let now = world.bodies[parent].position();
        if *now != previous {
            let pose = now * previous.inverse() * world.bodies[child].position();
            world.bodies[child].set_position(pose, true);
            moved = true;
        }
    }
    if moved {
        world.sync_queries();
    }
}

pub(super) fn register(editor: &mut Editor) {
    editor.register_component("RigidBody", RigidBody::Dynamic.fields());
    editor.register_component("Collider", Collider::new(Shape::Box([0.5; 3])).inspector());
    editor.register_component(
        "Joint",
        Joint {
            target: String::new(),
            local: [0.; 3],
            remote: [0.; 3],
            constraint: Constraint::Hinge([0., 1., 0.]),
        }
        .inspector(),
    );
}
pub(super) fn sample(scene: &mut JsonScene) {
    let e = scene.entities.get_mut("stage/block").unwrap();
    e.components
        .insert("RigidBody".into(), RigidBody::Dynamic.fields());
    e.components.insert(
        "Collider".into(),
        Collider::new(Shape::Box([0.65, 0.75, 0.65])).fields(),
    );
    e.transform.translation.y = 0.74;
    if e.components.contains_key("Mesh") {
        let mut c = Collider::new(Shape::Box([0.75, 0.95, 0.75]));
        c.offset = [0., 0.95, 0.];
        e.components.insert("Collider".into(), c.inspector());
    }
}
pub(super) fn sample_joint(scene: &mut JsonScene) {
    let floor = scene.entities.get_mut("stage").unwrap();
    floor
        .components
        .insert("RigidBody".into(), RigidBody::Static.fields());
    floor.components.insert(
        "Collider".into(),
        Collider::new(Shape::Box([2.5, 0.1, 1.5])).inspector(),
    );
    let e = scene.entities.get_mut("stage/block").unwrap();
    e.components.remove("Collider");
    e.components.insert(
        "Joint".into(),
        Joint {
            target: "stage".into(),
            local: [-0.9, 0.6, 0.],
            remote: [0.1, 0.1, 0.],
            constraint: Constraint::Hinge([0., 0., 1.]),
        }
        .inspector(),
    );
}
pub(super) fn generate<'a>(
    editor: &mut Editor,
    s: &mut dyn SceneAdapter,
    convex: bool,
    loaded: impl std::ops::Fn(&str) -> Option<&'a PickMesh>,
) -> Result<(), String> {
    let id = editor.selected.as_deref().ok_or("Select a mesh first")?;
    if !editor.viewport_editable(s, id) {
        return Err(format!("{id} is locked, hidden or protected"));
    }
    let mut e = s.read(id).ok_or("Missing entity")?;
    let scale = s.world_transform(id, &e).scale;
    let mesh = loaded(id).ok_or("Select a loaded mesh")?;
    let mut vertices = vec![];
    let mut ids = BTreeMap::new();
    let indices = mesh
        .triangles()
        .iter()
        .map(|tri| {
            tri.map(|p| {
                let v = (p * scale).to_array();
                *ids.entry(v.map(f32::to_bits)).or_insert_with(|| {
                    vertices.push(v);
                    (vertices.len() - 1) as u32
                })
            })
        })
        .collect();
    let shape = if convex {
        Shape::ConvexHull(vertices)
    } else {
        Shape::Trimesh { vertices, indices }
    };
    let _ = shape.builder()?;
    let body = e
        .components
        .entry("RigidBody".into())
        .or_insert_with(|| RigidBody::Static.fields());
    if !convex && !matches!(RigidBody::read(body)?, RigidBody::Static) {
        return Err("Trimesh needs a Static body".into());
    }
    let mut collider = e
        .components
        .get("Collider")
        .map(Collider::read)
        .transpose()?
        .unwrap_or_else(|| Collider::new(Shape::Sphere(1.)));
    collider.shape = shape;
    collider.offset = [0.; 3];
    collider.rotation = [0.; 3];
    e.components.insert("Collider".into(), collider.fields());
    editor
        .history
        .set(s, id, Some(e))
        .map_err(|e| e.to_string())
}

pub(super) struct Frame {
    pub vp: glam::Mat4,
    pub size: Vec2,
    pub area: Bounds,
    pub cursor: Option<Vec2>,
    pub held: bool,
    pub pressed: bool,
    pub simulate: bool,
    pub debug: bool,
    pub dt: f32,
    pub limit: usize,
}
impl Frame {
    fn project(&self, a: Vec3, b: Vec3) -> Option<(Vec2, Vec2)> {
        viewport::clip_edge(
            self.vp * a.extend(1.),
            self.vp * b.extend(1.),
            self.size,
            self.area,
        )
    }
    fn line(&self, editor: &mut Editor, a: Vec3, b: Vec3, color: [f32; 4]) {
        if editor.viewport_lines.len() < self.limit
            && let Some((x, y)) = self.project(a, b)
        {
            editor.viewport_lines.push((x, y, 2., color));
        }
    }
}
// Move and scale handles reach 96 px. Leave room for both hit targets.
fn handle_position(
    face: Vec2,
    pivot: Option<Vec2>,
    direction: Vec2,
    area: Bounds,
    occupied: &[Vec2],
) -> Option<Vec2> {
    let available = |p: Vec2| {
        p.x >= area.x + 6.
            && p.y >= area.y + 6.
            && p.x <= area.x + area.width - 6.
            && p.y <= area.y + area.height - 6.
            && pivot.is_none_or(|origin| p.distance(origin) >= 117.)
            && occupied.iter().all(|q| p.distance(*q) >= 22.)
    };
    if available(face) {
        return Some(face);
    }
    let origin = pivot.unwrap_or(face);
    let radial = (face - origin)
        .try_normalize()
        .unwrap_or(direction.normalize());
    // Look on both sides of the face for a free pick target, including at viewport edges.
    let radius = face.distance(origin).max(118.);
    for step in 0..=16 {
        for sign in [1., -1.] {
            let angle = sign * step as f32 * std::f32::consts::PI / 16.;
            let candidate = origin + Vec2::from_angle(angle).rotate(radial) * radius;
            if available(candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

struct Drag {
    id: String,
    key: String,
    axis: usize,
    start: Vec2,
    gradient: Vec2,
    original: Entity,
}
fn dimensions(shape: &mut Shape) -> &mut [f32] {
    match shape {
        Shape::Box(v) => v,
        Shape::Sphere(r) => std::slice::from_mut(r),
        _ => &mut [],
    }
}
fn dimension(shape: &mut Shape, i: usize) -> Option<&mut f32> {
    match shape {
        Shape::Cylinder {
            radius,
            half_height,
        }
        | Shape::Capsule {
            radius,
            half_height,
        } => match i {
            0 => Some(radius),
            1 => Some(half_height),
            _ => None,
        },
        _ => dimensions(shape).get_mut(i),
    }
}
impl Drag {
    fn sample(&self, p: Vec2) -> Result<Entity, String> {
        let mut e = self.original.clone();
        let mut c = Collider::read(&e.components[&self.key])?;
        let value = dimension(&mut c.shape, self.axis).ok_or("Shape changed")?;
        *value = (*value + (p - self.start).dot(self.gradient)).max(0.001);
        e.components.insert(self.key.clone(), c.inspector());
        Ok(e)
    }
}
#[derive(Default)]
struct Wire(Vec<(Vec3, Vec3)>);
impl DebugRenderBackend for Wire {
    fn draw_line(&mut self, _: DebugRenderObject, a: Point<f32>, b: Point<f32>, _: [f32; 4]) {
        if self.0.len() < 96000 {
            self.0
                .push((Vec3::new(a.x, a.y, a.z), Vec3::new(b.x, b.y, b.z)))
        }
    }
}
#[derive(Default)]
pub(super) struct Preview {
    sim: Option<(World, scene::BodyMap)>,
    time: f32,
    drag: Option<Drag>,
    revision: Option<u64>,
    pub(super) warning: Option<String>,
    wires: BTreeMap<(String, String), Wire>,
    pipeline: DebugRenderPipeline,
}
impl Preview {
    pub(super) fn resolved(&self, s: &dyn SceneAdapter, id: &str, e: &Entity) -> Transform {
        if self.sim.is_none() {
            return s.world_transform(id, e);
        }
        let t = amper_edit::tree::world(id, e, |p| {
            let parent = s.inspect(p)?;
            if self.sim.as_ref()?.1.contains_key(p) {
                Some((false, self.pose(p, s.world_transform(p, &parent))))
            } else {
                Some((parent.local, parent.transform))
            }
        });
        self.pose(id, t)
    }
    pub(super) fn pose(&self, id: &str, mut t: Transform) -> Transform {
        if let Some((w, ids)) = &self.sim
            && let Some(h) = ids.get(id)
        {
            let b = &w.bodies[*h];
            t.translation = Vec3::from_array((*b.translation()).into());
            let q = b.rotation();
            t.rotation = Quat::from_xyzw(q.i, q.j, q.k, q.w);
        }
        t
    }
    pub(super) fn update(
        &mut self,
        editor: &mut Editor,
        s: &mut dyn SceneAdapter,
        f: Frame,
    ) -> Result<(), String> {
        editor.viewport_pointer_captured = false;
        if self.revision != s.edit_revision() {
            self.warning = None;
        }
        if !f.simulate {
            self.sim = None;
            self.time = 0.;
        } else {
            if self.sim.is_none() {
                self.warning = None;
                let doc = s
                    .ids()
                    .into_iter()
                    .filter_map(|id| {
                        let mut e = s.world_entity(&id)?;
                        e.local = false;
                        Some((id, e))
                    })
                    .collect();
                self.sim = Some(scene::load(&doc)?);
            }
            self.time += f.dt;
            let mut events = vec![];
            for _ in 0..6 {
                if self.time < 1. / 60. {
                    break;
                }
                let (world, ids) = self.sim.as_mut().unwrap();
                step_attached(s, world, ids, &mut events);
                self.time -= 1. / 60.;
            }
        }
        if let Some(drag) = &self.drag {
            editor.viewport_pointer_captured = true;
            if !f.held
                || f.simulate
                || !editor.viewport_editable(s, &drag.id)
                || !editor.selected(&drag.id)
            {
                editor.history.end_drag();
                self.drag = None;
            } else if let Some(p) = f.cursor {
                editor
                    .history
                    .drag(s, &drag.id, drag.sample(p)?)
                    .map_err(|e| e.to_string())?;
            }
        }
        if !editor.active {
            return Ok(());
        }
        if self.revision.is_none() || self.revision != s.edit_revision() {
            self.wires.clear();
            self.revision = s.edit_revision();
        }
        let ids = if f.debug {
            let mut ids = s.ids();
            ids.sort_by_key(|id| !editor.selected(id));
            ids
        } else {
            editor.selection().cloned().collect()
        };
        let pivot = editor
            .transform_pivot(s)
            .and_then(|p| f.project(p, p))
            .map(|(p, _)| p);
        let mut occupied = Vec::new();
        for id in ids {
            if editor.viewport_lines.len() >= f.limit {
                self.warning.get_or_insert_with(|| {
                    "Physics line limit reached for this quality preset".into()
                });
                break;
            }
            if !editor.visible(&id) {
                continue;
            }
            let Some(e) = s.inspect(&id) else { continue };
            let mut t = self.resolved(s, &id, &e);
            t.scale = Vec3::ONE;
            let xf = t.affine();

            for (key, fields) in &e.components {
                macro_rules! valid {
                    ($result:expr) => {
                        match $result {
                            Ok(value) => value,
                            Err(error) => {
                                self.warning
                                    .get_or_insert_with(|| format!("{id} {key}: {error}"));
                                continue;
                            }
                        }
                    };
                }
                if key == "Joint" {
                    let j = valid!(Joint::read(fields));
                    let _ = valid!(j.build());
                    if j.target == id
                        || !s
                            .inspect(&j.target)
                            .is_some_and(|other| other.components.contains_key("RigidBody"))
                    {
                        self.warning.get_or_insert_with(|| {
                            format!("{id} Joint needs another RigidBody target")
                        });
                    }
                    let axis = match j.constraint {
                        Constraint::Slider(v) | Constraint::Hinge(v) => {
                            Vec3::from(v).normalize_or_zero()
                        }
                        _ => Vec3::ZERO,
                    };
                    let a = xf.transform_point3(j.local.into());
                    let mark = |ed: &mut Editor, p: Vec3, r: Quat| {
                        for v in [Vec3::X, Vec3::Y, Vec3::Z] {
                            f.line(ed, p - v * 0.07, p + v * 0.07, [1., 0.9, 0.3, 1.]);
                        }
                        if axis == Vec3::ZERO {
                            return;
                        }
                        f.line(
                            ed,
                            p - r * axis * 0.4,
                            p + r * axis * 0.4,
                            [1., 0.4, 0.8, 1.],
                        );
                    };
                    mark(editor, a, t.rotation);
                    if let Some(other) = s.inspect(&j.target) {
                        let remote = self.resolved(s, &j.target, &other);
                        let b = remote.translation + remote.rotation * Vec3::from(j.remote);
                        mark(editor, b, remote.rotation);
                        f.line(editor, a, b, [1., 0.9, 0.3, 1.]);
                    }
                }
                if key != "Collider" && !key.starts_with("Collider:") {
                    continue;
                }
                let mut c = None;
                let wire = match self.wires.entry((id.clone(), key.clone())) {
                    std::collections::btree_map::Entry::Occupied(v) => v.into_mut(),
                    std::collections::btree_map::Entry::Vacant(v) => {
                        let collider = valid!(Collider::read(fields));
                        if let Some(body) = e.components.get("RigidBody") {
                            let body = valid!(RigidBody::read(body));
                            valid!(collider.validate_body(body));
                        } else {
                            self.warning
                                .get_or_insert_with(|| format!("{id} needs a RigidBody"));
                        }
                        let mut set = ColliderSet::new();
                        set.insert(valid!(collider.builder()));
                        let mut wire = Wire::default();
                        self.pipeline
                            .render_colliders(&mut wire, &RigidBodySet::new(), &set);
                        c = Some(collider);
                        v.insert(wire)
                    }
                };
                for &(a, b) in &wire.0 {
                    if editor.viewport_lines.len() >= f.limit {
                        self.warning.get_or_insert_with(|| {
                            "Physics line limit reached for this quality preset".into()
                        });
                        break;
                    }
                    f.line(
                        editor,
                        xf.transform_point3(a),
                        xf.transform_point3(b),
                        [0.1, 1., 0.76, 1.],
                    );
                }
                if !editor.selected(&id)
                    || !editor.viewport_editable(s, &id)
                    || f.simulate
                    || wire.0.len() > 2000
                {
                    continue;
                }
                let mut c = match c {
                    Some(c) => c,
                    None => valid!(Collider::read(fields)),
                };
                let center = xf.transform_point3(c.offset.into());
                let r = t.rotation * Quat::from_scaled_axis(c.rotation.into());
                for (face, v) in [
                    Vec3::X,
                    Vec3::Y,
                    Vec3::Z,
                    Vec3::NEG_X,
                    Vec3::NEG_Y,
                    Vec3::NEG_Z,
                ]
                .into_iter()
                .enumerate()
                {
                    let axis = match c.shape {
                        Shape::Sphere(_) => 0,
                        Shape::Capsule { .. } | Shape::Cylinder { .. } if face % 3 == 2 => 0,
                        _ => face % 3,
                    };
                    let cap = match c.shape {
                        Shape::Capsule { radius, .. } if axis == 1 => radius,
                        _ => 0.,
                    };
                    let Some(length) = dimension(&mut c.shape, axis) else {
                        continue;
                    };
                    let point = center + r * v * (*length + cap);
                    let Some((p, _)) = f.project(point, point) else {
                        continue;
                    };
                    let Some((start, end)) = f.project(point, point + r * v * 0.01) else {
                        continue;
                    };
                    let delta = (end - start) * 100.;
                    if delta.length_squared() < 1. {
                        continue;
                    }
                    let face = p;
                    if editor.viewport_lines.len() + 3 > f.limit {
                        continue;
                    }
                    let Some(p) = handle_position(face, pivot, delta, f.area, &occupied) else {
                        continue;
                    };
                    occupied.push(p);
                    if p != face {
                        editor
                            .viewport_lines
                            .push((face, p, 1., [1., 0.76, 0.22, 0.75]));
                    }
                    let hover = f.cursor.is_some_and(|m| m.distance(p) < 10.);
                    for (width, color) in [
                        (12., [0.03, 0.08, 0.1, 1.]),
                        (8., if hover { [1.; 4] } else { [1., 0.76, 0.22, 1.] }),
                    ] {
                        let d = Vec2::X * 0.75;
                        editor.viewport_lines.push((p - d, p + d, width, color));
                    }
                    if hover && f.pressed && self.drag.is_none() {
                        editor.viewport_pointer_captured = true;
                        self.drag = Some(Drag {
                            id: id.clone(),
                            key: key.clone(),
                            axis,
                            start: f.cursor.unwrap(),
                            gradient: delta / delta.length_squared(),
                            original: e.clone().into_owned(),
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

// Give picking, inspector and transform overlays the same transient poses as
// the renderer. Reject writes so no edit can bake a falling pose into history.
pub(super) struct Playback<'a>(pub &'a Preview, pub &'a dyn SceneAdapter);
fn read_only() -> std::io::Result<()> {
    Err(std::io::Error::other("Reset simulation before editing"))
}
impl SceneAdapter for Playback<'_> {
    fn ids(&self) -> Vec<String> {
        self.1.ids()
    }
    fn read(&self, id: &str) -> Option<Entity> {
        let mut e = self.1.read(id)?;
        e.transform = self.0.resolved(self.1, id, &e);
        e.local = false;
        Some(e)
    }
    fn render(&self, id: &str) -> Option<amper_edit::RenderDescription> {
        self.1.render(id)
    }
    fn apply(&mut self, _: &str, _: Entity) -> std::io::Result<()> {
        read_only()
    }
    fn spawn(&mut self, _: &str, _: Entity) -> std::io::Result<()> {
        read_only()
    }
    fn remove(&mut self, _: &str) -> std::io::Result<()> {
        read_only()
    }
    fn path(&self) -> &Path {
        self.1.path()
    }
    fn encode(&self) -> std::io::Result<Vec<u8>> {
        self.1.encode()
    }
    fn save(&self) -> std::io::Result<Vec<u8>> {
        self.1.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Editor, JsonScene) {
        let mut editor = Editor::default();
        editor.active = true;
        editor.select_many(["stage/block".into()]);
        let mut scene = JsonScene::new(
            "test.json".into(),
            BTreeMap::from([("stage/block".into(), Entity::default())]),
        );
        sample(&mut scene);
        (editor, scene)
    }
    fn frame(simulate: bool) -> Frame {
        Frame {
            vp: glam::Mat4::IDENTITY,
            size: Vec2::splat(600.),
            area: Bounds {
                x: 0.,
                y: 0.,
                width: 600.,
                height: 600.,
            },
            cursor: None,
            held: false,
            pressed: false,
            simulate,
            debug: true,
            dt: 0.1,
            limit: 6000,
        }
    }
    #[test]
    fn local_body_simulation_uses_world_origin() {
        let (mut editor, mut scene) = fixture();
        let mut parent = Entity::default();
        parent.transform.translation.x = 10.;
        scene.entities.insert("stage".into(), parent);
        let id = "stage/block";
        scene.entities.get_mut(id).unwrap().local = true;
        let mut f = frame(true);
        f.dt = 0.;
        let mut preview = Preview::default();
        preview.update(&mut editor, &mut scene, f).unwrap();
        let t = scene.entities[id].transform;
        assert_eq!(preview.pose(id, t).translation.x, 10. + t.translation.x);
    }
    #[test]
    fn local_review_preview_fixed_child() {
        let (mut editor, mut scene) = fixture();
        let mut c = Entity {
            local: true,
            ..Default::default()
        };
        c.components
            .insert("RigidBody".into(), RigidBody::Static.fields());
        c.components.insert(
            "Collider".into(),
            Collider::new(Shape::Sphere(0.2)).fields(),
        );
        c.transform.translation.x = 2.;
        scene.entities.insert("stage/block/c".into(), c);
        let mut preview = Preview::default();
        preview
            .update(&mut editor, &mut scene, frame(true))
            .unwrap();
        let live = Playback(&preview, &scene);
        let parent = live.read("stage/block").unwrap();
        let child = live.read("stage/block/c").unwrap();
        assert!((parent.transform.translation.y - child.transform.translation.y).abs() < 1e-5);
    }
    #[test]
    fn simulation_never_changes_authored_data() {
        let (mut editor, mut scene) = fixture();
        let start = scene.encode().unwrap();
        let mut preview = Preview::default();
        preview
            .update(&mut editor, &mut scene, frame(true))
            .unwrap();
        let id = "stage/block";
        let t = scene.entities[id].transform;
        let mut live = Playback(&preview, &scene);
        let falling = live.read(id).unwrap();
        assert!(falling.transform.translation.y < t.translation.y);
        assert!(live.apply(id, falling).is_err());
        assert_eq!(live.encode().unwrap(), start);
        assert!(preview.pose(id, t).translation.y < t.translation.y);
        assert!(!editor.viewport_lines.is_empty());
        assert_eq!(start, scene.encode().unwrap());
        preview
            .update(&mut editor, &mut scene, frame(false))
            .unwrap();
        assert_eq!(preview.pose(id, t).translation, t.translation);
    }
    #[test]
    fn handles_clear_the_group_and_active_pivots() {
        let (mut editor, mut scene) = fixture();
        let mut other = Entity::default();
        other.transform.translation = Vec3::new(0.8, 0.74, 0.);
        scene.entities.insert("other".into(), other);
        editor.select_many(["stage/block".into(), "other".into()]);
        for active in [false, true] {
            editor.active_pivot = active;
            let f = frame(false);
            let world = editor.transform_pivot(&scene).unwrap();
            if !active {
                assert_eq!(world.x, 0.4);
            }
            let pivot = f.project(world, world).unwrap().0;
            editor.viewport_lines.clear();
            Preview::default()
                .update(&mut editor, &mut scene, f)
                .unwrap();
            let mut handles = 0;
            for (a, b, width, _) in &editor.viewport_lines {
                if *width == 12. {
                    handles += 1;
                    assert!(((*a + *b) * 0.5).distance(pivot) >= 117.);
                }
            }
            assert!(handles > 0);
        }
    }
    #[test]
    fn offset_faces_have_distinct_targets_even_at_an_edge() {
        let area = frame(false).area;
        for axis in [
            Vec2::X,
            Vec2::from_angle(0.45),
            Vec2::new(0.02, -1.).normalize(),
        ] {
            let pivot = Vec2::new(555., 120.);
            let first = handle_position(pivot + axis * 40., Some(pivot), axis, area, &[]).unwrap();
            let second =
                handle_position(pivot + axis * 15., Some(pivot), -axis, area, &[first]).unwrap();
            assert!(first.distance(second) > 20.);
            assert!(first.distance(pivot) > 116. && second.distance(pivot) > 116.);
            assert!(first.x < 595. && second.x < 595.);
        }
    }
    #[test]
    fn offset_handle_picks_outside_transform() {
        let (mut editor, mut scene) = fixture();
        scene
            .entities
            .get_mut("stage/block")
            .unwrap()
            .components
            .insert(
                "Collider".into(),
                Collider::new(Shape::Box([0.2; 3])).fields(),
            );
        let mut preview = Preview::default();
        for (x, hit) in [(360., false), (418., true)] {
            let mut f = frame(false);
            f.cursor = Some(Vec2::new(x, 78.));
            f.pressed = true;
            f.held = true;
            preview.update(&mut editor, &mut scene, f).unwrap();
            assert_eq!(preview.drag.is_some(), hit);
        }
        let drag = preview.drag.as_ref().unwrap();
        for (x, expected) in [(448., 0.3), (388., 0.1)] {
            let e = drag.sample(Vec2::new(x, 78.)).unwrap();
            let Shape::Box(size) = Collider::read(&e.components["Collider"]).unwrap().shape else {
                panic!()
            };
            assert!((size[0] - expected).abs() < 0.001);
        }
    }
    #[test]
    fn drag_is_one_undo() {
        let (mut editor, mut scene) = fixture();
        let mut preview = Preview::default();
        let before = scene.encode().unwrap();
        for (x, pressed, held) in [
            (495., true, true),
            (520., false, true),
            (540., false, true),
            (540., false, false),
        ] {
            let mut f = frame(false);
            f.cursor = Some(Vec2::new(x, 78.));
            f.pressed = pressed;
            f.held = held;
            preview.update(&mut editor, &mut scene, f).unwrap();
        }
        assert_ne!(before, scene.encode().unwrap());
        editor.history.undo(&mut scene).unwrap();
        assert_eq!(before, scene.encode().unwrap());
    }
    #[test]
    fn generated_mesh_uses_visual_scale() {
        let (mut editor, mut scene) = fixture();
        let id = "stage/block";
        scene
            .entities
            .entry("stage".into())
            .or_default()
            .transform
            .scale = Vec3::splat(2.);
        let e = scene.entities.get_mut(id).unwrap();
        e.local = true;
        e.components.clear();
        e.transform.scale = Vec3::ONE;
        let mesh = PickMesh::new(vec![
            [Vec3::ZERO, Vec3::X, Vec3::Y],
            [Vec3::ZERO, Vec3::Y, Vec3::Z],
        ]);
        for convex in [true, false] {
            generate(&mut editor, &mut scene, convex, |_| Some(&mesh)).unwrap();
            let (w, _) = scene::load(&scene.entities).unwrap();
            let (_, c) = w.colliders.iter().next().unwrap();
            assert_eq!(c.compute_aabb().maxs.x, 2.);
            editor.history.undo(&mut scene).unwrap();
            assert!(scene.entities[id].components.is_empty());
        }
    }

    #[test]
    fn protected_edit_and_invalid_sibling() {
        let (mut editor, mut scene) = fixture();
        editor.locked.insert("stage".into());
        let before = scene.encode().unwrap();
        let mut preview = Preview::default();
        let mut f = frame(false);
        f.pressed = true;
        f.cursor = Some(Vec2::new(495., 78.));
        preview.update(&mut editor, &mut scene, f).unwrap();
        assert!(preview.drag.is_none());
        let err = generate(&mut editor, &mut scene, true, |_| None).unwrap_err();
        assert!(err.contains("locked"));
        assert_eq!(before, scene.encode().unwrap());
        let mut broken = scene.entities["stage/block"].clone();
        broken.components.insert(
            "Collider".into(),
            Collider::new(Shape::Sphere(-1.)).fields(),
        );
        scene.spawn("bad", broken).unwrap();
        editor.viewport_lines.clear();
        preview
            .update(&mut editor, &mut scene, frame(false))
            .unwrap();
        assert!(!editor.viewport_lines.is_empty());
        assert!(preview.warning.as_deref().unwrap().contains("bad Collider"));
    }
}

#[test]
fn local_shared_step_carries_fixed_and_dynamic_children() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    for (id, body, x) in [
        ("p", RigidBody::Dynamic, 0.),
        ("p/c", RigidBody::Dynamic, 3.),
        ("p/f", RigidBody::Static, 6.),
    ] {
        let row = scene.entities.entry(id.into()).or_default();
        row.local = id != "p";
        row.transform.translation.x = x;
        row.components.insert("RigidBody".into(), body.fields());
        row.components.insert(
            "Collider".into(),
            Collider::new(Shape::Sphere(0.2)).fields(),
        );
    }
    let (mut world, ids) = scene::load(&scene.entities).unwrap();
    world.bodies[ids["p"]].set_linvel([6., 0., 0.].into(), true);
    step_attached(&scene, &mut world, &ids, &mut vec![]);
    let dx = world.bodies[ids["p"]].translation().x;
    assert!(dx > 0.);
    for (id, x) in [("p/c", 3.), ("p/f", 6.)] {
        assert!((world.bodies[ids[id]].translation().x - x - dx).abs() < 1e-5);
    }
}
