//! Bake scene navigation geometry in the background and publish the preview mesh.

use super::*;
use amper_edit::Value;
use amper_nav::{
    Area, Geometry, Link, Motion, NavigationAgent, NavigationRegion, SIZE, Settings, UNITS,
};
use amper_physics::scene::{Collider, PhysicsComponent, RigidBody, Shape};

#[derive(Edit)]
struct RegionFields {
    #[edit(range(0.05, 2))]
    cell_size: f32,
    #[edit(range(0.1, 8))]
    height: f32,
    #[edit(range(0, 1))]
    radius: f32,
    layers: u32,
    start: Vec3,
    goal: Vec3,
}
pub(in crate::editor) fn fields() -> amper_edit::Component {
    RegionFields {
        cell_size: 0.125,
        height: 1.,
        radius: 0.125,
        layers: 1,
        start: Vec3::new(-2., 0., 1.4),
        goal: Vec3::new(2., 0., 1.4),
    }
    .fields()
}
#[derive(Edit)]
struct AreaFields {
    layers: u32,
    travel: u32,
    enter: u32,
}
#[derive(Edit)]
struct LinkFields {
    id: u32,
    from: Vec3,
    to: Vec3,
    layers: u32,
    cost: u32,
    both: bool,
}
pub(in crate::editor) fn box_fields(size: Vec3) -> amper_edit::Component {
    Collider::new(Shape::Box((size * 0.5).to_array())).inspector()
}

fn box_bounds(fields: &amper_edit::Component) -> Result<Option<(Vec3, Vec3)>, String> {
    let collider = Collider::read(fields)?;
    if collider.trigger {
        return Ok(None);
    }
    let Shape::Box(extents) = collider.shape else {
        return Err("Use a box collider".into());
    };
    let half = Vec3::from(extents);
    let center = Vec3::from(collider.offset);
    if !half.is_finite()
        || !center.is_finite()
        || half.min_element() <= 0.
        || collider.rotation != [0.; 3]
    {
        return Err("Use a finite axis-aligned box".into());
    }
    Ok(Some((center - half, center + half)))
}

