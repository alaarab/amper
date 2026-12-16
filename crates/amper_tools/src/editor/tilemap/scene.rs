//! Native 2D scenes retain their source document and local transforms.
use super::*;
use amper_2d::{Affine2, Node2D, Transform2D};
use amper_edit::Entity;
use std::{cell::RefCell, io, rc::Rc};

pub(super) struct Node {
    pub id: String,
    path: Vec<String>,
    pub parent: Option<usize>,
    pub node: Node2D,
    original: Transform2D,
    pub fixture: Option<physics::Fixture>,
    pub fixture_changed: bool,
    raw: serde_json::Value,
}
#[derive(Default)]
pub(super) struct Nodes {
    pub guides: Option<Vec<(usize, f32)>>,
    pub items: Vec<Node>,
    pub selected: Option<usize>,
    structural: bool,
    pub rebuilt: bool,
    pub removed: Vec<usize>,
    pub last_tree: Option<String>,
    path: PathBuf,
    source: Rc<RefCell<Vec<u8>>>,
}
impl Nodes {
    fn add(&mut self, mut node: Node2D, index: usize, parent: Option<usize>) {
        let mut path = parent.map_or_else(Vec::new, |p| self.items[p].path.clone());
        path.push(
            if parent.is_none() {
                "nodes"
            } else {
                "children"
            }
            .into(),
        );
        path.push(index.to_string());
        let prefix = parent.map_or_else(String::new, |p| format!("{}/", self.items[p].id));
        let id = format!("{prefix}{} {}", index + 1, node.name.replace('/', "_"));
        let children = std::mem::take(&mut node.children);
        let here = self.items.len();
        self.items.push(Node {
            id,
            parent,
            path,
            original: node.transform,
            fixture: None,
            fixture_changed: false,
            raw: serde_json::Value::Null,
            node,
        });
        for (i, child) in children.into_iter().enumerate() {
            self.add(child, i, Some(here));
        }
    }
    /// Read available physics fixtures from the retained scene document into their nodes.
    ///
    /// # Errors
    ///
    /// Reports malformed JSON or invalid fixture data.
    pub fn load_physics(&mut self) -> io::Result<()> {
        let doc: serde_json::Value = serde_json::from_slice(&self.source.borrow())?;
        for n in &mut self.items {
            if let Some(value) = doc.pointer(&format!("/{}/physics", n.path.join("/"))) {
                n.fixture = serde_json::from_value(value.clone())?;
            }
        }
        Ok(())
    }
    /// World transform of the indexed node's parent, or identity for a root.
    ///
    /// # Panics
    ///
    /// Panics for an invalid node or ancestor index.
    pub fn parent(&self, index: usize) -> Affine2 {
        self.items[index]
            .parent
            .map_or(Affine2::IDENTITY, |i| self.world(i))
    }
    /// Compose the indexed node's local transform with all ancestor transforms.
    ///
    /// # Panics
    ///
    /// Panics for an invalid node or ancestor index.
    pub fn world(&self, i: usize) -> Affine2 {
        self.parent(i) * self.items[i].node.transform.affine()
    }
    /// Traverse parents before children, pairing node indices with accumulated Z values and
    /// honoring sibling Y sorting.
    ///
    /// # Panics
    ///
    /// Panics if a parent index is outside the node list.
    pub fn draw_order(&self) -> Vec<(usize, i32)> {
        let mut children = vec![Vec::new(); self.items.len() + 1];
        for (i, n) in self.items.iter().enumerate() {
            children[n.parent.map_or(0, |p| p + 1)].push(i);
        }
        let mut stack: Vec<_> = children[0].iter().rev().map(|&i| (i, 0i32)).collect();
        let mut out = Vec::new();
        while let Some((i, z)) = stack.pop() {
            let n = &self.items[i].node;
            let z = z.saturating_add(n.z_index);
            out.push((i, z));
            if n.y_sort {
                children[i + 1].sort_by(|&a, &b| {
                    self.world(a)
                        .translation
                        .y
                        .total_cmp(&self.world(b).translation.y)
                });
            }
            stack.extend(children[i + 1].iter().rev().map(|&i| (i, z)));
        }
        out
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        let bytes = self.encode_nodes()?;
        if let Some(guides) = &self.guides {
            return amper_edit::patch_json(
                &bytes,
                &["editor_guides"],
                serde_json::to_value(guides)?,
            );
        }
        Ok(bytes)
    }
    fn encode_nodes(&self) -> io::Result<Vec<u8>> {
        let source = self.source.borrow();
        if self.structural {
            let mut roots = Vec::new();
            let mut values = Vec::new();
            for item in &self.items {
                let mut value = item.raw.clone();
                if value.is_null() {
                    value = serde_json::to_value(&item.node)?;
                }
                if let Some(obj) = value.as_object_mut() {
                    obj.remove("children");
                }
                value["name"] = item.node.name.clone().into();
                if item.node.transform != item.original || value.get("transform").is_none() {
                    value["transform"] = serde_json::to_value(item.node.transform)?;
                }
                if item.fixture_changed {
                    value["physics"] = serde_json::to_value(&item.fixture)?;
                }
                values.push(value);
            }
            for i in (0..values.len()).rev() {
                let mut v = values[i].take();
                if let Some(children) = v.get_mut("children").and_then(|v| v.as_array_mut()) {
                    children.reverse();
                }
                if let Some(parent) = self.items[i].parent {
                    let p = &mut values[parent];
                    if !p["children"].is_array() {
                        p["children"] = serde_json::json!([]);
                    }
                    p["children"].as_array_mut().unwrap().push(v);
                } else {
                    roots.push(v);
                }
            }
            roots.reverse();
            return amper_edit::patch_json(&source, &["nodes"], roots.into());
        }
        let mut bytes = source.clone();
        for n in &self.items {
            if n.fixture_changed {
                let mut path = n.path.iter().map(String::as_str).collect::<Vec<_>>();
                path.push("physics");
                bytes = amper_edit::patch_json(&bytes, &path, serde_json::to_value(&n.fixture)?)?;
            }
            if n.original == n.node.transform {
                continue;
            }
            let mut path = n.path.iter().map(String::as_str).collect::<Vec<_>>();
            path.push("transform");
            let before = serde_json::to_value(n.original)?;
            let after = serde_json::to_value(n.node.transform)?;
            for key in ["position", "rotation", "scale", "skew"] {
                if before[key] != after[key] {
                    path.push(key);
                    bytes = amper_edit::patch_json(&bytes, &path, after[key].clone())?;
                    path.pop();
                }
            }
        }
        Ok(bytes)
    }
    /// Write changed scene data only if the file still matches the retained source and refresh
    /// the saved state.
    ///
    /// # Errors
    ///
    /// Reports encoding failures. Only locally changed bytes trigger file access and checks for
    /// external changes.
    pub fn save(&mut self) -> io::Result<()> {
        let bytes = self.encode()?;
        let mut source = self.source.borrow_mut();
        if bytes != *source {
            amper_edit::save_if_unchanged(&self.path, &source, &bytes)?;
            *source = bytes;
            for n in &mut self.items {
                if n.fixture_changed {
                    n.raw["physics"] = serde_json::to_value(&n.fixture)?;
                }
                n.fixture_changed = false;
                n.original = n.node.transform;
                if !n.raw.is_null() {
                    n.raw["transform"] = serde_json::to_value(n.original)?;
                }
            }
        }
        Ok(())
    }
}
pub(super) type Shared = Rc<RefCell<Nodes>>;
struct Tree {
    nodes: Shared,
    path: PathBuf,
}
fn invalid() -> io::Error {
    io::Error::other("Invalid 2D scene edit")
}
fn transform(entity: &Entity) -> io::Result<Transform2D> {
    if entity.local {
        return Err(io::Error::other("2D nodes have a fixed parent frame"));
    }
    let t = entity.transform;
    if t.rotation.x.abs() > 0.0001
        || t.rotation.y.abs() > 0.0001
        || t.scale.x == 0.
        || t.scale.y == 0.
        || !entity.components.is_empty()
    {
        return Err(invalid());
    }
    Ok(Transform2D {
        position: t.translation.truncate(),
        rotation: 2. * t.rotation.z.atan2(t.rotation.w),
        scale: t.scale.truncate(),
        skew: 0.,
    })
}
impl SceneAdapter for Tree {
    fn fixed_frame(&self) -> Option<&'static str> {
        Some("2D parent space")
    }
    fn ids(&self) -> Vec<String> {
        self.nodes
            .borrow()
            .items
            .iter()
            .map(|n| n.id.clone())
            .collect()
    }
    fn path(&self) -> &Path {
        &self.path
    }
    fn read(&self, id: &str) -> Option<Entity> {
        let nodes = self.nodes.borrow();
        let item = nodes.items.iter().find(|n| n.id == id)?;
        let t = item.node.transform;
        let mut entity = Entity::default();
        entity.transform.translation = t.position.extend(0.);
        entity.transform.rotation = Quat::from_rotation_z(t.rotation);
        entity.transform.scale = t.scale.extend(1.);
        let mut raw = item.raw.clone();
        if item.fixture_changed {
            raw["physics"] = serde_json::to_value(&item.fixture).ok()?;
        }
        entity.opaque = serde_json::to_vec(&raw).ok()?;
        Some(entity)
    }
    fn apply(&mut self, id: &str, e: Entity) -> io::Result<()> {
        let mut nodes = self.nodes.borrow_mut();
        let n = nodes
            .items
            .iter_mut()
            .find(|n| n.id == id)
            .ok_or_else(invalid)?;
        let mut t = transform(&e)?;
        t.skew = n.node.transform.skew;
        n.node.transform = t;
        Ok(())
    }
    fn remove(&mut self, id: &str) -> io::Result<()> {
        let mut nodes = self.nodes.borrow_mut();
        let i = nodes
            .items
            .iter()
            .position(|n| n.id == id)
            .ok_or_else(invalid)?;
        if nodes.items.iter().any(|n| n.parent == Some(i)) {
            return Err(invalid());
        }
        nodes.removed.push(i);
        nodes.items.remove(i);
        for n in &mut nodes.items {
            if let Some(p) = &mut n.parent
                && *p > i
            {
                *p -= 1;
            }
        }
        nodes.selected = None;
        nodes.rebuilt = true;
        nodes.structural = true;
        Ok(())
    }
    fn spawn(&mut self, id: &str, e: Entity) -> io::Result<()> {
        let mut nodes = self.nodes.borrow_mut();
        if nodes.items.iter().any(|n| n.id == id) {
            return Err(invalid());
        }
        let parent = id
            .rsplit_once('/')
            .map(|(path, _)| {
                nodes
                    .items
                    .iter()
                    .position(|n| n.id == path)
                    .ok_or_else(invalid)
            })
            .transpose()?;
        let mut raw: serde_json::Value = if e.opaque.is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_slice(&e.opaque)?
        };
        if !raw.is_object() {
            return Err(invalid());
        }
        let mut node: Node2D = serde_json::from_value(raw.clone())?;
        let mut t = transform(&e)?;
        t.skew = node.transform.skew;
        node.transform = t;
        node.name = id.rsplit('/').next().unwrap_or(id).into();
        raw["transform"] = serde_json::to_value(t)?;
        nodes.items.push(Node {
            id: id.into(),
            parent,
            node,
            original: t,
            path: Vec::new(),
            fixture: raw
                .get("physics")
                .cloned()
                .map(serde_json::from_value)
                .transpose()?
                .flatten(),
            fixture_changed: false,
            raw,
        });
        nodes.selected = Some(nodes.items.len() - 1);
        nodes.rebuilt = true;
        nodes.structural = true;
        Ok(())
    }
    fn encode(&self) -> io::Result<Vec<u8>> {
        self.nodes.borrow().encode()
    }
    fn save(&self) -> io::Result<Vec<u8>> {
        self.nodes.borrow_mut().save()?;
        self.encode()
    }
}
pub(in crate::editor) fn native(
    path: PathBuf,
    project: EditorProject,
    map_path: PathBuf,
    scene: amper_2d::Scene2D,
    capture: Option<(&str, &Path)>,
) -> Result<(), Error> {
    let mut nodes = Nodes {
        source: Rc::new(RefCell::new(std::fs::read(&path)?)),
        path: path.clone(),
        ..Default::default()
    };
    for (i, n) in scene.nodes.into_iter().enumerate() {
        nodes.add(n, i, None);
    }
    nodes.load_physics()?;
    let doc: serde_json::Value = serde_json::from_slice(&nodes.source.borrow())?;
    for n in &mut nodes.items {
        let mut raw = doc
            .pointer(&format!("/{}", n.path.join("/")))
            .and_then(|v| v.as_object())
            .ok_or_else(invalid)?
            .iter()
            .filter(|(k, _)| *k != "children")
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<serde_json::Map<_, _>>();
        raw.remove("children");
        n.raw = raw.into();
    }
    nodes.selected = (!nodes.items.is_empty()).then_some(0);
    let tree = Tree {
        nodes: Rc::new(RefCell::new(nodes)),
        path,
    };
    let mut tiles = if map_path.exists() {
        load(map_path)?
    } else {
        let mut map = TileMap::default();
        map.layers.push(Layer::default());
        map.set.size = [32; 2];
        make(map_path, String::new(), map)?
    };
    let png = tree.path.with_extension("png");
    if png.exists() {
        tiles.scene_atlas = Some(Atlas::read(png)?);
    }
    if let Some(guides) = doc.get("editor_guides") {
        tiles.view.guides = serde_json::from_value(guides.clone())?;
        tiles
            .view
            .guides
            .retain(|&(axis, value)| axis < 2 && value.is_finite());
    }
    tiles.shared = Some(tree.nodes.clone());
    tiles.view.select = true;
    if let Some((shot, path)) = capture {
        use amper_client::headless::{Gpu, Headless, HeadlessConfig};
        tiles.edit.open = shot == "tileset";
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu: Gpu::Any,
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(tree), vec![Box::new(tiles)]),
        )?;
        host.step(4);
        host.try_screenshot()?.save_png(path)?;
    } else {
        run(project, Box::new(tree), vec![Box::new(tiles)]);
    }
    Ok(())
}

