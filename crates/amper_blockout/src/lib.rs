//! Editable solids, sparse tile maps and distance-parametrized cubic paths.
mod bsp;
mod path;
mod solid;
mod surface;
use amper_physics::rapier::prelude::ColliderBuilder;
use glam::{Quat, Vec3};
pub use path::*;
use serde::{Deserialize, Serialize};
pub use solid::*;
use std::collections::{BTreeMap, BTreeSet};
pub use surface::{Corner, MaterialRef};

#[derive(Clone, Default, Debug, Serialize, Deserialize, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    /// One surface ID per triangle.
    pub materials: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub corners: Vec<[Corner; 3]>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resources: BTreeMap<u32, MaterialRef>,
}
impl Mesh {
    pub fn valid(&self) -> bool {
        (self.corners.is_empty() || self.corners.len() == self.triangles.len())
            && self.vertices.iter().all(|v| v.is_finite())
            && self.materials.len() == self.triangles.len()
            && self.triangles.iter().all(|t| {
                t.iter().all(|&i| (i as usize) < self.vertices.len())
                    && t[0] != t[1]
                    && t[1] != t[2]
                    && t[0] != t[2]
            })
    }
    pub fn collision(&self) -> Option<ColliderBuilder> {
        (self.valid() && !self.triangles.is_empty()).then(|| {
            ColliderBuilder::trimesh(
                self.vertices.iter().map(|v| v.to_array().into()).collect(),
                self.triangles.clone(),
            )
        })
    }
    pub fn append(&mut self, other: &Self, rotation: Quat, offset: Vec3) {
        let base = self.vertices.len() as u32;
        self.vertices
            .extend(other.vertices.iter().map(|v| rotation * *v + offset));
        self.triangles
            .extend(other.triangles.iter().map(|t| t.map(|i| i + base)));
        self.materials.extend_from_slice(&other.materials);
        self.resources.extend(other.resources.clone());
        if self.corners.len() + other.corners.len() == self.triangles.len() {
            self.corners.extend(other.corners.iter().map(|tri| {
                tri.map(|v| Corner {
                    normal: rotation * v.normal,
                    uv: v.uv,
                })
            }));
        } else {
            self.corners.clear()
        }
    }
}
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct MeshLibrary(pub BTreeMap<String, Mesh>);
impl MeshLibrary {
    pub fn from_scene(nodes: impl IntoIterator<Item = (String, Solid)>) -> Self {
        Self(
            nodes
                .into_iter()
                .map(|(name, node)| (name, node.bake()))
                .collect(),
        )
    }
}
pub type Cell = [i32; 3];
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Tile {
    pub item: String,
    pub quarter_turns: u8,
    #[serde(default)]
    pub face: u8,
}
#[derive(Clone, Default, PartialEq, Debug)]
pub struct GridMap(BTreeMap<Cell, Tile>);
impl Serialize for GridMap {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(&self.0)
    }
}
impl<'de> Deserialize<'de> for GridMap {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let rows = Vec::<(Cell, Tile)>::deserialize(d)?;
        let mut map = BTreeMap::new();
        for (key, value) in rows {
            if map.insert(key, value).is_some() {
                return Err(serde::de::Error::custom("duplicate cell"));
            }
        }
        Ok(Self(map))
    }
}
fn chunk(p: Cell) -> Cell {
    p.map(|x| x.div_euclid(16))
}
impl GridMap {
    pub fn cells(&self) -> &BTreeMap<Cell, Tile> {
        &self.0
    }
    /// Inclusive corners in either order. Returns chunks to replace, including emptied chunks.
    pub fn fill(&mut self, a: Cell, b: Cell, tile: Option<Tile>) -> BTreeSet<Cell> {
        let mut dirty = BTreeSet::new();
        let range = |i: usize| a[i].min(b[i])..=a[i].max(b[i]);
        for x in range(0) {
            for y in range(1) {
                for z in range(2) {
                    let p = [x, y, z];
                    if self.0.get(&p) == tile.as_ref() {
                        continue;
                    }
                    if let Some(t) = &tile {
                        self.0.insert(p, t.clone());
                    } else {
                        self.0.remove(&p);
                    }
                    dirty.insert(chunk(p));
                }
            }
        }
        dirty
    }
    pub fn chunks(
        &self,
        lib: &MeshLibrary,
        dirty: Option<&BTreeSet<Cell>>,
    ) -> BTreeMap<Cell, Mesh> {
        let mut out = BTreeMap::<Cell, Mesh>::new();
        let mut add = |p: Cell, t: &Tile| {
            let key = chunk(p);
            if let Some(mesh) = lib.0.get(&t.item) {
                out.entry(key).or_default().append(
                    mesh,
                    orientation(t.face, t.quarter_turns),
                    Vec3::from_array(p.map(|n| n as f32)),
                );
            }
        };
        if let Some(keys) = dirty.filter(|keys| keys.len().saturating_mul(256) < self.0.len()) {
            for &key in keys {
                let [Some(x), Some(y), Some(z)] = key.map(|k| k.checked_mul(16)) else {
                    continue;
                };
                for a in x..=x + 15 {
                    for b in y..=y + 15 {
                        for (&p, t) in self.0.range([a, b, z]..=[a, b, z + 15]) {
                            add(p, t)
                        }
                    }
                }
            }
        } else {
            for (&p, t) in &self.0 {
                if dirty.is_none_or(|set| set.contains(&chunk(p))) {
                    add(p, t)
                }
            }
        }
        out
    }
}

