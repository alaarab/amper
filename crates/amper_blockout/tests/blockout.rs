use amper_blockout::*;
use glam::{Vec2, Vec3};
fn cube() -> Solid {
    Solid::new(Shape::Box(Vec3::splat(2.)))
}
fn volume(mesh: &Mesh) -> f32 {
    mesh.triangles
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| mesh.vertices[i as usize]);
            a.dot(b.cross(c)) / 6.
        })
        .sum()
}
#[test]
fn golden_boxes() {
    let m = cube().bake();
    assert_eq!((m.vertices.len(), m.triangles.len()), (8, 12));
    for (op, expected) in [
        (Operation::Union, 12.),
        (Operation::Subtract, 4.),
        (Operation::Intersect, 4.),
    ] {
        let mut root = cube();
        let mut cut = cube();
        cut.position.x = 1.;
        cut.material = 7;
        root.children.push((op, cut));
        let mesh = root.bake();
        assert!((volume(&mesh) - expected).abs() < 1e-4);
        assert!(mesh.materials.contains(&7));
        assert!(
            mesh.collision()
                .unwrap()
                .build()
                .shape()
                .as_trimesh()
                .is_some()
        );
    }
}
#[test]
fn nested_cut() {
    let mut outer = cube();
    let mut middle = Solid::new(Shape::Box(Vec3::ONE));
    middle.children.push((
        Operation::Subtract,
        Solid::new(Shape::Box(Vec3::splat(0.5))),
    ));
    outer.children.push((Operation::Subtract, middle));
    assert!((volume(&outer.bake()) - 7.125).abs() < 1e-4)
}
#[test]
fn curved_solids() {
    for (shape, v) in [
        (Shape::Sphere(1.), 4.19),
        (
            Shape::Cylinder {
                radius: 1.,
                height: 1.,
            },
            std::f32::consts::PI,
        ),
        (
            Shape::Torus {
                major: 2.,
                minor: 0.5,
            },
            9.87,
        ),
    ] {
        let actual = volume(&Solid::new(shape).bake());
        assert!((actual - v).abs() < 0.08 * v, "{actual}");
    }
}
#[test]
fn stable_grid() {
    let lib = MeshLibrary::from_scene([("wall".into(), cube())]);
    let mut g = GridMap::default();
    let dirty = g.fill(
        [1, 0, 0],
        [-1, 0, 0],
        Some(Tile {
            item: "wall".into(),
            quarter_turns: 1,
            face: 0,
        }),
    );
    assert_eq!(dirty.len(), 2);
    let text = serde_json::to_string_pretty(&g).unwrap();
    let copy: GridMap = serde_json::from_str(&text).unwrap();
    assert_eq!(text, serde_json::to_string_pretty(&copy).unwrap());
    assert_eq!(copy.chunks(&lib, None).len(), 2);
    let dirty = g.fill([-1, 0, 0], [-1, 0, 0], None);
    assert!(g.chunks(&lib, Some(&dirty)).is_empty())
}
#[test]
fn distance_and_sweep() {
    let point = |z| Point {
        position: Vec3::Z * z,
        incoming: Vec3::ZERO,
        outgoing: Vec3::ZERO,
    };
    let path = Path3D {
        curve: Curve3D(vec![point(0.), point(0.), point(5.)]),
        origin: Vec3::X,
    };
    let b = path.bake(16);
    assert_eq!(b.length(), 5.);
    assert_eq!(
        PathFollow {
            distance: -1.,
            looping: true
        }
        .pose(&b)
        .unwrap()
        .0,
        Vec3::new(1., 0., 4.)
    );
    assert_eq!(b.sample(10.), Some(Vec3::new(1., 0., 5.)));
    let mesh = Solid::new(Shape::Sweep {
        profile: vec![Vec2::ZERO, Vec2::X, Vec2::ONE, Vec2::Y],
        path,
        steps: 8,
    })
    .bake();
    assert!((volume(&mesh) - 5.).abs() < 1e-4)
}
#[test]
fn doorway_edges_are_paired() {
    let scene = Blockout::default();
    let mesh = scene.root.bake();
    let mut edges = std::collections::BTreeMap::new();
    for [a, b, c] in mesh.triangles {
        for (i, j) in [(a, b), (b, c), (c, a)] {
            *edges.entry((i.min(j), i.max(j))).or_insert(0) += 1;
        }
    }
    assert!(edges.values().all(|n| *n == 2), "{edges:?}");
}
#[test]
fn scene_roundtrip() {
    let mut scene = Blockout {
        road: true,
        ..Default::default()
    };
    for pipe in [false, true] {
        scene.pipe = pipe;
        let text = serde_json::to_string(&scene).unwrap();
        let loaded: Blockout = serde_json::from_str(&text).unwrap();
        assert_eq!(text, serde_json::to_string(&loaded).unwrap());
        let mesh = loaded.sweep();
        assert!(mesh.valid() && !mesh.triangles.is_empty());
    }
}
#[test]
fn mesh_surfaces_survive_import() {
    let mut mesh = cube().bake();
    mesh.materials[0] = 19;
    let baked = Solid::new(Shape::Mesh(mesh)).bake();
    assert_eq!(baked.materials[0], 19);
}
#[test]
fn closed_sweep_has_no_caps() {
    let scene = Blockout {
        closed: true,
        road: true,
        ..Default::default()
    };
    let curve = scene.route().bake(32);
    assert_eq!(curve.sample(0.), curve.sample(curve.length()));
    let mesh = scene.sweep();
    assert_eq!(mesh.triangles.len(), 3 * 32 * 8);
    assert!(mesh.valid());
}
#[test]
fn collision_spans_all_chunks() {
    let scene = Blockout::default();
    let world = scene.collision_world();
    assert_eq!(
        world.colliders.len(),
        1 + scene.grid.chunks(&scene.library, None).len()
    );
    let text = serde_json::to_string(&scene.collisions()).unwrap();
    let reload: CollisionScene = serde_json::from_str(&text).unwrap();
    assert_eq!(world.colliders.len(), reload.world().colliders.len());
}
#[test]
fn spatial_loop_returns_to_same_frame() {
    let mut scene = Blockout {
        closed: true,
        ..Default::default()
    };
    scene.path.curve.0[1].position.y = 3.;
    let path = scene.route().bake(64);
    let pose = |distance| {
        PathFollow {
            distance,
            looping: false,
        }
        .pose(&path)
        .unwrap()
    };
    let (p, q) = pose(0.);
    let (end, r) = pose(path.length());
    assert_eq!(p, end);
    assert!(q.dot(r).abs() > 0.99999);
    let step = path.length() / 200.;
    for i in 1..=200 {
        let (a, _) = pose(step * (i - 1) as f32);
        let (b, rot) = pose(step * i as f32);
        assert!(rot.is_normalized() && a.distance(b) <= step + 1e-4)
    }
}