#[test]
fn nested_nodes_save_local_changes_only() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("level.json");
    let source =
        br#"{"nodes":[{"transform":{"position":[3,4]},"children":[{"name":"leaf","extra":9}]}]}"#
            .to_vec();
    std::fs::write(&path, &source).unwrap();
    let mut scene: amper_2d::Scene2D = serde_json::from_slice(&source).unwrap();
    let mut nodes = Nodes {
        source: Rc::new(RefCell::new(source)),
        path: path.clone(),
        ..Default::default()
    };
    nodes.add(scene.nodes.remove(0), 0, None);
    nodes.items[1].node.transform.position = Vec2::ONE;
    assert_eq!(nodes.world(1).translation, Vec2::new(4., 5.));
    nodes.save().unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(doc["nodes"][0]["children"][0]["extra"], 9);
    assert_eq!(
        doc["nodes"][0]["children"][0]["transform"]["position"],
        serde_json::json!([1., 1.])
    );
}

#[test]
fn physics_preview_reset_and_shape_history() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("scene.json");
    let bytes = include_bytes!("../../../../../examples/editor/scenes/physics2d.json").to_vec();
    std::fs::write(&path, &bytes).unwrap();
    let scene: amper_2d::Scene2D = serde_json::from_slice(&bytes).unwrap();
    let mut map = TileMap::default();
    map.layers.push(Layer::default());
    map.set.size = [32; 2];
    let mut tiles = make(temp.path().join("map.json"), String::new(), map).unwrap();
    tiles.nodes = Nodes {
        path: path.clone(),
        source: Rc::new(RefCell::new(bytes)),
        ..Default::default()
    };
    for (i, n) in scene.nodes.into_iter().enumerate() {
        tiles.nodes.add(n, i, None);
    }
    tiles.nodes.load_physics().unwrap();
    let start = tiles.nodes.world(0);
    tiles.physics.start(&tiles.nodes, &tiles.map).unwrap();
    for ms in (0..=500).step_by(20) {
        tiles.physics.advance(ms);
    }
    assert!(tiles.display_matrix(0).translation.y > start.translation.y + 40.);
    tiles.physics.reset();
    assert_eq!(tiles.display_matrix(0), start);
    // Place a tile floor under Ball, above the scene's ramp.
    tiles.map.set.tiles.insert(
        1,
        Tile {
            collision: vec![vec![[-16., -16.], [16., -16.], [16., 16.], [-16., 16.]]],
            ..Default::default()
        },
    );
    tiles.map.layers[0].set([-2, -1], Some(1));
    tiles.physics.start(&tiles.nodes, &tiles.map).unwrap();
    for ms in (0..=1000).step_by(20) {
        tiles.physics.advance(ms);
    }
    let y = tiles.display_matrix(0).translation.y;
    assert!(
        (-78. ..-72.).contains(&y),
        "Ball should rest on tile at -48 px, got {y}"
    );
    tiles.physics.reset();
    // Undo must not remove a newly added collider while its handle owns the pointer.
    tiles.record_fixture(0, None);
    tiles.physics.drag = Some((0, 0, tiles.nodes.items[0].fixture.clone().unwrap()));
    tiles.history(false);
    assert!(tiles.nodes.items[0].fixture.is_some());
    assert_eq!(tiles.undo.len(), 1);
    tiles.physics.drag = None;
    let old = tiles.nodes.items[0].fixture.take();
    tiles.record_fixture(0, old);
    tiles.history(false);
    assert!(tiles.nodes.items[0].fixture.is_some());
    tiles.history(true);
    tiles.save().unwrap();
    let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(doc["nodes"][0]["physics"].is_null());
    assert_eq!(doc["nodes"][1]["physics"]["body"], "StaticBody2D");
}

