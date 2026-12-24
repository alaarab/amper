//! Static tile collisions, batched per streamed region.
use super::{
    Shape2D, World,
    rapier::prelude::{Group, InteractionGroups, RigidBodyBuilder, RigidBodyHandle},
};
use amper_2d::{
    Vec2,
    tilemap::{Cell, Layer, TileSet},
};

impl World {
    /// Install one fixed body. Remove it with remove_body when the region unloads.
    /// Vertices are pixels relative to the cell center. Validate before mutating the world.
    pub fn attach_tiles(
        &mut self,
        layer: &Layer,
        set: &TileSet,
        lo: Cell,
        hi: Cell,
        ppm: f32,
    ) -> Result<Option<RigidBodyHandle>, &'static str> {
        if !ppm.is_finite() || ppm <= 0. {
            return Err("invalid pixels per metre");
        }
        if layer.disable_collision {
            return Ok(None);
        }
        let size = Vec2::from_array(set.size.map(|n| n as f32));
        let transform = layer.node.transform.affine();
        // The physics hook evaluates platform normals in collider space.
        let angle = layer.node.transform.rotation;
        let unrotate = amper_2d::Affine2::from_angle(-angle);
        let mut shapes = Vec::new();
        let mut error = None;
        layer.visit(lo, hi, |p, id| {
            let Some(tile) = set.tiles.get(&id) else {
                error = Some("missing tile");
                return;
            };
            let center = Vec2::from_array(set.grid.center(p)) * size;
            for (i, polygon) in tile.collision.iter().enumerate() {
                let points = polygon
                    .iter()
                    .map(|&v| {
                        unrotate.transform_point2(
                            transform.transform_point2(center + Vec2::from_array(v)),
                        ) / ppm
                    })
                    .collect();
                match Shape2D::ConvexPolygon(points).builder() {
                    Ok(mut shape) => {
                        if let Some([a, b]) = tile.groups {
                            shape = shape.collision_groups(InteractionGroups::new(
                                Group::from_bits_truncate(a),
                                Group::from_bits_truncate(b),
                            ))
                        }
                        if let Some([f, r]) = tile.material {
                            shape = shape.friction(f).restitution(r)
                        }
                        let one_way = tile.one_way || tile.one_way_polygons.contains(&i);
                        shapes.push((shape.rotation(angle), one_way))
                    }
                    Err(e) => error = Some(e),
                }
            }
        });
        if let Some(e) = error {
            return Err(e);
        }
        if shapes.is_empty() {
            return Ok(None);
        }
        let body = self.bodies.insert(RigidBodyBuilder::fixed());
        for (shape, one_way) in shapes {
            let h = self.attach(body, shape);
            self.set_one_way(h, one_way);
        }
        self.sync_queries();
        Ok(Some(body))
    }
}
#[test]
fn tilemap_transformed_collision() {
    let mut layer = Layer::default();
    layer.node.transform.position = Vec2::new(16., 32.);
    layer.set([-1, 0], Some(1));
    let mut set = TileSet {
        size: [16; 2],
        ..Default::default()
    };
    set.tiles.insert(
        1,
        amper_2d::tilemap::Tile {
            collision: vec![vec![[-8., -8.], [8., -8.], [8., 8.], [-8., 8.]]],
            ..Default::default()
        },
    );
    let mut world = World::new();
    let body = world
        .attach_tiles(&layer, &set, [-1, 0], [0, 1], 16.)
        .unwrap()
        .unwrap();
    let bounds = world.colliders[world.bodies[body].colliders()[0]].compute_aabb();
    assert_eq!((bounds.mins.x, bounds.maxs.y), (-0.5, 2.5));
    world.remove_body(body);
    assert!(world.colliders.is_empty());
}

#[test]
fn one_polygon_of_a_tile_is_one_way() {
    use super::{Body2D, CharacterBody2D, rapier::prelude::*};
    // A thin ledge over the left cell half and a solid block in the right half.
    let tile: amper_2d::tilemap::Tile = serde_json::from_str(
        r#"{"atlas":0,"region":[0,0,16,16],"one_way_polygons":[0],"collision":[
            [[-8,-8],[0,-8],[0,-6],[-8,-6]],[[0,-8],[8,-8],[8,8],[0,8]]]}"#,
    )
    .unwrap();
    let mut set = TileSet {
        size: [16; 2],
        ..Default::default()
    };
    set.tiles.insert(1, tile);
    let mut layer = Layer::default();
    layer.set([0, 0], Some(1));
    let mut world = World::new();
    world
        .attach_tiles(&layer, &set, [0, 0], [1, 1], 16.)
        .unwrap()
        .unwrap();
    // Jump from below each half. The tile is centred on the origin, one metre wide.
    let ends = [-0.25, 0.25].map(|x| {
        let (body, collider) = world.spawn(
            Body2D::CharacterBody2D,
            Isometry::translation(x, 1.5),
            ColliderBuilder::ball(0.1),
        );
        world.sync_queries();
        let mut player = CharacterBody2D::new(collider);
        for _ in 0..30 {
            player.velocity = vector![0., -6.];
            player.move_and_slide(&mut world, |_| {}).unwrap();
            world.step(&mut Vec::new());
        }
        world.bodies[body].translation().y
    });
    assert!(ends[0] < -0.5 && ends[1] > 0.5, "{ends:?}");
}

