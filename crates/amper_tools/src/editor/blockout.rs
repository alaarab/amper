//! Dedicated blockout resource workspace, shared between desktop and capture.
use super::*;
use amper_blockout::*;
use amper_client::{
    headless::{Gpu, Headless, HeadlessConfig},
    render::{Preset, StaticWorldDesc, StaticWorldId},
    ui::DevOverlay,
};
use glam::{Affine3A, Mat3};
use serde::Serialize;
use std::{collections::BTreeMap, path::PathBuf};
const CYAN: [f32; 4] = [0.24, 0.86, 0.99, 1.];
const WHITE: [f32; 4] = [0.86, 0.9, 0.96, 1.];
const GOLD: [f32; 4] = [1., 0.64, 0.24, 1.];
struct Workspace {
    file: PathBuf,
    source: OutputFile,
    mesh_file: OutputFile,
    collision_file: OutputFile,
    doc: Blockout,
    undo: Vec<Blockout>,
    redo: Vec<Blockout>,
    pointer: ActionId,
    overlay: DevOverlay,
    tab: usize,
    floor: i32,
    face: u8,
    turn: u8,
    item: usize,
    tool: usize,
    last_cell: Option<Cell>,
    start: Option<Cell>,
    drag: Option<(usize, usize, Vec2, Vec2, bool)>,
    axis_drag: Option<(usize, Vec2, Vec3, Vec2)>,
    group: Vec<usize>,
    point: usize,
    playing: bool,
    distance: f32,
    zoom: f32,
    pan: Vec3,
    cached: BakedPath,
    vertical: bool,
    yaw: f32,
    dirty: bool,
    confirm_close: bool,
    status: String,
    mesh: Mesh,
    chunks: BTreeMap<Cell, Mesh>,
    uploaded: BTreeMap<String, Vec<(ModelId, u32)>>,
    original: MeshLibrary,
    world: Option<StaticWorldId>,
    rebuild: bool,
    recorded: bool,
    road: Mesh,
    selected: usize,
}
pub(super) fn run(file: &Path, capture: Option<(&str, &Path)>) -> Result<(), Error> {
    let file = file.to_owned();
    let source = OutputFile::open(file.clone())?;
    let mesh_file = OutputFile::open(file.with_extension("mesh.json"))?;
    let collision_file = OutputFile::open(file.with_extension("collision.json"))?;
    let doc = if let Some(bytes) = &source.expected {
        serde_json::from_slice(bytes)?
    } else {
        Blockout::default()
    };
    if doc.library.0.values().any(|m| !m.valid()) {
        return Err("Invalid mesh library indices or surfaces".into());
    }
    let init = move |cx: &mut InitCx<'_>| -> Result<Workspace, Error> {
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../../../amper_client/examples/assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        cx.input.load_actions(&DataPath::from_bytes("actions.json",br#"{"contexts":{"menu":{"actions":{"pick":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#.as_slice(),0))?;
        cx.render.preset = match std::env::var("AMPER_EDITOR_PRESET").as_deref() {
            Ok("low") => Preset::Mobile,
            Ok("high") => Preset::High,
            _ => Preset::Medium,
        };
        cx.render.set_clear_color([0.035, 0.05, 0.08, 1.]);
        let vertices = [Vec3::ZERO, Vec3::Z, Vec3::X].map(|v| primitives::vertex(v, Vec3::Y));
        cx.render.register_model(
            ModelId(3),
            primitives::model(vertices.to_vec(), vec![0, 1, 2]),
        );
        surface(cx, ModelId(3));
        let mut w = Workspace {
            source,
            mesh_file,
            collision_file,
            file,
            doc,
            undo: vec![],
            redo: vec![],
            pointer: cx.input.action("pick"),
            overlay: DevOverlay::default(),
            tab: 0,
            floor: 0,
            face: 0,
            turn: 0,
            item: 0,
            tool: 0,
            last_cell: None,
            start: None,
            drag: None,
            axis_drag: None,
            group: vec![],
            point: 0,
            playing: false,
            distance: 0.,
            zoom: 1.,
            pan: Vec3::ZERO,
            cached: BakedPath::default(),
            vertical: false,
            yaw: 0.45,
            dirty: false,
            confirm_close: false,
            status: "Ready".into(),
            mesh: Mesh::default(),
            chunks: BTreeMap::new(),
            original: MeshLibrary::default(),
            world: None,
            rebuild: true,
            recorded: false,
            uploaded: BTreeMap::new(),
            road: Mesh::default(),
            selected: 0,
        };
        w.refresh();
        // Upload the source tiles once. Repainting a cell changes only instances.
        w.original = w.doc.library.clone();
        let mut id = 4;
        for (key, mesh) in &w.original.0 {
            let mut batches = BTreeMap::<u32, Vec<[u32; 3]>>::new();
            for (&tri, &mat) in mesh.triangles.iter().zip(&mesh.materials) {
                batches.entry(mat).or_default().push(tri);
            }
            for (mat, triangles) in batches {
                for batch in triangles.chunks(21845) {
                    let mut vertices = Vec::with_capacity(batch.len() * 3);
                    for tri in batch {
                        let [a, b, c] = tri.map(|i| mesh.vertices[i as usize]);
                        if let Some(n) = (b - a).cross(c - a).try_normalize() {
                            vertices.extend([a, b, c].map(|v| primitives::vertex(v, n)));
                        }
                    }
                    if vertices.is_empty() {
                        continue;
                    }
                    let model = ModelId(id);
                    id += 1;
                    let indices = (0..vertices.len() as u16).collect();
                    cx.render
                        .register_model(model, primitives::model(vertices, indices));
                    surface(cx, model);
                    w.uploaded
                        .entry(key.clone())
                        .or_default()
                        .push((model, mat));
                }
            }
        }
        Ok(w)
    };
    if let Some((shot, out)) = capture {
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu: Gpu::Any,
                ..Default::default()
            },
            init,
        )?;
        host.game().tab = match shot {
            "grid" => 1,
            "path" => 2,
            "csg" => 0,
            _ => return Err("Choose csg, grid or path".into()),
        };
        host.step(5);
        host.wait_gpu()?;
        let start = std::time::Instant::now();
        host.step(8);
        host.wait_gpu()?;
        eprintln!(
            "{:.2} ms/frame, GPU bytes {:?}",
            start.elapsed().as_secs_f64() * 125.,
            host.gpu_memory(0).map(|m| m.allocated_bytes)
        );
        host.try_screenshot()?.save_png(out)?;
    } else {
        app::run(
            AppConfig {
                title: "Amper Editor | Blockout",
                settings_key: "amper-blockout",
                ..Default::default()
            },
            init,
        );
    }
    Ok(())
}
struct OutputFile {
    path: PathBuf,
    expected: Option<Vec<u8>>,
}
impl OutputFile {
    fn open(path: PathBuf) -> std::io::Result<Self> {
        let expected = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        Ok(Self { path, expected })
    }
    fn save(&mut self, data: &impl Serialize) -> Result<(), Error> {
        use std::io::Write;
        let bytes = serde_json::to_vec_pretty(data)?;
        if let Some(old) = &self.expected {
            amper_edit::save_if_unchanged(&self.path, old, &bytes)?;
        } else {
            let mut temp =
                tempfile::NamedTempFile::new_in(self.path.parent().unwrap_or(Path::new(".")))?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&self.path)?;
        }
        self.expected = Some(bytes);
        Ok(())
    }
}
#[test]
fn external_writes_are_preserved() -> Result<(), Error> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("level.json");
    let mut a = OutputFile::open(path.clone())?;
    let mut b = OutputFile::open(path.clone())?;
    a.save(&1)?;
    assert!(b.save(&2).is_err());
    a.save(&3)?;
    std::fs::write(&path, "4")?;
    assert!(a.save(&5).is_err());
    assert_eq!(std::fs::read_to_string(path)?, "4");
    Ok(())
}
impl Workspace {
    fn checkpoint(&mut self) {
        if self.undo.len() >= 64 {
            self.undo.remove(0);
        }
        self.dirty = true;
        self.confirm_close = false;
        self.undo.push(self.doc.clone());
        self.redo.clear();
        self.status = "Unsaved changes".into();
    }
    fn refresh(&mut self) {
        self.rebuild = true;
        self.mesh = self.doc.root.bake();
        self.rebuild = true;
        self.chunks = self.doc.grid.chunks(&self.doc.library, None);
        self.sweep();
    }
    fn sweep(&mut self) {
        self.cached = self.doc.route().bake(32);
        self.distance = self.doc.follower.distance;
        self.rebuild = true;
        self.road = self.doc.sweep();
    }
    fn panel(&mut self, x: f32, h: f32, cursor: Option<Vec2>, press: bool) {
        let p = Vec2::new(x, 0.);
        let f = &mut self.overlay;
        f.panels.push(Rect::new(p, Vec2::new(316., h)));
        f.labels
            .push((p + Vec2::new(18., 22.), "BLOCKOUT   /   3D".into(), CYAN));
        let spacing = ((h - 158.) / 19.).clamp(30., 36.);
        let mut button =
            |i: usize, row: usize, col: usize, count: usize, label: &str, active: bool| {
                let w = 280. / count as f32;
                let at = p + Vec2::new(18. + w * col as f32, 54. + row as f32 * spacing);
                let hover = cursor.is_some_and(|c| {
                    (c - at).cmpge(Vec2::ZERO).all() && (c - at).cmplt(Vec2::new(w - 4., 30.)).all()
                });
                f.lines.push((
                    at + Vec2::new(14., 15.),
                    at + Vec2::new(w - 18., 15.),
                    28.,
                    if active {
                        [0.04, 0.34, 0.46, 1.]
                    } else if hover {
                        [0.22, 0.32, 0.42, 1.]
                    } else {
                        [0.11, 0.16, 0.23, 1.]
                    },
                ));
                f.labels.push((
                    at + Vec2::new(10., 6.),
                    label.into(),
                    if active { CYAN } else { WHITE },
                ));
                (press && hover).then_some(i)
            };
        let mut action = None;
        macro_rules! row {
            ($r:expr,$id:expr,$labels:expr,$active:expr) => {{
                let labels = $labels;
                for (i, label) in labels.iter().enumerate() {
                    action = action.or(button($id + i, $r, i, labels.len(), label, i == $active));
                }
            }};
        }
        row!(0, 0, ["Solids", "GridMap", "Path"], self.tab);
        row!(1, 3, ["Undo", "Redo", "Save"], 99);
        match self.tab {
            0 => {
                row!(
                    3,
                    6,
                    ["Root", &format!("Child {}", self.selected.max(1)), "Next"],
                    self.selected.min(1)
                );
                row!(
                    4,
                    9,
                    ["Union", "Subtract", "Intersect"],
                    self.selected
                        .checked_sub(1)
                        .and_then(|i| group_ref(&self.doc.root, &self.group).children.get(i))
                        .map_or(99, |v| v.0 as usize)
                );
                row!(6, 12, ["+ Box", "+ Sphere", "+ Torus"], 99);
                row!(7, 15, ["+ Cylinder", "+ Prism", "+ Mesh"], 99);
                row!(9, 18, ["X -", "X +", "Y -", "Y +"], 99);
                row!(10, 22, ["Z -", "Z +", "Tint"], 99);
                row!(11, 25, ["Remove", "Bake to mesh"], 99);
                row!(12, 48, ["Rotate Y", "Add to palette"], 99);
                row!(13, 55, ["Enter", "Parent", "Earlier", "Later"], 99);
                row!(14, 59, ["Size X -", "X +", "Y -", "Y +"], 99);
                row!(15, 63, ["Z -", "Z +", "Collision"], 99);
            }
            1 => {
                row!(3, 27, ["Down", &format!("Floor {}", self.floor), "Up"], 1);
                row!(4, 30, ["Paint", "Fill", "Erase"], self.tool);
                row!(
                    5,
                    33,
                    [&format!("Rotate   {} deg", u16::from(self.turn) * 90)],
                    99
                );
                row!(16, 52, ["Import library GLB"], 99);
                row!(
                    6,
                    78,
                    [&format!(
                        "Plane   {}    /    Change axis",
                        ["+Y", "+Z", "+X", "-Y", "-Z", "-X"][self.face as usize]
                    )],
                    99
                );
                if self.doc.library.0.len() > 8 {
                    row!(15, 50, ["Previous", "Next"], 99);
                }
                for (i, name) in self
                    .doc
                    .library
                    .0
                    .keys()
                    .skip(self.item / 8 * 8)
                    .take(8)
                    .enumerate()
                {
                    row!(
                        7 + i,
                        40 + i,
                        [name],
                        if self.item % 8 == i { 0 } else { 99 }
                    )
                }
            }
            _ => {
                row!(3, 34, ["Insert point", "Delete point"], 99);
                row!(4, 36, ["Sweep profile"], if self.doc.road { 0 } else { 99 });
                row!(5, 37, ["Road", "Pipe"], usize::from(self.doc.pipe));
                row!(
                    6,
                    53,
                    ["Drag XZ", "Drag height"],
                    usize::from(self.vertical)
                );
                row!(
                    9,
                    66,
                    ["Close", "Loop", if self.playing { "Pause" } else { "Play" }],
                    if self.doc.closed { 0 } else { 99 }
                );
                row!(10, 69, ["Back 1 m", "Ahead 1 m"], 99);
                row!(12, 79, ["Reset selected handles"], 99);
            }
        }
        row!(17, 71, ["Zoom +", "Zoom -", "Home"], 99);
        row!(18, 74, ["Left", "Right", "Near", "Far"], 99);
        if self.tab == 0 {
            f.labels.push((
                p + Vec2::new(18., 60. + 5. * spacing),
                {
                    let mut name = String::from("Root");
                    let mut node = &self.doc.root;
                    for i in self
                        .group
                        .iter()
                        .copied()
                        .chain(self.selected.checked_sub(1))
                    {
                        name.push_str(&format!(" / {}", i + 1));
                        node = &node.children[i].1;
                    }
                    let kind = match node.shape {
                        Shape::Box(_) => "Box",
                        Shape::Sphere(_) => "Sphere",
                        Shape::Cylinder { .. } => "Cylinder",
                        Shape::Torus { .. } => "Torus",
                        Shape::Mesh(_) => "Mesh",
                        Shape::Polygon { .. } => "Prism",
                        Shape::Sweep { .. } => "Sweep",
                    };
                    f.fitted_values.push((
                        p + Vec2::new(18., 60. + 8. * spacing),
                        format!(
                            "XYZ    {:.2}    {:.2}    {:.2}",
                            node.position.x, node.position.y, node.position.z
                        ),
                        WHITE,
                        270.,
                    ));
                    format!("{name}   /   {kind}")
                },
                WHITE,
            ));
        }
        if self.tab == 2 {
            f.labels.push((
                p + Vec2::new(18., 60. + 11. * spacing),
                format!(
                    "Follower  {:.2} m   {}",
                    self.distance,
                    if self.doc.follower.looping {
                        "Loop"
                    } else {
                        "Clamp"
                    }
                ),
                WHITE,
            ));
        }
        f.labels.push((
            p + Vec2::new(18., 60. + 2. * spacing),
            match self.tab {
                0 => "CONSTRUCTIVE SOLIDS",
                1 => "FLOOR AND BRUSH",
                _ => "BEZIER CURVE",
            }
            .into(),
            GOLD,
        ));
        if self.tab == 2 {
            f.labels.push((
                p + Vec2::new(18., 60. + 7. * spacing),
                format!(
                    "{:.2} m    /    {} points",
                    self.cached.length(),
                    self.doc.path.curve.0.len()
                ),
                WHITE,
            ));
        }
        f.labels
            .push((p + Vec2::new(18., h - 68.), "Wheel to orbit".into(), WHITE));
        f.labels
            .push((p + Vec2::new(18., h - 40.), self.status.clone(), CYAN));
        if let Some(id) = action {
            self.action(id)
        }
    }
    fn action(&mut self, id: usize) {
        match id {
            0..=2 => self.tab = id,
            3 | 4 => {
                let (from, to) = if id == 3 {
                    (&mut self.undo, &mut self.redo)
                } else {
                    (&mut self.redo, &mut self.undo)
                };
                if let Some(old) = from.pop() {
                    to.push(std::mem::replace(&mut self.doc, old));
                    self.dirty = true;
                    self.confirm_close = false;
                    self.selected = 0;
                    self.group.clear();
                    self.point = 0;
                    self.item = self.item.min(self.doc.library.0.len().saturating_sub(1));
                    self.refresh();
                    self.status = "Unsaved changes".into()
                }
            }
            5 | 26 => {
                let result = if id == 5 {
                    self.source.save(&self.doc)
                } else {
                    self.mesh_file.save(&self.mesh)
                };
                if result.is_ok() && id == 5 {
                    self.dirty = false;
                    self.confirm_close = false;
                }
                self.status = match result {
                    Ok(()) => if id == 5 { "Saved" } else { "Mesh exported" }.into(),
                    Err(e) => {
                        eprintln!("{e}");
                        "Save failed. Check disk and reopen.".into()
                    }
                };
            }
            6 => self.selected = 0,
            7 | 8 => {
                if !group_mut(&mut self.doc.root, &self.group)
                    .children
                    .is_empty()
                {
                    self.selected = if id == 7 {
                        self.selected.max(1)
                    } else {
                        self.selected % group_mut(&mut self.doc.root, &self.group).children.len()
                            + 1
                    }
                }
            }
            9..=11 if self.selected > 0 => {
                self.checkpoint();
                group_mut(&mut self.doc.root, &self.group).children[self.selected - 1].0 =
                    [Operation::Union, Operation::Subtract, Operation::Intersect][id - 9];
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            12..=17 => {
                let shape = match id {
                    12 => Shape::Box(Vec3::ONE),
                    13 => Shape::Sphere(0.8),
                    14 => Shape::Torus {
                        major: 0.7,
                        minor: 0.2,
                    },
                    15 => Shape::Cylinder {
                        radius: 0.5,
                        height: 2.,
                    },
                    16 => Shape::Polygon {
                        profile: vec![-Vec2::ONE, Vec2::X, Vec2::Y],
                        depth: 1.,
                    },
                    _ => {
                        let Some(m) = self.doc.library.0.values().nth(self.item) else {
                            return;
                        };
                        Shape::Mesh(m.clone())
                    }
                };
                self.checkpoint();
                let mut child = Solid::new(shape);
                child.position.z = 1.;
                child.material = if matches!(child.shape, Shape::Mesh(_)) {
                    0
                } else {
                    2
                };
                group_mut(&mut self.doc.root, &self.group)
                    .children
                    .push((Operation::Union, child));
                self.selected = group_mut(&mut self.doc.root, &self.group).children.len();
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            18..=24 => {
                self.checkpoint();
                let node = if self.selected == 0 {
                    group_mut(&mut self.doc.root, &self.group)
                } else {
                    &mut group_mut(&mut self.doc.root, &self.group).children[self.selected - 1].1
                };
                if id == 24 {
                    node.material = (node.material + 1) % 4
                } else {
                    node.position[(id - 18) / 2] += if id.is_multiple_of(2) { -0.25 } else { 0.25 }
                }
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            25 if self.selected > 0 => {
                self.checkpoint();
                group_mut(&mut self.doc.root, &self.group)
                    .children
                    .remove(self.selected - 1);
                self.selected = 0;
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            27 => self.floor -= 1,
            29 => self.floor += 1,
            30..=32 => self.tool = id - 30,
            33 => self.turn = (self.turn + 1) % 4,
            78 => self.face = (self.face + 1) % 6,
            34..=36 => {
                self.checkpoint();
                let points = &mut self.doc.path.curve.0;
                match id {
                    34 => {
                        let index = (self.point + 1).min(points.len());
                        let position = if index == 0 {
                            Vec3::ZERO
                        } else if index == points.len() {
                            points[index - 1].position + Vec3::X * 2.
                        } else {
                            points[index - 1].position.lerp(points[index].position, 0.5)
                        };
                        points.insert(
                            index,
                            Point {
                                position,
                                incoming: -Vec3::X * 0.5,
                                outgoing: Vec3::X * 0.5,
                            },
                        );
                        self.point = index
                    }
                    35 if !points.is_empty() => {
                        points.remove(self.point);
                        self.point = self.point.saturating_sub(1);
                    }
                    35 => {}
                    _ => self.doc.road = !self.doc.road,
                }
                self.sweep()
            }
            37 | 38 => {
                self.checkpoint();
                self.doc.pipe = id == 38;
                self.doc.road = true;
                self.sweep()
            }
            55 if self.selected > 0 => {
                self.group.push(self.selected - 1);
                self.selected = 0
            }
            56 => {
                if let Some(idx) = self.group.pop() {
                    self.selected = idx + 1
                }
            }
            57 | 58 if self.selected > 0 => {
                self.checkpoint();
                let children = &mut group_mut(&mut self.doc.root, &self.group).children;
                let i = self.selected - 1;
                let j = if id == 57 {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(children.len() - 1)
                };
                children.swap(i, j);
                self.selected = j + 1;
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            59..=64 => {
                self.checkpoint();
                let group = group_mut(&mut self.doc.root, &self.group);
                let node = if self.selected == 0 {
                    group
                } else {
                    &mut group.children[self.selected - 1].1
                };
                resize(
                    &mut node.shape,
                    (id - 59) / 2,
                    if id % 2 == 1 { 0.8 } else { 1.25 },
                );
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            65 => {
                let world = self.doc.collisions();
                self.status = match self.collision_file.save(&world) {
                    Ok(()) => format!("{} static colliders saved", world.0.len()),
                    Err(e) => {
                        eprintln!("{e}");
                        "Export failed. Check disk and reopen.".into()
                    }
                }
            }
            66 | 67 | 69 | 70 => {
                self.checkpoint();
                match id {
                    66 => self.doc.closed = !self.doc.closed,
                    67 => self.doc.follower.looping = !self.doc.follower.looping,
                    _ => {
                        self.doc.follower.distance = (self.doc.follower.distance
                            + if id == 69 { -1. } else { 1. })
                        .clamp(0., self.cached.length())
                    }
                }
                self.distance = self.doc.follower.distance;
                self.sweep()
            }
            68 => {
                self.playing = !self.playing;
                if self.playing && self.distance >= self.cached.length() {
                    self.distance = 0.
                }
            }
            79 if self.point < self.doc.path.curve.0.len() => {
                self.checkpoint();
                let pts = &mut self.doc.path.curve.0;
                let i = self.point;
                let axis = (pts[(i + 1).min(pts.len() - 1)].position
                    - pts[i.saturating_sub(1)].position)
                    .try_normalize()
                    .unwrap_or(Vec3::X);
                pts[i].incoming = -axis * 0.5;
                pts[i].outgoing = axis * 0.5;
                self.sweep();
            }
            71 => self.zoom = (self.zoom * 0.8).max(0.05),
            72 => self.zoom = (self.zoom * 1.25).min(5.),
            73 => {
                self.zoom = 1.;
                self.pan = Vec3::ZERO;
                self.yaw = 0.45;
                self.floor = 0
            }
            74..=77 => {
                self.pan += Quat::from_rotation_y(self.yaw)
                    * [Vec3::NEG_X, Vec3::X, Vec3::Z, Vec3::NEG_Z][id - 74]
                    * self.zoom
            }
            53 | 54 => self.vertical = id == 54,
            52 => match library(&self.file.with_extension("glb")) {
                Ok(lib) => {
                    self.checkpoint();
                    self.doc.library.0.extend(lib.0);
                    self.item = 0;
                    self.refresh();
                }
                Err(err) => {
                    eprintln!("{err}");
                    self.status = "Check sibling GLB and mesh names".into()
                }
            },
            50 => self.item = self.item.saturating_sub(8),
            51 => {
                self.item =
                    ((self.item / 8 + 1) * 8).min(self.doc.library.0.len().saturating_sub(1))
            }
            40..=47 => self.item = self.item / 8 * 8 + id - 40,
            48 => {
                self.checkpoint();
                let node = if self.selected == 0 {
                    group_mut(&mut self.doc.root, &self.group)
                } else {
                    &mut group_mut(&mut self.doc.root, &self.group).children[self.selected - 1].1
                };
                node.rotation = (Quat::from_rotation_y(std::f32::consts::FRAC_PI_4)
                    * node.rotation)
                    .normalize();
                self.rebuild = true;
                self.mesh = self.doc.root.bake()
            }
            49 => {
                self.checkpoint();
                let mut node = if self.selected == 0 {
                    group_ref(&self.doc.root, &self.group).clone()
                } else {
                    group_mut(&mut self.doc.root, &self.group).children[self.selected - 1]
                        .1
                        .clone()
                };
                node.position = Vec3::ZERO;
                let name = (1..=self.doc.library.0.len() + 1)
                    .map(|i| format!("Solid {i}"))
                    .find(|s| !self.doc.library.0.contains_key(s))
                    .unwrap();
                self.doc.library.0.insert(name.clone(), node.bake());
                self.item = self.doc.library.0.keys().position(|n| n == &name).unwrap();
                self.tab = 1;
            }
            _ => {}
        }
    }
    fn paint(&mut self, a: Cell, b: Cell) {
        let tile = if self.tool == 2 {
            None
        } else {
            let Some(name) = self.doc.library.0.keys().nth(self.item) else {
                return;
            };
            Some(Tile {
                item: name.clone(),
                quarter_turns: self.turn,
                face: self.face,
            })
        };
        let dirty = if self.tool == 1 {
            if !self.recorded {
                let span = |i: usize| a[i].min(b[i])..=a[i].max(b[i]);
                if span(0).all(|x| {
                    span(1).all(|y| {
                        span(2).all(|z| self.doc.grid.cells().get(&[x, y, z]) == tile.as_ref())
                    })
                }) {
                    return;
                }
                self.checkpoint();
                self.recorded = true;
            }
            self.doc.grid.fill(a, b, tile)
        } else {
            let steps = (b[0] - a[0])
                .abs()
                .max((b[1] - a[1]).abs())
                .max((b[2] - a[2]).abs())
                .max(1);
            let mut changed = BTreeSet::new();
            for i in 0..=steps {
                let cell = std::array::from_fn(|j| {
                    a[j] + ((b[j] - a[j]) as f32 * i as f32 / steps as f32).round() as i32
                });
                if self.doc.grid.cells().get(&cell) != tile.as_ref() {
                    if !self.recorded {
                        self.checkpoint();
                        self.recorded = true;
                    }
                    changed.extend(self.doc.grid.fill(cell, cell, tile.clone()));
                }
            }
            changed
        };
        if !dirty.is_empty() {
            for key in &dirty {
                self.rebuild = true;
                self.chunks.remove(key);
            }
            self.chunks
                .extend(self.doc.grid.chunks(&self.doc.library, Some(&dirty)));
        }
    }
}
fn render(cx: &mut StaticWorldDesc, mesh: &Mesh) {
    for (tri, mat) in mesh.triangles.iter().zip(&mesh.materials) {
        let [a, b, c] = tri.map(|i| mesh.vertices[i as usize]);
        let Some(n) = (b - a).cross(c - a).try_normalize() else {
            continue;
        };
        let xf = Affine3A::from_mat3_translation(Mat3::from_cols(c - a, n, b - a), a);
        draw(cx, ModelId(3), xf, *mat, mesh);
    }
}
fn surface(cx: &mut InitCx<'_>, id: ModelId) {
    use amper_client::render::{MaterialModule, MaterialPass, MaterialPhase};
    cx.render.set_material_module(
        id,
        MaterialModule {
            label: "Blockout surfaces".into(),
            source: r#"
@fragment fn blockout(v: Fragment) -> @location(0) vec4<f32> {
    let n = normalize(v.normal);
    let light = 0.43 + dot(n, vec3(0.15,0.34,0.09));
    return vec4(v.payload_a.rgb * light,1.0);
}
"#
            .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("blockout"),
            )],
            textures: vec![],
        },
    );
}
fn draw(cx: &mut StaticWorldDesc, model: ModelId, xf: Affine3A, mat: u32, mesh: &Mesh) {
    let palette = [
        [0.65, 0.78, 0.91],
        [0.26, 0.44, 0.62],
        [0.95, 0.48, 0.14],
        [0.16, 0.72, 0.59],
    ][mat as usize % 4];
    let [r, g, b] = mesh
        .resources
        .get(&mat)
        .map_or(palette, |m| [m.color[0], m.color[1], m.color[2]]);
    cx.meshes.push((
        model,
        xf,
        Look {
            color: [r, g, b],
            ..Default::default()
        },
    ));
}
impl Game for Workspace {
    fn allow_close(&mut self) -> bool {
        if !self.dirty || self.confirm_close {
            return true;
        }
        self.confirm_close = true;
        self.status = "Close again to discard edits".into();
        false
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        cx.ui.dev_overlay(std::mem::take(&mut self.overlay))
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        let [w, h] = cx.size.map(|n| n as f32);
        if w < 320. || h < 1. {
            return;
        }
        let edge = w - 316.;
        let cursor = cx.input.cursor_pixels();
        let button = cx.input.state().get(self.pointer);
        let press = button.edges.pressed > 0;
        let held = button.held;
        self.overlay = DevOverlay::default();
        self.panel(edge, h, cursor, press);
        self.yaw += cx.input.wheel_pixels() * 0.008;
        let target = self.pan + Vec3::Y * self.floor as f32;
        let eye = target + Quat::from_rotation_y(self.yaw) * Vec3::new(0., 8., 11.) * self.zoom;
        let view = rh::view::look_at_mat4(eye, target, Vec3::Y);
        let mut projection = rh::proj::directx::perspective(0.83, w / h, 0.1, 100.);
        projection.z_axis.x = 316. / w;
        let basis = if self.tab == 1 {
            orientation(self.face, 0)
        } else {
            Quat::IDENTITY
        };
        cx.camera
            .set_matrices(view * glam::Mat4::from_quat(basis.inverse()), projection);
        let vp = projection * view;
        let project = |v| {
            let p = vp.project_point3(v);
            Vec2::new((1. + p.x) * w / 2., (1. - p.y) * h / 2.)
        };
        let mouse = cursor.filter(|p| p.x < edge);
        let hit_at = |y: f32, p: Vec2| {
            let dir =
                vp.inverse()
                    .project_point3(Vec3::new(p.x * 2. / w - 1., 1. - p.y * 2. / h, 0.5))
                    - eye;
            let t = (y - eye.y) / dir.y;
            (t > 0. && t.is_finite()).then_some(eye + dir * t)
        };
        let hit = |y| mouse.and_then(|p| hit_at(y, p));
        let mut line = |a, b, color| self.overlay.lines.push((project(a), project(b), 1., color));
        for i in -6..=6 {
            let v = i as f32 + 0.5;
            let color = if i == 0 {
                [0.26, 0.49, 0.61, 0.8]
            } else {
                [0.32, 0.44, 0.58, 0.32]
            };
            line(
                target.round() + Vec3::new(v, 0., -6.),
                target.round() + Vec3::new(v, 0., 6.),
                color,
            );
            line(
                target.round() + Vec3::new(-6., 0., v),
                target.round() + Vec3::new(6., 0., v),
                color,
            );
        }
        if self.tab == 1 {
            if let Some(p) = hit(target.y).filter(|p| p.is_finite() && p.distance(target) < 100.) {
                let center = p.round();
                let cell = (basis * center).round().as_ivec3().to_array();
                let anchor = self.start.filter(|_| self.tool == 1).map_or(center, |v| {
                    (basis.inverse() * Vec3::from_array(v.map(|n| n as f32))).round()
                });
                let lo = center.min(anchor) - Vec3::splat(0.5);
                let hi = center.max(anchor) + Vec3::splat(0.5);
                let corners = [[lo.x, lo.z], [hi.x, lo.z], [hi.x, hi.z], [lo.x, hi.z]]
                    .map(|[x, z]| Vec3::new(x, target.y, z));
                line(
                    center,
                    center
                        + Quat::from_rotation_y(f32::from(self.turn) * std::f32::consts::FRAC_PI_2)
                            * Vec3::Z
                            * 0.45,
                    CYAN,
                );
                for i in 0..4 {
                    line(corners[i], corners[(i + 1) % 4], GOLD)
                }
                if self.tool != 2
                    && let Some(m) = self.doc.library.0.values().nth(self.item)
                {
                    let rotation =
                        Quat::from_rotation_y(f32::from(self.turn) * std::f32::consts::FRAC_PI_2);
                    for tri in &m.triangles {
                        let [a, b, c] = tri.map(|i| center + rotation * m.vertices[i as usize]);
                        for (u, v) in [(a, b), (b, c), (c, a)] {
                            line(u, v, [0.3, 0.9, 1., 0.5]);
                        }
                    }
                }
                if press {
                    self.recorded = false;
                    self.start = Some(cell)
                }
                if let Some(a) = self.start {
                    if self.tool != 1 {
                        self.paint(a, cell);
                        self.start = Some(cell)
                    } else {
                        self.last_cell = Some(cell)
                    }
                }
            }
            if !held {
                if self.tool == 1
                    && let (Some(a), Some(b)) = (self.start, self.last_cell.take())
                {
                    self.paint(a, b)
                }
                self.start = None
            }
        }
        if self.tab == 0 {
            // Resolve relative transforms once so nested handles follow their parents.
            let mut parent = Affine3A::IDENTITY;
            let mut group = &self.doc.root;
            for &i in &self.group {
                parent *= Affine3A::from_rotation_translation(group.rotation, group.position);
                group = &group.children[i].1;
            }
            let base = parent * Affine3A::from_rotation_translation(group.rotation, group.position);
            let mut nearest = 12.;
            let mut pick = None;
            for (i, (_, child)) in group.children.iter().enumerate() {
                let q = project(base.transform_point3(child.position));
                if q.x >= edge {
                    continue;
                }
                self.overlay.lines.push((
                    q - Vec2::X * 4.,
                    q + Vec2::X * 4.,
                    8.,
                    if i + 1 == self.selected { GOLD } else { WHITE },
                ));
                if let Some(m) = mouse.filter(|_| press) {
                    let d = q.distance(m);
                    if d < nearest {
                        nearest = d;
                        pick = Some(i + 1)
                    }
                }
            }
            if let Some(i) = pick {
                self.selected = i
            }
            let (node, xf) = if self.selected == 0 {
                (group, parent)
            } else {
                (&group.children[self.selected - 1].1, base)
            };
            if let Some((lo, hi)) = node.shape.bounds() {
                let model = xf * Affine3A::from_rotation_translation(node.rotation, node.position);
                for axis in 0..3 {
                    for mask in 0..8 {
                        if mask & (1 << axis) != 0 {
                            continue;
                        }
                        let a = Vec3::from_array(std::array::from_fn(|j| {
                            if mask & (1 << j) == 0 { lo[j] } else { hi[j] }
                        }));
                        let mut b = a;
                        b[axis] = hi[axis];
                        self.overlay.lines.push((
                            project(model.transform_point3(a)),
                            project(model.transform_point3(b)),
                            1.,
                            GOLD,
                        ));
                    }
                }
            }
            let pivot = xf.transform_point3(node.position);
            let q = project(pivot);
            let mut axis_press = None;
            for (axis, col) in [[1., 0.32, 0.24, 1.], [0.41, 0.95, 0.39, 1.], CYAN]
                .into_iter()
                .enumerate()
            {
                let direction = xf.transform_vector3(Vec3::AXES[axis]);
                let axis_screen = project(pivot + direction) - q;
                let end = q + axis_screen.normalize_or_zero() * 65.;
                self.overlay.lines.push((q, end, 3., col));
                self.overlay
                    .lines
                    .push((end - Vec2::X * 5., end + Vec2::X * 5., 10., col));
                if let Some(m) = mouse.filter(|m| press && m.distance(end) < 12.) {
                    axis_press = Some((axis, m, node.position, axis_screen));
                }
            }
            if let Some(state) = axis_press {
                self.recorded = false;
                self.axis_drag = Some(state)
            }
            if let (Some((axis, start, mut position, dir)), Some(m)) = (self.axis_drag, mouse) {
                let delta =
                    ((m - start).dot(dir) / dir.length_squared().max(1.) * 4.).round() * 0.25;
                position[axis] += delta;
                if delta != 0. && !self.recorded {
                    self.checkpoint();
                    self.recorded = true
                }
                let group = group_mut(&mut self.doc.root, &self.group);
                let node = if self.selected == 0 {
                    group
                } else {
                    &mut group.children[self.selected - 1].1
                };
                if node.position != position {
                    node.position = position;
                    self.rebuild = true;
                    self.mesh = self.doc.root.bake()
                }
            }
            if !held {
                self.axis_drag = None
            }
        }
        if self.tab == 2 {
            let origin = self.doc.path.origin;
            let mut pick = None;
            for (i, p) in self.doc.path.curve.0.iter().enumerate() {
                let pos = p.position + origin;
                for (j, d) in [Vec3::ZERO, p.incoming, p.outgoing].into_iter().enumerate() {
                    let q = project(pos + d);
                    if j > 0 {
                        self.overlay.lines.push((project(pos), q, 2., GOLD))
                    }
                    self.overlay.lines.push((
                        q - Vec2::X * 5.,
                        q + Vec2::X * 5.,
                        10.,
                        if j == 0 && i == self.point {
                            [1., 0.3, 0.5, 1.]
                        } else if j == 0 {
                            WHITE
                        } else {
                            GOLD
                        },
                    ));
                    if press
                        && (j == 0 || d.length_squared() > 0.)
                        && mouse.is_some_and(|m| m.distance(q) < 10.)
                    {
                        pick = Some((i, j, q))
                    }
                }
            }
            if let (Some((i, j, q)), Some(m)) = (pick, mouse) {
                self.point = i;
                self.drag = Some((i, j, m, q - m, false));
            }
            if let (Some((i, j, start, offset, started)), Some(m)) = (self.drag, mouse)
                && (started || start.distance(m) > 2.)
            {
                if !started {
                    self.checkpoint();
                    self.drag = Some((i, j, start, offset, true));
                }
                let p = &mut self.doc.path.curve.0[i];
                let d = [Vec3::ZERO, p.incoming, p.outgoing][j];
                let pos = p.position + d + origin;
                let moved = if self.vertical {
                    Some({
                        let m = m + offset;
                        let screen = project(pos);
                        let axis = project(pos + Vec3::Y) - screen;
                        pos + Vec3::Y * ((m - screen).dot(axis) / axis.length_squared().max(1.))
                    })
                } else {
                    hit_at(pos.y, m + offset)
                };
                if let Some(v) = moved {
                    match j {
                        0 => p.position = v - origin,
                        1 => p.incoming = v - origin - p.position,
                        _ => p.outgoing = v - origin - p.position,
                    }
                    self.sweep()
                }
            }
            if !held {
                self.drag = None
            }
            let path = &self.cached;
            let mut follower = self.doc.follower;
            if self.playing {
                self.distance += cx.time.real_dt;
                if self.distance >= path.length() {
                    if follower.looping && path.length() > 0. {
                        self.distance %= path.length()
                    } else {
                        self.distance = path.length();
                        self.playing = false;
                    }
                }
            }
            follower.distance = self.distance;
            if let Some((pos, rot)) = follower.pose(path) {
                self.overlay.lines.push((
                    project(pos),
                    project(pos + rot * Vec3::Z * 0.4),
                    7.,
                    [0.95, 0.34, 0.42, 1.],
                ));
            }
            let mut last: Option<Vec2> = None;
            for i in 0..=96 {
                if let Some(p) = path.sample(path.length() * i as f32 / 96.) {
                    let q = project(p);
                    if let Some(a) = last {
                        if i % 12 == 6 {
                            let dir = (q - a).normalize_or_zero();
                            for side in [-1., 1.] {
                                self.overlay.lines.push((
                                    q - dir * 10. + dir.perp() * side * 5.,
                                    q,
                                    2.,
                                    CYAN,
                                ));
                            }
                        }
                        self.overlay.lines.push((a, q, 3., CYAN))
                    }
                    last = Some(q)
                }
            }
        }
        if self.rebuild {
            let mut desc = StaticWorldDesc::default();
            render(&mut desc, &self.mesh);
            render(&mut desc, &self.road);
            if self.original.0 == self.doc.library.0 {
                for (&p, tile) in self.doc.grid.cells() {
                    if let Some(batches) = self.uploaded.get(&tile.item) {
                        let xf = Affine3A::from_rotation_translation(
                            orientation(tile.face, tile.quarter_turns),
                            Vec3::from_array(p.map(|i| i as f32)),
                        );
                        for &(id, mat) in batches {
                            draw(&mut desc, id, xf, mat, &self.original.0[&tile.item]);
                        }
                    }
                }
            } else {
                for mesh in self.chunks.values() {
                    render(&mut desc, mesh)
                }
            }
            if let Some(id) = self.world {
                cx.worlds.replace(id, &desc);
            } else {
                self.world = Some(cx.worlds.build(&desc))
            }
            self.rebuild = false;
        }
        if let Some(id) = self.world {
            cx.scene.set_world(id)
        }
    }
}

// Import static nodes at their local pivot. Translation arranges a palette
// scene and must not displace the tile from the painted cell.
fn library(file: &Path) -> Result<MeshLibrary, Error> {
    let model = amper_assets::read_model(&DataPath::new(file), None)?;
    let mut lib = MeshLibrary::default();
    for node in model.meshes.iter().filter(|n| n.lod == 0 && !n.skinned) {
        let name = node
            .part_name()
            .ok_or("Name the static meshes before importing")?;
        let mut mesh = Mesh::default();
        for primitive in &node.primitives {
            let base = mesh.vertices.len() as u32;
            mesh.vertices.extend(primitive.vertices.iter().map(|v| {
                node.transform
                    .transform_vector3(Vec3::from_array(v.position))
            }));
            let ids = primitive.indices.iter().collect::<Vec<_>>();
            for t in ids.as_chunks::<3>().0 {
                let mut tri = [base + t[0], base + t[1], base + t[2]];
                if node.transform.determinant() < 0. {
                    tri.swap(1, 2)
                }
                mesh.triangles.push(tri);
                let id = primitive.material.map_or(0, |i| i + 4);
                mesh.materials.push(id);
                if let Some(i) = primitive.material
                    && let Some(mat) = model.materials.get(i as usize)
                {
                    mesh.resources.entry(id).or_insert_with(|| MaterialRef {
                        file: file
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        index: i,
                        color: mat.base_color,
                    });
                }
                let normals = node.transform.inverse().transpose();
                mesh.corners.push(tri.map(|index| {
                    let v = &primitive.vertices[(index - base) as usize];
                    let [x, y] = v.normal.map(|s| f32::from(s) / 32767.);
                    let z = 1. - x.abs() - y.abs();
                    let n = if z < 0. {
                        Vec3::new((1. - y.abs()) * x.signum(), (1. - x.abs()) * y.signum(), z)
                    } else {
                        Vec3::new(x, y, z)
                    };
                    Corner {
                        normal: normals.transform_vector3(n).normalize_or_zero(),
                        uv: Vec2::from_array(v.uv.map(|q| f32::from(q) / 65535.))
                            * Vec2::from_array(primitive.uv_scale)
                            + Vec2::from_array(primitive.uv_offset),
                    }
                }));
            }
        }
        if !mesh.valid() || lib.0.insert(name.to_owned(), mesh).is_some() {
            return Err("Invalid or duplicate tile".into());
        }
    }
    if lib.0.is_empty() {
        return Err("Expected static meshes".into());
    }
    Ok(lib)
}

fn group_ref<'a>(mut root: &'a Solid, path: &[usize]) -> &'a Solid {
    for &i in path {
        root = &root.children[i].1
    }
    root
}
fn group_mut<'a>(mut root: &'a mut Solid, path: &[usize]) -> &'a mut Solid {
    for &i in path {
        root = &mut root.children[i].1
    }
    root
}
fn resize(shape: &mut Shape, axis: usize, k: f32) {
    match shape {
        Shape::Box(size) => size[axis] *= k,
        Shape::Sphere(r) => *r *= k,
        Shape::Cylinder { radius, height } => {
            if axis == 1 {
                *height *= k
            } else {
                *radius *= k
            }
        }
        Shape::Torus { major, minor } => {
            if axis == 1 {
                *minor = (*minor * k).min(*major * 0.95)
            } else {
                *major = (*major * k).max(*minor * 1.05)
            }
        }
        Shape::Polygon { depth, .. } if axis == 2 => *depth *= k,
        Shape::Polygon { profile, .. } | Shape::Sweep { profile, .. } => {
            for v in profile {
                v[axis.min(1)] *= k
            }
        }
        Shape::Mesh(mesh) => {
            for corner in mesh.corners.iter_mut().flatten() {
                corner.normal[axis] /= k;
                corner.normal = corner.normal.normalize_or_zero();
            }
            for v in &mut mesh.vertices {
                v[axis] *= k
            }
        }
    }
}