#[test]
fn all_orthogonal_placements_are_distinct() {
    let mut seen = std::collections::BTreeSet::new();
    for face in 0..6 {
        for turn in 0..4 {
            let basis = orientation(face, turn);
            assert!(seen.insert(Vec3::AXES.map(|v| (basis * v).round().as_ivec3().to_array())));
        }
    }
}
#[test]
fn split_mesh_interpolates_uv_seams() {
    let mut m = cube().bake();
    for (tri, attr) in m.triangles.iter().zip(&mut m.corners) {
        for i in 0..3 {
            attr[i].uv = m.vertices[tri[i] as usize].truncate() * 3.;
        }
    }
    let mut root = Solid::new(Shape::Mesh(m));
    let mut cut = cube();
    cut.material = 1;
    cut.position.x = 1.;
    root.children.push((Operation::Subtract, cut));
    let baked = root.bake();
    assert!(baked.valid());
    for (i, t) in baked.triangles.iter().enumerate() {
        if baked.materials[i] == 0 {
            for (attr, &id) in baked.corners[i].iter().zip(t) {
                assert!(
                    attr.uv
                        .distance(baked.vertices[id as usize].truncate() * 3.)
                        < 1e-4
                );
            }
        }
    }
}
#[test]
fn tint_keeps_material_and_texture_reference() {
    let mut mesh = cube().bake();
    mesh.materials.fill(4);
    mesh.resources.insert(
        4,
        MaterialRef {
            file: "walls.glb".into(),
            index: 7,
            color: [1.; 4],
        },
    );
    let mut root = Solid::new(Shape::Mesh(mesh));
    root.material = 2;
    let baked = root.bake();
    let material = &baked.resources[&baked.materials[0]];
    assert_eq!(material.index, 7);
    assert_eq!(material.color, [1., 0.6, 0.3, 1.]);
}