#[test]
fn navigation_uses_physics_boxes_and_skips_triggers() {
    assert_eq!(
        box_bounds(&box_fields(Vec3::ONE)).unwrap(),
        Some((Vec3::splat(-0.5), Vec3::splat(0.5)))
    );
    let mut c = Collider::new(Shape::Box([1.; 3]));
    c.offset = [1.; 3];
    assert_eq!(
        box_bounds(&c.fields()).unwrap(),
        Some((Vec3::ZERO, Vec3::splat(2.)))
    );
    c.trigger = true;
    assert_eq!(box_bounds(&c.inspector()).unwrap(), None);
}
pub(in crate::editor) fn register(editor: &mut Editor) {
    editor.register_component(
        "NavigationArea",
        AreaFields {
            layers: 1,
            travel: 1,
            enter: 0,
        }
        .fields(),
    );
    editor.register_component(
        "NavigationLink",
        LinkFields {
            id: 1,
            from: Vec3::ZERO,
            to: Vec3::X,
            layers: 1,
            cost: 1,
            both: true,
        }
        .fields(),
    );
    editor.register_component("NavigationAgent", Default::default());
}
fn unsigned(c: &amper_edit::Component, name: &str, default: u32) -> u32 {
    match c.get(name).map(|f| &f.value) {
        Some(Value::Number(x)) => *x as u32,
        _ => default,
    }
}
#[derive(Default)]
pub(in crate::editor) struct DebugMesh {
    pub owner: String,
    pub revision: (Option<u64>, u64, u64),
    pub edges: Vec<[Vec3; 2]>,
    pub path: Vec<Vec3>,
    pub route_error: Option<&'static str>,
    pub playing: bool,
    pub agents: Vec<NavigationAgent>,
    pub start: Option<amper_nav::Point>,
    pub region: Option<NavigationRegion>,
    pub cell: f32,
}
impl DebugMesh {
    pub(in crate::editor) fn advance(&mut self) {
        if !self.playing || self.agents.is_empty() {
            return;
        }
        if let Some(map) = &self.region {
            if matches!(self.agents[0].motion, Motion::Traverse { .. }) {
                self.agents[0].complete_link_checked(map);
            }
            amper_nav::navigate(map, &mut self.agents, 30);
        }
    }
    pub(super) fn reset(&mut self) {
        if self.playing
            && let Some(start) = self.start
        {
            let a = &mut self.agents[0];
            *a = NavigationAgent::new(start, a.goal, a.body.radius, a.body.speed, a.body.layers);
        }
        self.playing = false;
    }
    pub(super) fn marker(&self) -> Option<Vec3> {
        let a = self.agents.first()?;
        let [x, z] = a.body.position;
        Some(
            Vec3::new(
                x as f32 / UNITS as f32,
                a.floor as f32,
                z as f32 / UNITS as f32,
            ) * self.cell
                + Vec3::Y * 0.02,
        )
    }
}
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};
type Product = (DebugMesh, Option<(tempfile::NamedTempFile, PathBuf)>);
#[derive(Default)]
struct Progress {
    cancel: AtomicBool,
    percent: AtomicUsize,
}
impl Progress {
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Relaxed) {
            Err("Bake cancelled".into())
        } else {
            Ok(())
        }
    }
}
pub(in crate::editor) struct Bake {
    progress: Arc<Progress>,
    handle: Option<std::thread::JoinHandle<Result<Product, String>>>,
    pub owner: String,
    pub revision: (Option<u64>, u64, u64),
    pub file: PathBuf,
}
impl Drop for Bake {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Relaxed);
    }
}
impl Bake {
    /// Latest navigation bake progress estimate in percent. Use `poll` to detect completion.
    pub fn percent(&self) -> usize {
        self.progress.percent.load(Relaxed)
    }
    /// Take the finished mesh once and publish any pending export. Yields `None` while running
    /// or after collection.
    ///
    /// # Errors
    ///
    /// The completed result reports worker failure, bake errors or failure to persist the
    /// export.
    pub fn poll(&mut self) -> Option<Result<DebugMesh, String>> {
        if !self.handle.as_ref()?.is_finished() {
            return None;
        }
        Some(
            self.handle
                .take()?
                .join()
                .unwrap_or_else(|_| Err("Navigation worker failed".into()))
                .and_then(|(mut mesh, export)| {
                    if let Some((tmp, file)) = export {
                        tmp.persist(file)
                            .map_err(|e| format!("Navigation save failed: {e}"))?;
                    }
                    mesh.owner = self.owner.clone();
                    mesh.revision = self.revision;
                    Ok(mesh)
                }),
        )
    }
}
struct Source {
    id: String,
    entity: amper_edit::Entity,
    shape: Option<PickMesh>,
}
fn sources<'a>(
    scene: &dyn SceneAdapter,
    shape: impl std::ops::Fn(&str, &amper_edit::Entity) -> &'a PickMesh,
    ready: impl std::ops::Fn(&str) -> bool,
) -> Vec<Source> {
    scene
        .ids()
        .into_iter()
        .filter_map(|id| {
            let entity = scene.world_entity(&id)?;
            let shape = ready(&id).then(|| shape(&id, &entity).clone());
            Some(Source { id, entity, shape })
        })
        .collect()
}
pub(super) fn bake<'a>(
    scene: &dyn SceneAdapter,
    shape: impl std::ops::Fn(&str, &amper_edit::Entity) -> &'a PickMesh,
    owner: String,
    revision: (Option<u64>, u64, u64),
    export: bool,
    ready: impl std::ops::Fn(&str) -> bool,
) -> Bake {
    let sources = sources(scene, shape, ready);
    let file = scene.path().to_path_buf();
    let output = export.then(|| file.with_extension("nav.json"));
    let progress = Arc::new(Progress::default());
    let state = progress.clone();
    let selected = owner.clone();
    let handle = Some(std::thread::spawn(move || {
        let fields = &sources
            .iter()
            .find(|s| s.id == selected)
            .ok_or("Missing region")?
            .entity
            .components["NavigationRegion"];
        build(&sources, fields, output, &state)
    }));
    Bake {
        progress,
        handle,
        owner,
        revision,
        file,
    }
}
fn build(
    sources: &[Source],
    fields: &amper_edit::Component,
    export: Option<PathBuf>,
    progress: &Progress,
) -> Result<Product, String> {
    let value = |name: &str| fields.get(name).map(|f| &f.value);
    let number = |name: &str, default: f32| match value(name) {
        Some(Value::Number(x)) => *x as f32,
        _ => default,
    };
    let cell = number("cell_size", 0.125).clamp(0.05, 2.);
    let grid = |v: Vec3| (v / cell).round().as_ivec3().to_array();
    let height = (number("height", 1.) / cell).ceil().clamp(1., 160.) as i32;
    let radius = (number("radius", 0.) / cell).ceil().max(0.) as i32;
    if radius > SIZE {
        return Err("Increase cell size for this radius".into());
    }
    if cell * radius as f32 > 100. {
        return Err("Radius exceeds navigation bounds".into());
    }
    let mut region = NavigationRegion::new(Settings {
        height,
        radius,
        climb: 1.min(height - 1),
        ..Default::default()
    });
    let mut tiles = BTreeMap::<[i32; 2], Vec<(u64, Geometry)>>::new();
    let mut count = 0;
    let layers = unsigned(fields, "layers", 1);
    let mut owners = BTreeMap::new();
    let mut portals = Vec::new();
    let mut targets = vec![];
    for Source { id, entity: e, .. } in sources {
        if let Some(c) = e.components.get("NavigationRegion") {
            if ["cell_size", "height", "radius"]
                .iter()
                .any(|k| c.get(*k) != fields.get(*k))
            {
                return Err("Regions need matching cell size, height and radius".into());
            }
            owners.insert(id.as_str(), unsigned(c, "layers", 1));
        }
    }
    let ids: BTreeMap<_, _> = owners
        .keys()
        .enumerate()
        .map(|(i, &name)| (name, i as u64 + 1))
        .collect();
    let mut owned = BTreeSet::new();
    for Source {
        id,
        entity: e,
        shape,
    } in sources
    {
        progress.check()?;
        if e.components.contains_key("NavigationExclude") {
            continue;
        }
        if let Some(link) = e.components.get("NavigationLink") {
            portals.push(link.clone());
        }
        if e.components.contains_key("NavigationAgent") {
            if e.transform.translation.abs().max_element() > 1_000_000. {
                return Err("Agent outside navigation bounds".into());
            }
            targets.push(e.transform.translation);
        }
        if !matches!(
            e.components
                .get("RigidBody")
                .map(RigidBody::read)
                .transpose()?,
            None | Some(RigidBody::Static)
        ) || ["CharacterBody", "NavigationAgent"]
            .iter()
            .any(|key| e.components.contains_key(*key))
        {
            continue;
        }
        let mut owner = id.as_str();
        let (region_id, mask) = loop {
            if let Some(mask) = owners.get(owner) {
                break (ids[owner], *mask);
            }
            if let Some((parent, _)) = owner.rsplit_once('/') {
                owner = parent;
            } else {
                break if owners.len() == 1 {
                    (1, layers)
                } else {
                    (0, 0)
                };
            }
        };
        if mask == 0 {
            continue;
        }
        let mut area = Area {
            layers: mask,
            ..Default::default()
        };
        if let Some(c) = e.components.get("NavigationArea") {
            area.layers = unsigned(c, "layers", mask);
            area.travel = unsigned(c, "travel", 1).max(1);
            area.enter = unsigned(c, "enter", 0);
        }
        let xf = e.transform.affine();
        let mut colliders = e
            .components
            .iter()
            .filter(|(name, _)| name.as_str() == "Collider" || name.starts_with("Collider:"))
            .peekable();
        if colliders.peek().is_none() && !e.components.contains_key("Mesh") {
            continue;
        }
        if colliders.peek().is_none() && shape.is_none() {
            return Err(format!("Load mesh before baking: {id}"));
        }
        let mut insert = |t: [[i32; 3]; 3], geometry: Geometry| -> Result<(), String> {
            if t.iter().flatten().any(|v| v.unsigned_abs() > 1_000_000) {
                return Err("Geometry outside navigation bounds".into());
            }
            let range = |axis: usize, pad: i32| {
                let a = t.map(|p| p[axis]);
                let lo = *a.iter().min().unwrap();
                let hi = (*a.iter().max().unwrap() - 1).max(lo);
                (lo - pad).div_euclid(SIZE)..=(hi + pad).div_euclid(SIZE)
            };
            for x in range(0, radius) {
                for row in range(2, radius) {
                    if range(0, 0).contains(&x) && range(2, 0).contains(&row) {
                        owned.insert([x, row]);
                    }
                    progress.check()?;
                    count += 1;
                    if count > 2_000_000 || tiles.len() > 32768 {
                        return Err("Bake too large. Increase cell size".into());
                    }
                    tiles
                        .entry([x, row])
                        .or_default()
                        .push((region_id, geometry));
                }
            }
            Ok(())
        };
        if colliders.peek().is_some() {
            for (name, fields) in colliders {
                let Some((low, high)) =
                    box_bounds(fields).map_err(|e| format!("{id} {name}: {e}"))?
                else {
                    continue;
                };
                if e.transform.rotation != Quat::IDENTITY {
                    return Err(format!("Use an axis-aligned box on {id}"));
                }
                // Physics dimensions are in metres, independent of visual scale.
                let a = e.transform.translation + low;
                let b = e.transform.translation + high;
                let min = (a.min(b) / cell).floor().as_ivec3().to_array();
                let max = (a.max(b) / cell).ceil().as_ivec3().to_array();
                insert(
                    [min, max, min],
                    Geometry::Collider {
                        min,
                        max,
                        top: Some(area),
                    },
                )?;
            }
        } else {
            for tri in shape.as_ref().unwrap().triangles() {
                let mut t = tri.map(|v| grid(xf.transform_point3(v)));
                if e.transform.scale.element_product() < 0. {
                    t.swap(1, 2);
                }
                insert(t, Geometry::Triangle(t, area))?;
            }
        }
    }
    let total = tiles.len();
    for (i, (key, g)) in tiles.into_iter().enumerate() {
        progress.check()?;
        progress.percent.store(5 + i * 85 / total, Relaxed);
        if owned.contains(&key) {
            region.rebake_regions(key, &g)
        }
    }
    let world = |p: [i32; 3]| glam::IVec3::from(p).as_vec3() * cell + Vec3::Y * 0.02;
    let mut mesh = DebugMesh::default();
    progress.percent.store(90, Relaxed);
    for p in region.polygons() {
        progress.check()?;
        let corners = p.contour.map(world);
        for i in 0..4 {
            mesh.edges.push([corners[i], corners[(i + 1) % 4]])
        }
    }
    let center = |p| world(p) + Vec3::new(0.5, 0., 0.5) * cell;
    let mut ids = BTreeSet::new();
    for c in portals {
        progress.check()?;
        let id = u64::from(unsigned(&c, "id", 0));
        if !ids.insert(id) {
            return Err("Duplicate navigation link id".into());
        }
        let mask = unsigned(&c, "layers", 1);
        let project = |key: &str| {
            let Some(Value::Vec3(v)) = c.get(key).map(|f| &f.value) else {
                return None;
            };
            region
                .cells()
                .filter(|&p| region.area(p).is_some_and(|a| a.layers & mask != 0))
                .min_by_key(|&p| center(p).distance_squared((*v).into()).to_bits())
                .filter(|&p| center(p).distance((*v).into()) <= cell * 2.)
        };
        let Some((from, to)) = project("from").zip(project("to")) else {
            return Err(format!("Check endpoints of link {id}"));
        };
        mesh.edges.push([center(from), center(to)]);
        region.links.push(Link {
            from,
            to,
            id,
            layers: unsigned(&c, "layers", 1),
            cost: unsigned(&c, "cost", 1),
            both: matches!(c.get("both").map(|f| &f.value), Some(Value::Bool(true))),
        });
    }
    let nearest = |name: &str| {
        let Some(Value::Vec3(v)) = value(name) else {
            return None;
        };
        region
            .cells()
            .filter(|&p| region.area(p).is_some_and(|a| a.layers & layers != 0))
            .min_by_key(|&p| center(p).distance_squared((*v).into()).to_bits())
            .filter(|&p| center(p).distance((*v).into()) <= cell.max(0.5) * 2.)
    };
    if mesh.edges.is_empty() {
        return Err("No walkable surface. Check radius and geometry".into());
    }
    if let (Some(a), Some(b)) = (nearest("start"), nearest("goal"))
        && let Some(path) = region.path(a, b, layers)
    {
        mesh.cell = cell;
        mesh.start = Some(a);
        let speed = (UNITS as f32 / (60. * cell)).round().clamp(1., 16.) as i32;
        mesh.agents
            .push(NavigationAgent::new(a, b, radius * UNITS, speed, layers));
        for p in targets {
            if let Some(q) = region.nearest(grid(p), 2, layers) {
                let mut other = NavigationAgent::new(q, q, radius * UNITS, 1, layers);
                other.body.speed = 0;
                mesh.agents.push(other);
            }
        }
        mesh.path = path.points.into_iter().map(center).collect();
    }
    if mesh.path.is_empty() {
        mesh.route_error = Some(if nearest("start").is_none() {
            "Move Start onto a walkable layer."
        } else if nearest("goal").is_none() {
            "Move Goal onto a walkable layer."
        } else {
            "No connection. Check obstacles, layers and links."
        });
    }
    progress.check()?;
    progress.percent.store(95, Relaxed);
    let staged = if let Some(file) = export {
        let data = region
            .encode((cell * 1_000_000.).round() as u32)
            .map_err(|e| e.to_string())?;
        progress.check()?;
        let mut tmp =
            tempfile::NamedTempFile::new_in(file.parent().unwrap()).map_err(|e| e.to_string())?;
        std::io::Write::write_all(&mut tmp, &data).map_err(|e| e.to_string())?;
        Some((tmp, file))
    } else {
        None
    };
    mesh.region = Some(region);
    Ok((mesh, staged))
}