/// Editable scene saved by the blockout workspace.
#[derive(Clone, Serialize, Deserialize)]
pub struct Blockout {
    pub root: Solid,
    pub library: MeshLibrary,
    pub grid: GridMap,
    pub path: Path3D,
    pub road: bool,
    #[serde(default)]
    pub pipe: bool,
    #[serde(default)]
    pub follower: PathFollow,
    #[serde(default)]
    pub closed: bool,
}
impl Default for Blockout {
    fn default() -> Self {
        let mut root = Solid::new(Shape::Box(Vec3::new(4., 3., 1.)));
        root.position = Vec3::new(0., 1., -2.);
        let mut door = Solid::new(Shape::Box(Vec3::new(1.5, 2.5, 2.)));
        door.position.y = -0.5;
        door.material = 1;
        root.children.push((Operation::Subtract, door));
        let mut library = MeshLibrary::from_scene([
            (
                "Slab".into(),
                Solid::new(Shape::Box(Vec3::new(1., 0.2, 1.))),
            ),
            (
                "Pillar".into(),
                Solid::new(Shape::Cylinder {
                    radius: 0.4,
                    height: 1.,
                }),
            ),
            ("Block".into(), Solid::new(Shape::Box(Vec3::ONE))),
        ]);
        for (i, m) in library.0.values_mut().enumerate() {
            m.materials.fill(i as u32 + 1)
        }
        let point = |x, z| Point {
            position: Vec3::new(x, 0.12, z),
            incoming: -Vec3::X,
            outgoing: Vec3::X,
        };
        let path = Path3D {
            curve: Curve3D(vec![point(-4., 1.), point(0., 2.), point(4., 0.)]),
            origin: Vec3::ZERO,
        };
        let mut grid = GridMap::default();
        grid.fill(
            [-3, -1, -3],
            [3, -1, 2],
            Some(Tile {
                item: "Block".into(),
                quarter_turns: 0,
                face: 0,
            }),
        );
        Self {
            root,
            library,
            path,
            grid,
            road: false,
            pipe: false,
            follower: PathFollow::default(),
            closed: false,
        }
    }
}
impl Blockout {
    pub fn route(&self) -> Path3D {
        let mut route = self.path.clone();
        if self.closed && route.curve.0.len() > 2 {
            route.curve.0.push(route.curve.0[0])
        }
        route
    }
    pub fn collisions(&self) -> CollisionScene {
        CollisionScene(
            [self.root.bake(), self.sweep()]
                .into_iter()
                .chain(self.grid.chunks(&self.library, None).into_values())
                .filter(|m| !m.triangles.is_empty())
                .map(|m| CollisionSurface {
                    vertices: m.vertices,
                    triangles: m.triangles,
                    layer: 1,
                    mask: u32::MAX,
                })
                .collect(),
        )
    }
    pub fn collision_world(&self) -> amper_physics::World {
        self.collisions().world()
    }
    pub fn sweep(&self) -> Mesh {
        use glam::Vec2;
        if self.road {
            let mut road = Solid::new(Shape::Sweep {
                profile: if self.pipe {
                    (0..16)
                        .map(|i| Vec2::from_angle(i as f32 * std::f32::consts::TAU / 16.) * 0.18)
                        .collect()
                } else {
                    [[-0.5, -0.05], [0.5, -0.05], [0.5, 0.05], [-0.5, 0.05]]
                        .map(Vec2::from_array)
                        .to_vec()
                },
                path: self.route(),
                steps: 32,
            });
            road.material = 2;
            road.bake()
        } else {
            Mesh::default()
        }
    }
}

/// Six signed work planes and four rotations about their normals.
pub fn orientation(face: u8, turn: u8) -> Quat {
    let right = std::f32::consts::FRAC_PI_2;
    let basis = match face % 6 {
        0 => Quat::IDENTITY,
        1 => Quat::from_rotation_x(right),
        2 => Quat::from_rotation_z(-right),
        3 => Quat::from_rotation_x(std::f32::consts::PI),
        4 => Quat::from_rotation_x(-right),
        _ => Quat::from_rotation_z(right),
    };
    basis * Quat::from_rotation_y(right * f32::from(turn % 4))
}

/// Portable collision resource. Rebuild the physics query cache on the target.
#[derive(Serialize, Deserialize)]
pub struct CollisionScene(pub Vec<CollisionSurface>);
#[derive(Serialize, Deserialize)]
pub struct CollisionSurface {
    pub vertices: Vec<Vec3>,
    pub triangles: Vec<[u32; 3]>,
    pub layer: u32,
    pub mask: u32,
}
impl CollisionScene {
    pub fn world(&self) -> amper_physics::World {
        use amper_physics::rapier::prelude::{Group, InteractionGroups, RigidBodyBuilder};
        let mut world = amper_physics::World::new();
        for surface in &self.0 {
            if surface.triangles.is_empty()
                || surface
                    .triangles
                    .iter()
                    .flatten()
                    .any(|&i| i as usize >= surface.vertices.len())
            {
                continue;
            }
            let collider = ColliderBuilder::trimesh(
                surface
                    .vertices
                    .iter()
                    .map(|v| v.to_array().into())
                    .collect(),
                surface.triangles.clone(),
            )
            .collision_groups(InteractionGroups::new(
                Group::from_bits_retain(surface.layer),
                Group::from_bits_retain(surface.mask),
            ));
            let handle = world.bodies.insert(RigidBodyBuilder::fixed());
            world.attach(handle, collider);
        }
        world.sync_queries();
        world
    }
}