#[test]
fn duplicate_preserves_unsaved_collider() {
    let bytes = include_bytes!("../../../../../examples/editor/scenes/physics2d.json");
    let mut scene: amper_2d::Scene2D = serde_json::from_slice(bytes).unwrap();
    let mut nodes = Nodes {
        source: Rc::new(RefCell::new(bytes.to_vec())),
        ..Default::default()
    };
    nodes.add(scene.nodes.remove(0), 0, None);
    nodes.load_physics().unwrap();
    let item = &mut nodes.items[0];
    item.raw = serde_json::to_value(&item.node).unwrap();
    item.fixture_changed = true;
    let id = item.id.clone();
    let mut tree = Tree {
        nodes: Rc::new(RefCell::new(nodes)),
        path: PathBuf::new(),
    };
    let copy = tree.read(&id).unwrap();
    tree.spawn("Copy", copy).unwrap();
    let nodes = tree.nodes.borrow();
    assert!(nodes.items[1].fixture.is_some());
    let saved: serde_json::Value = serde_json::from_slice(&nodes.encode().unwrap()).unwrap();
    assert!(saved["nodes"][0]["physics"].is_object());
    assert_eq!(saved["nodes"][0]["physics"], saved["nodes"][1]["physics"]);
}

#[cfg(test)]
mod xy {
    use super::*;
    use amper_client::ui::KeyStroke;
    use amper_physics::dim2::{Shape2D, Shape2D::*};