/// Tracks fixed bodies for a live layer. Edit through this handle to refresh
/// collision for each changed cell and all retiled neighbors before returning.
pub struct TileCollisions<'a> {
    layer: &'a mut Layer,
    set: &'a TileSet,
    ppm: f32,
    bodies: std::collections::BTreeMap<Cell, Option<RigidBodyHandle>>,
}
impl<'a> TileCollisions<'a> {
    /// Borrows a layer and tile library with no chunks loaded. Loading requires finite positive pixels per metre.
    pub fn new(layer: &'a mut Layer, set: &'a TileSet, ppm: f32) -> Self {
        Self {
            layer,
            set,
            ppm,
            bodies: Default::default(),
        }
    }
    /// Provides read access to the current painted cells, including unloaded regions.
    pub fn layer(&self) -> &Layer {
        self.layer
    }
    /// Load one 32 by 32 chunk, using chunk coordinates.
    pub fn load(&mut self, world: &mut World, chunk: Cell) -> Result<(), &'static str> {
        let body = self.build(world, chunk)?;
        self.unload(world, chunk);
        self.bodies.insert(chunk, body);
        Ok(())
    }
    fn build(
        &self,
        world: &mut World,
        chunk: Cell,
    ) -> Result<Option<RigidBodyHandle>, &'static str> {
        let [x, y] = chunk.map(|v| v.checked_mul(32).and_then(|v| v.checked_add(32)));
        let hi = [
            x.ok_or("chunk out of range")?,
            y.ok_or("chunk out of range")?,
        ];
        world.attach_tiles(self.layer, self.set, hi.map(|v| v - 32), hi, self.ppm)
    }
    /// Removes the fixed body for a 32×32 chunk by chunk coordinates, preserving painted cells.
    pub fn unload(&mut self, world: &mut World, chunk: Cell) {
        if let Some(Some(h)) = self.bodies.remove(&chunk) {
            world.remove_body(h);
        }
    }
    /// Paints or erases a cell, retiles neighbors and rebuilds affected loaded chunks.
    ///
    /// # Errors
    /// Rejects unknown tiles and rolls back edits if replacement collision geometry cannot be built.
    pub fn paint(
        &mut self,
        world: &mut World,
        cell: Cell,
        tile: Option<u32>,
    ) -> Result<(), &'static str> {
        if tile.is_some_and(|id| !self.set.tiles.contains_key(&id)) {
            return Err("missing tile");
        }
        let mut before = vec![(cell, self.layer.get(cell))];
        let path = self.layer.paths.get(&cell).copied();
        self.layer.set(cell, tile);
        self.layer
            .retile(self.set, [cell], |p, v| before.push((p, v)));
        let chunks = before
            .iter()
            .map(|(p, _)| p.map(|v| v.div_euclid(32)))
            .collect::<std::collections::BTreeSet<_>>();
        let mut fresh = Vec::new();
        for chunk in chunks {
            if !self.bodies.contains_key(&chunk) {
                continue;
            }
            match self.build(world, chunk) {
                Ok(body) => fresh.push((chunk, body)),
                Err(error) => {
                    for (_, body) in fresh {
                        if let Some(h) = body {
                            world.remove_body(h);
                        }
                    }
                    for (p, v) in before.into_iter().rev() {
                        let mask = if p == cell {
                            path
                        } else {
                            self.layer.paths.get(&p).copied()
                        };
                        self.layer.set(p, v);
                        if let Some(mask) = mask {
                            self.layer.paths.insert(p, mask);
                        }
                    }
                    return Err(error);
                }
            }
        }
        for (chunk, body) in fresh {
            self.unload(world, chunk);
            self.bodies.insert(chunk, body);
        }
        Ok(())
    }
}

#[test]
fn live_collision_crosses_chunk_boundary() {
    use amper_2d::tilemap::{TerrainSet, Tile};
    let mut layer = Layer::default();
    let mut set = TileSet {
        size: [16; 2],
        ..Default::default()
    };
    set.tiles.insert(1, Tile::default());
    set.tiles.insert(
        2,
        Tile {
            collision: vec![vec![[-8., -8.], [8., -8.], [8., 8.], [-8., 8.]]],
            ..Default::default()
        },
    );
    set.terrains.insert(
        "path".into(),
        TerrainSet {
            fallback: 1,
            variants: [(1, 2)].into(),
            ..Default::default()
        },
    );
    let mut world = World::new();
    let mut live = TileCollisions::new(&mut layer, &set, 16.);
    live.load(&mut world, [0, 0]).unwrap();
    live.load(&mut world, [1, 0]).unwrap();
    live.paint(&mut world, [31, 0], Some(1)).unwrap();
    live.paint(&mut world, [32, 0], Some(1)).unwrap();
    assert_eq!(world.colliders.len(), 1);
    live.paint(&mut world, [32, 0], None).unwrap();
    assert!(world.colliders.is_empty());
    assert!(live.paint(&mut world, [32, 0], Some(99)).is_err());
    assert_eq!(live.layer().get([32, 0]), None);
    live.unload(&mut world, [0, 0]);
    live.paint(&mut world, [32, 0], Some(1)).unwrap();
    assert!(world.colliders.is_empty());
    live.load(&mut world, [0, 0]).unwrap();
    assert_eq!(world.colliders.len(), 1);
}

#[test]
fn failed_rebuild_restores_path() {
    use amper_2d::tilemap::Tile;
    let mut layer = Layer::default();
    layer.set([0, 0], Some(1));
    layer.paths.insert([0, 0], 3);
    let mut set = TileSet {
        size: [16; 2],
        ..Default::default()
    };
    set.tiles.insert(1, Tile::default());
    set.tiles.insert(
        2,
        Tile {
            collision: vec![vec![[0., 0.]]],
            ..Default::default()
        },
    );
    let mut world = World::new();
    let mut live = TileCollisions::new(&mut layer, &set, 16.);
    live.load(&mut world, [0, 0]).unwrap();
    assert!(live.paint(&mut world, [0, 0], Some(2)).is_err());
    assert_eq!(live.layer().get([0, 0]), Some(1));
    assert_eq!(live.layer().paths[&[0, 0]], 3);
}