#[test]
fn navigation_export_requires_live_viewport_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("stage.nav.json");
    std::fs::write(&file, b"original").unwrap();
    let start = || {
        let mut entity = amper_edit::Entity::default();
        entity
            .components
            .insert("Collider".into(), box_fields(Vec3::new(6., 0.2, 5.)));
        entity
            .components
            .insert("NavigationRegion".into(), fields());
        let progress = Arc::new(Progress::default());
        let state = progress.clone();
        let out = file.clone();
        let handle = std::thread::spawn(move || {
            build(
                &[Source {
                    id: "stage".into(),
                    entity,
                    shape: None,
                }],
                &fields(),
                Some(out),
                &state,
            )
        });
        Bake {
            handle: Some(handle),
            progress,
            owner: "stage".into(),
            revision: (Some(1), 2, 3),
            file: file.clone(),
        }
    };
    let mut cancelled = start();
    let worker = cancelled.handle.take().unwrap();
    drop(cancelled);
    let wait_for_bake = |handle: &std::thread::JoinHandle<_>| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !handle.is_finished() {
            assert!(
                std::time::Instant::now() < deadline,
                "navigation bake timed out"
            );
            std::thread::yield_now();
        }
    };
    wait_for_bake(&worker);
    drop(worker.join().unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), b"original");
    let mut job = start();
    wait_for_bake(job.handle.as_ref().unwrap());
    assert!(job.percent() >= 90);
    assert_eq!(std::fs::read(&file).unwrap(), b"original");
    let mesh = job.poll().unwrap().unwrap();
    assert!(!mesh.path.is_empty());
    assert_eq!(mesh.revision, (Some(1), 2, 3));
    assert!(NavigationRegion::decode(&std::fs::read(&file).unwrap()).is_ok());
}

#[test]
fn round6_nav_sources_resolve_agent_and_geometry() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    scene
        .entities
        .entry("area".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    let row = scene.entities.entry("area/agent".into()).or_default();
    row.local = true;
    row.transform.translation.x = 2.;
    let mesh = PickMesh::new(vec![]);
    let rows = sources(
        &scene,
        |_, e| {
            assert_eq!(e.transform.translation.x, 12.);
            &mesh
        },
        |id| id == "area/agent",
    );
    assert_eq!(rows[1].entity.transform.translation.x, 12.);
}