    const AREA: Bounds = Bounds {
        x: 0.,
        y: 0.,
        width: 362.,
        height: 344.,
    };
    const CENTER: Vec2 = Vec2::new(202., 184.);

    fn viewport(tree: &mut Tree, keys: &[KeyStroke], run: impl FnOnce(&mut PanelCx<'_>)) {
        run(&mut PanelCx {
            resource_bounds: None,
            scene: tree,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: None,
            pressed: false,
            held: false,
            released: false,
            focused: &mut true,
            keys,
            wheel: 0.,
        });
    }

    #[test]
    fn returned_handle_leaves_no_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        std::fs::write(&path, r#"{"nodes":[{"name":"Test"}]}"#).unwrap();
        let (mut tiles, mut tree) = setup(&path);
        let shape = Circle(0.5);
        let start = CENTER + shape.gizmo(Transform2D::IDENTITY, 64.).unwrap().handles[0];
        tiles.nodes.items[0].fixture = Some(physics::Fixture::new(shape.clone()));
        let current = |t: &Tiles| t.nodes.items[0].fixture.as_ref().unwrap().shape().clone();
        viewport(&mut tree, &[], |cx| {
            cx.cursor = Some(start);
            cx.pressed = true;
            cx.held = true;
            tiles.canvas(cx, AREA, 0);
            cx.pressed = false;
            cx.cursor = Some(start + (start - CENTER) * 0.5);
            tiles.canvas(cx, AREA, 0);
            assert_ne!(current(&tiles), shape);
            cx.cursor = Some(start + Vec2::ONE);
            tiles.canvas(cx, AREA, 0);
            cx.held = false;
            cx.released = true;
            tiles.canvas(cx, AREA, 0);
        });
        assert_eq!(current(&tiles), shape);
        assert!(tiles.physics.drag.is_none() && tiles.undo.is_empty() && !tiles.dirty);
    }

    #[test]
    fn coarse_snap_keeps_insert_on_acquired_edge() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        std::fs::write(&path, r#"{"nodes":[{"name":"Test"}]}"#).unwrap();
        // Grid centres are at 32n pixels. Exercise refusal, near miss and exact hit.
        for y in [12., 0., 4.] {
            let (mut tiles, mut tree) = setup(&path);
            let a = Vec2::new(-1., y / 64.);
            let b = Vec2::new(1., y / 64.);
            let other = [b, Vec2::ONE];
            let edges = vec![[a, b], other];
            tiles.nodes.items[0].fixture =
                Some(physics::Fixture::new(ConcavePolygon(edges.clone())));
            viewport(
                &mut tree,
                &[
                    KeyStroke::text(KeyG, "g", true),
                    KeyStroke::text(KeyG, "g", true),
                    KeyStroke::text(KeyI, "i", true),
                ],
                |cx| {
                    cx.cursor = Some(CENTER + Vec2::new(10., y));
                    tiles.canvas(cx, AREA, 0);
                },
            );
            let ConcavePolygon(result) = tiles.nodes.items[0].fixture.as_ref().unwrap().shape()
            else {
                panic!()
            };
            if result == &edges {
                assert_ne!(y, 0.);
                assert!(tiles.undo.is_empty());
            } else {
                let p = result[0][1];
                assert_eq!(result, &[[a, p], [p, b], other]);
                assert_eq!(p.y, a.y);
                assert!(a.x < p.x && p.x < b.x);
                if y == 0. {
                    assert_eq!(p.x, 0.);
                }
            }
        }
    }

    #[test]
    fn map_reload_preserves_saved_guides() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        std::fs::write(
            &path,
            r#"{"nodes":[{"name":"Test"}],"editor_guides":[[0,30.0],[1,-40.0]]}"#,
        )
        .unwrap();
        let (mut tiles, mut tree) = setup(&path);
        let doc: serde_json::Value = serde_json::from_slice(&tiles.nodes.source.borrow()).unwrap();
        tiles.view.guides = serde_json::from_value(doc["editor_guides"].clone()).unwrap();
        let mut encoder = png::Encoder::new(
            std::fs::File::create(dir.path().join("tile.png")).unwrap(),
            1,
            1,
        );
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255; 4])
            .unwrap();
        tiles.map.set.atlases.insert(0, "tile.png".into());
        tiles.map.set.tiles.insert(
            0,
            Tile {
                region: [0, 0, 1, 1],
                ..Default::default()
            },
        );
        std::fs::write(&tiles.path, serde_json::to_vec(&tiles.map).unwrap()).unwrap();
        tiles.source = "stale".into();
        viewport(&mut tree, &[KeyStroke::text(KeyR, "r", true)], |cx| {
            tiles.panel(cx, AREA);
            cx.keys = &[];
            assert_eq!(tiles.source, std::fs::read_to_string(&tiles.path).unwrap());
            cx.cursor = Some(Vec2::new(10., CENTER.y));
            cx.pressed = true;
            cx.held = true;
            tiles.canvas(cx, AREA, 0);
            cx.cursor = Some(CENTER);
            cx.pressed = false;
            cx.held = false;
            cx.released = true;
            tiles.canvas(cx, AREA, 0);
        });
        tiles.save().unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(
            saved["editor_guides"],
            serde_json::json!([[0, 30.0], [1, -40.0], [0, 0.0]])
        );
    }
    fn setup(path: &Path) -> (Tiles, Tree) {
        let mut map = TileMap::default();
        map.layers.push(Layer::default());
        map.set.size = [32; 2];
        let mut tiles = make(path.with_extension("map"), String::new(), map).unwrap();
        let bytes = std::fs::read(path).unwrap();
        let scene: amper_2d::Scene2D = serde_json::from_slice(&bytes).unwrap();
        tiles.nodes.source = Rc::new(RefCell::new(bytes));
        tiles.nodes.path = path.into();
        for (i, n) in scene.nodes.into_iter().enumerate() {
            tiles.nodes.add(n, i, None);
        }
        tiles.nodes.load_physics().unwrap();
        tiles.nodes.selected = Some(0);
        tiles.view.select = true;
        tiles.view.grid_hidden = true;
        (
            tiles,
            Tree {
                path: path.into(),
                nodes: Default::default(),
            },
        )
    }
    #[test]
    fn guide_history_and_handle_priority() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        std::fs::write(&path, r#"{"nodes":[{"name":"Pivot"}]}"#).unwrap();
        let (mut tiles, mut tree) = setup(&path);
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut tree,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: Some(Vec2::new(10., 88.)),
            pressed: true,
            held: true,
            released: false,
            focused: &mut true,
            keys: &[],
            wheel: 0.,
        };
        let area = Bounds {
            x: 0.,
            y: 0.,
            width: 170.,
            height: 152.,
        };
        tiles.canvas(&mut cx, area, 0);
        cx.cursor = Some(Vec2::new(106., 88.));
        cx.pressed = false;
        cx.held = false;
        cx.released = true;
        tiles.canvas(&mut cx, area, 0);
        assert_eq!(tiles.view.guides, [(0, 0.)]);
        tiles.history(false);
        assert!(tiles.view.guides.is_empty());
        tiles.history(true);
        tiles.save().unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(saved["editor_guides"], serde_json::json!([[0, 0.0]]));
        cx.pressed = true;
        cx.held = true;
        cx.released = false;
        tiles.canvas(&mut cx, area, 0);
        assert!(tiles.view.dragging());
    }

    fn roundtrip(shape: Shape2D) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        std::fs::write(&path, r#"{"nodes":[{"name":"Test"}]}"#).unwrap();
        let (mut tiles, mut tree) = setup(&path);
        tiles.nodes.items[0].fixture = Some(physics::Fixture::new(shape.clone()));
        tiles.record_fixture(0, None);
        let handle = shape.gizmo(Transform2D::IDENTITY, 64.).unwrap().handles[0];
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut tree,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: None,
            pressed: true,
            held: true,
            released: false,
            focused: &mut true,
            keys: &[],
            wheel: 0.,
        };
        assert!(tiles.shape_input(&mut cx, Affine2::IDENTITY, Some(handle)));
        cx.pressed = false;
        assert!(tiles.shape_input(&mut cx, Affine2::IDENTITY, Some(handle * 1.5)));
        assert!(tiles.shape_input(&mut cx, Affine2::IDENTITY, Some(handle)));
        assert_eq!(
            tiles.nodes.items[0].fixture.as_ref().unwrap().shape(),
            &shape
        );
        cx.pressed = false;
        cx.held = false;
        cx.released = true;
        assert!(tiles.shape_input(&mut cx, Affine2::IDENTITY, Some(handle * 1.5)));
        let current = |t: &Tiles| t.nodes.items[0].fixture.as_ref().unwrap().shape().clone();
        let changed = current(&tiles);
        assert_ne!(changed, shape);
        tiles.history(false);
        assert_eq!(current(&tiles), shape);
        tiles.history(true);
        assert_eq!(current(&tiles), changed);
        tiles.save().unwrap();
        assert_eq!(current(&setup(&path).0), changed);
    }
    #[test]
    fn rectangle() {
        roundtrip(Rectangle(Vec2::ONE))
    }
    #[test]
    fn circle() {
        roundtrip(Circle(1.))
    }
    #[test]
    fn capsule() {
        roundtrip(Capsule {
            radius: 0.5,
            half_segment: 1.,
        })
    }
    #[test]
    fn segment() {
        roundtrip(Segment([Vec2::NEG_X, Vec2::X]))
    }
    #[test]
    fn convex() {
        roundtrip(ConvexPolygon(vec![Vec2::NEG_X, Vec2::X, Vec2::Y]))
    }
    #[test]
    fn concave() {
        roundtrip(ConcavePolygon(vec![
            [Vec2::NEG_X, Vec2::Y],
            [Vec2::Y, Vec2::X],
        ]))
    }
    #[test]
    fn sprite_pixel_matches_runtime() {
        use amper_2d::*;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.json");
        let mut sprite = Sprite2D::new(Vec2::ZERO, Vec2::new(2., 1.)).flipped(true, false);
        sprite.tint = [0.5, 1., 1., 1.];
        sprite.pivot = Vec2::new(-4., 0.5);
        let scene = Scene2D {
            nodes: vec![Node2D {
                transform: Transform2D::from_position(Vec2::new(24., 24.5)),
                animation: Some(AnimatedSprite2D {
                    sprite,
                    columns: 2,
                    frames: 2,
                    fps: 1.,
                    looping: true,
                }),
                ..Default::default()
            }],
        };
        std::fs::write(&path, scene.to_json().unwrap()).unwrap();
        let (mut tiles, mut tree) = setup(&path);
        tiles.scene_atlas = Some(Atlas {
            width: 4,
            height: 1,
            bytes: vec![0, 0, 0, 255, 0, 0, 0, 255, 0, 255, 0, 255, 200, 0, 0, 255],
        });
        tiles.nodes.selected = None;
        let mut cx = PanelCx {
            resource_bounds: None,
            scene: &mut tree,
            editor: &mut Default::default(),
            frame: &mut Default::default(),
            cursor: None,
            pressed: false,
            held: false,
            released: false,
            focused: &mut false,
            keys: &[],
            wheel: 0.,
        };
        tiles.canvas(
            &mut cx,
            Bounds {
                x: 0.,
                y: 0.,
                width: 170.,
                height: 152.,
            },
            1000,
        );
        let mut runtime = Canvas::new(Vec2::splat(128.));
        runtime.layer(Default::default()).scene(&scene, 1.);
        let (corners, uv, tint) = runtime.sprite_quads().next().unwrap();
        assert_eq!(uv, [Vec2::new(4., 0.), Vec2::new(-2., 1.)]);
        let p = corners[0].round().as_uvec2();
        let index = ((p.y * 128 + p.x) * 4) as usize;
        let bytes = &cx.editor.canvas_image.as_ref().unwrap().1;
        let rendered = render_gpu(&mut runtime, &tiles.scene_atlas.as_ref().unwrap().bytes);
        assert_eq!(&bytes[index..index + 8], &rendered[index..index + 8]);
        assert_eq!(
            &bytes[index..index + 8],
            &[(200. * tint[0]) as u8, 0, 0, 255, 0, 255, 0, 255]
        );
    }

    fn render_gpu(c: &mut amper_2d::Canvas, atlas: &[u8]) -> Vec<u8> {
        use amper_render::wgpu::{
            self,
            util::{DeviceExt, TextureDataOrder},
            *,
        };
        use std::time::Duration;
        let adapter = amper_render::instance::offscreen().unwrap().adapter;
        let (d, q) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            required_limits: Limits::downlevel_webgl2_defaults(),
            ..Default::default()
        }))
        .unwrap();

        let format = TextureFormat::Rgba8Unorm;
        let tex = d
            .create_texture_with_data(
                &q,
                &TextureDescriptor {
                    label: None,
                    size: Extent3d {
                        width: 4,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: TextureDimension::D2,
                    format,
                    usage: TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                TextureDataOrder::LayerMajor,
                atlas,
            )
            .create_view(&Default::default());
        let mut r = amper_2d::Renderer2D::new(&d, format, &tex, &tex);
        let size = Extent3d {
            width: c.viewport.x as u32,
            height: c.viewport.y as u32,
            depth_or_array_layers: 1,
        };
        let output = d.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let mut encoder = d.create_command_encoder(&Default::default());
        let stats = r.draw(
            &d,
            &q,
            &mut encoder,
            &output.create_view(&Default::default()),
            LoadOp::Clear(wgpu::Color {
                r: 0.035,
                g: 0.045,
                b: 0.15,
                a: 1.,
            }),
            c,
        );
        assert!(stats.buffer_bytes <= 4 * 1024 * 1024 + 16384);

        let stride = size.width * 4;
        let buf = d.create_buffer(&BufferDescriptor {
            label: None,
            size: (stride * size.height) as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            output.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buf,
                layout: TexelCopyBufferLayout {
                    bytes_per_row: Some(stride),
                    ..Default::default()
                },
            },
            size,
        );
        let id = q.submit([encoder.finish()]);
        buf.slice(..).map_async(MapMode::Read, |r| r.unwrap());
        d.poll(PollType::Wait {
            submission_index: Some(id),
            timeout: Some(Duration::from_secs(15)),
        })
        .unwrap();

        buf.slice(..).get_mapped_range().unwrap().to_vec()
    }
}

#[test]
fn round6_nested_2d_refuses_frame_conversion() {
    let mut scene: amper_2d::Scene2D = serde_json::from_str(
        r#"{"nodes":[{"transform":{"position":[3,4]},"children":[{"name":"leaf"}]}]}"#,
    )
    .unwrap();
    let mut nodes = Nodes::default();
    nodes.add(scene.nodes.remove(0), 0, None);
    let id = nodes.items[1].id.clone();
    let mut tree = Tree {
        nodes: Rc::new(RefCell::new(nodes)),
        path: PathBuf::new(),
    };
    let before = tree.nodes.borrow().world(1);
    assert!(
        tree.switched_transform(&id)
            .unwrap_err()
            .to_string()
            .contains("fixed")
    );
    let mut row = tree.read(&id).unwrap();
    row.local = true;
    assert!(tree.apply(&id, row).is_err());
    assert_eq!(tree.nodes.borrow().world(1), before);
}
