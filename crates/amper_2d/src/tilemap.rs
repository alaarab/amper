//! Sparse, signed tile coordinates. Bounds are half-open.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
/// Signed grid coordinates before projection into canvas pixels.
pub type Cell = [i32; 2];
/// Numeric key for a tile or atlas in its respective [`TileSet`] table.
pub type Id = u32;
const SIDE: i32 = 32;
#[derive(Default, Clone)]
struct Chunk {
    tiles: BTreeMap<u16, Id>,
}
// All chunks share the same projected lattice, even when every tile differs.
fn lattice(grid: &Grid) -> &'static [Vec2; 1024] {
    static TABLES: [std::sync::OnceLock<[Vec2; 1024]>; 3] =
        [const { std::sync::OnceLock::new() }; 3];
    let index = match grid {
        Grid::Square => 0,
        Grid::Isometric => 1,
        Grid::Hex => 2,
    };
    TABLES[index].get_or_init(|| {
        std::array::from_fn(|i| Vec2::from_array(grid.center(cell([0, 0], i as u16))))
    })
}
/// Projection and adjacency rules shared by a map’s layers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub enum Grid {
    /// Axis-aligned cells with four edge neighbors.
    #[default]
    Square,
    /// Diamond projection with grid axes running along diagonals.
    Isometric,
    /// Pointed hexagons addressed by two axial coordinates.
    Hex,
}
impl Grid {
    /// Edge-sharing offsets in terrain mask bit order, starting at positive grid X (down and right
    /// on isometric grids).
    pub fn neighbors(&self) -> &'static [Cell] {
        match self {
            Self::Hex => &[[1, 0], [0, 1], [-1, 1], [-1, 0], [0, -1], [1, -1]],
            _ => &[[1, 0], [0, 1], [-1, 0], [0, -1]],
        }
    }
    /// Centers in units of tile width and height. Hex coordinates are axial.
    pub fn center(&self, [x, y]: Cell) -> [f32; 2] {
        let (x, y) = (x as f32, y as f32);
        match self {
            Self::Square => [x, y],
            Self::Isometric => [(x - y) * 0.5, (x + y) * 0.5],
            Self::Hex => [x + y * 0.5, y * 0.75],
        }
    }
    /// Finds a cell from projected coordinates measured in tile widths and heights.
    pub fn pick(&self, [x, y]: [f32; 2]) -> Cell {
        let (a, b) = match self {
            Self::Square => (x, y),
            Self::Isometric => (x + y, y - x),
            Self::Hex => (x - y / 1.5, y / 0.75),
        };
        let (mut q, mut r, s) = (
            a.round_ties_even(),
            b.round_ties_even(),
            (-a - b).round_ties_even(),
        );
        if matches!(self, Self::Hex) {
            let (dq, dr, ds) = ((q - a).abs(), (r - b).abs(), (s + a + b).abs());
            if dq > dr && dq > ds {
                q = -s - r
            } else if dr > ds {
                r = -s - q
            }
        }
        [q as i32, r as i32]
    }
}
/// Shared geometry, artwork and terrain rules referenced by painted cells.
#[derive(Default, Serialize, Deserialize)]
pub struct TileSet {
    /// Projection used to position cells and find adjacent terrain.
    pub grid: Grid,
    /// Positive cell width and height in pixels.
    pub size: [u32; 2],
    /// Texture paths keyed by atlas ID.
    pub atlases: BTreeMap<Id, String>,
    /// Artwork and gameplay properties keyed by painted tile ID.
    pub tiles: BTreeMap<Id, Tile>,
    /// Named families of tiles that can connect to one another.
    pub terrains: BTreeMap<String, TerrainSet>,
}
/// Selects which neighbors influence terrain variants. Hex grids always use all six sides.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchMode {
    /// Match the four edge neighbors on a nonhexagonal grid.
    Sides,
    /// Match only the four diagonal neighbors on a nonhexagonal grid.
    Corners,
    /// Match both sides and corners where available.
    #[default]
    Connect,
}
impl MatchMode {
    fn combined(&self) -> bool {
        *self == Self::Connect
    }
    /// Mask of participating neighbor indices, with corners in the high four bits on four-sided grids.
    pub fn bits(self, grid: &Grid) -> u8 {
        match (grid, self) {
            (Grid::Hex, _) => 63,
            (_, Self::Sides) => 15,
            (_, Self::Corners) => 240,
            (_, Self::Connect) => 255,
        }
    }
}
/// Rules that choose artwork for cells of one terrain.
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct TerrainSet {
    /// Neighbor directions considered when matching variants and transitions.
    #[serde(default, skip_serializing_if = "MatchMode::combined")]
    pub mode: MatchMode,
    /// Ordered, highest-priority first. Each key is a neighbor index.
    #[serde(default)]
    pub transitions: Vec<Transition>,
    /// Tile used when no transition or variant matches.
    pub fallback: Id,
    /// Tile IDs keyed by connected neighbor mask, checked after transitions.
    pub variants: BTreeMap<u8, Id>,
}
/// A terrain override for cells without an explicit path mask. Each specified neighbor must be
/// enabled by the match mode and satisfy its condition.
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Transition {
    /// Artwork selected when this rule wins.
    pub tile: Id,
    /// Required terrain name by neighbor index, with the empty string matching an empty cell.
    pub peers: BTreeMap<u8, String>,
}
/// Artwork, collision geometry and custom properties shared by cells with the same ID.
#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Tile {
    /// Optional finite, nonnegative weight for randomized painting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability: Option<f32>,
    /// Optional positive drawing dimensions in pixels, defaulting to the grid cell size.
    #[serde(default)]
    pub visual_size: Option<[u32; 2]>,
    /// Artwork displacement in pixels from the cell center, independent of collision.
    #[serde(default)]
    pub visual_offset: [i32; 2],
    /// Allow passage through the platform from below.
    #[serde(default)]
    pub one_way: bool,
    /// Indices into [`Self::collision`] of the polygons that let bodies pass from below while the
    /// rest of the tile is solid. `one_way` covers all of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub one_way_polygons: Vec<usize>,
    /// Optional collision membership and filter masks, in that order.
    #[serde(default)]
    pub groups: Option<[u32; 2]>,
    /// Optional nonnegative friction and restitution from zero to one.
    #[serde(default)]
    pub material: Option<[f32; 2]>,
    /// Key into [`TileSet::atlases`] for all frames.
    pub atlas: Id,
    /// Base atlas rectangle as left, top, width and height in texels.
    pub region: [u32; 4],
    /// Repeating sequence that replaces the base rectangle during playback.
    #[serde(default)]
    pub animation: Vec<Frame>,
    /// Polygon vertices in local pixels relative to the cell center.
    #[serde(default)]
    pub collision: Vec<Vec<[f32; 2]>>,
    /// Game-defined JSON properties indexed by name.
    #[serde(default)]
    pub data: BTreeMap<String, serde_json::Value>,
}
/// One timed rectangle in a tile’s animation.
#[derive(Clone, Serialize, Deserialize)]
pub struct Frame {
    /// Atlas left, top, width and height in texels.
    pub region: [u32; 4],
    /// Positive display duration in milliseconds.
    pub ms: u32,
}
impl Tile {
    /// Visits the base rectangle followed by each animation rectangle in playback order.
    pub fn regions(&self) -> impl Iterator<Item = [u32; 4]> + '_ {
        std::iter::once(self.region).chain(self.animation.iter().map(|f| f.region))
    }
    /// Samples the repeating sequence at elapsed milliseconds, using the base region for zero total duration.
    pub fn region_at(&self, time: u64) -> [u32; 4] {
        let period = self.animation.iter().map(|f| u64::from(f.ms)).sum::<u64>();
        if period > 0 {
            let mut t = time % period;
            for f in &self.animation {
                if t < u64::from(f.ms) {
                    return f.region;
                }
                t -= u64::from(f.ms);
            }
        }
        self.region
    }
}
/// Sparse layers and reusable patterns backed by one tile library.
#[derive(Default, Serialize, Deserialize)]
pub struct TileMap {
    /// Definitions used to interpret tile IDs across this map.
    pub set: TileSet,
    /// Independently transformed collections of painted cells.
    pub layers: Vec<Layer>,
    /// Named groups of cell offsets and tile IDs for stamping.
    #[serde(default)]
    pub patterns: BTreeMap<String, Vec<(Cell, Id)>>,
    /// Explicit neighbor masks copied alongside clipboard cells.
    #[serde(default, with = "links", skip_serializing_if = "BTreeMap::is_empty")]
    pub clipboard_paths: BTreeMap<Cell, u8>,
}
/// Sparse cell storage with its own drawing and collision settings.
#[derive(Default, Serialize, Deserialize)]
pub struct Layer {
    /// Camera motion multiplier. Omit for ordinary world-space layers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll: Option<Vec2>,
    /// Skip this layer when generating tile colliders.
    #[serde(default)]
    pub disable_collision: bool,
    /// Supplies the layer transform, depth and vertical sorting preference.
    #[serde(default)]
    pub node: crate::Node2D,
    /// Label used to identify this layer in the editor and validation errors.
    pub name: String,
    /// Skip this layer during rendering.
    #[serde(default)]
    pub hidden: bool,
    /// Explicit stroke links. A missing entry uses ordinary terrain adjacency.
    #[serde(default, with = "links", skip_serializing_if = "BTreeMap::is_empty")]
    pub paths: BTreeMap<Cell, u8>,
    #[serde(with = "records")]
    chunks: BTreeMap<Cell, Chunk>,
}
/// Encode sparse path masks as coordinate triples.
mod links {
    use super::*;
    /// Writes each path as X, Y and mask.
    ///
    /// # Errors
    /// Propagates sequence encoding failures.
    pub fn serialize<S: serde::Serializer>(
        paths: &BTreeMap<Cell, u8>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(paths.iter().map(|(&[x, y], &mask)| (x, y, mask)))
    }
    /// Rebuilds path masks by coordinate.
    ///
    /// # Errors
    /// Rejects malformed triples and duplicate cells.
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<Cell, u8>, D::Error> {
        let mut result = BTreeMap::new();
        for (x, y, mask) in Vec::<(i32, i32, u8)>::deserialize(d)? {
            if result.insert([x, y], mask).is_some() {
                return Err(serde::de::Error::custom("duplicate path cell"));
            }
        }
        Ok(result)
    }
}
/// Store occupied cells independently of chunk layout.
mod records {
    use super::*;
    use serde::ser::SerializeSeq;
    /// Writes occupied cells as X, Y and tile ID triples.
    ///
    /// # Errors
    /// Propagates sequence and element encoding failures.
    pub fn serialize<S: serde::Serializer>(
        chunks: &BTreeMap<Cell, Chunk>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut out = s.serialize_seq(None)?;
        for (&base, c) in chunks {
            for (&i, &id) in &c.tiles {
                let [x, y] = cell(base, i);
                out.serialize_element(&(x, y, id))?;
            }
        }
        out.end()
    }
    /// Rebuilds sparse chunks from painted cells.
    ///
    /// # Errors
    /// Rejects malformed records and duplicate coordinates.
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<BTreeMap<Cell, Chunk>, D::Error> {
        struct Cells;
        impl<'de> serde::de::Visitor<'de> for Cells {
            type Value = BTreeMap<Cell, Chunk>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("tile records")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut l = Layer::default();
                while let Some((x, y, id)) = seq.next_element::<(i32, i32, Id)>()? {
                    if l.get([x, y]).is_some() {
                        return Err(serde::de::Error::custom("duplicate tile coordinate"));
                    }
                    l.set([x, y], Some(id));
                }
                Ok(l.chunks)
            }
        }
        d.deserialize_seq(Cells)
    }
}
fn address([x, y]: Cell) -> (Cell, u16) {
    (
        [x.div_euclid(SIDE), y.div_euclid(SIDE)],
        (y.rem_euclid(SIDE) * SIDE + x.rem_euclid(SIDE)) as u16,
    )
}
fn cell([x, y]: Cell, i: u16) -> Cell {
    let i = i32::from(i);
    [x * SIDE + i % SIDE, y * SIDE + i / SIDE]
}
impl Layer {
    /// The camera this layer draws with: a parallax layer moves by its `scroll` factor
    /// around the viewport center, other layers use `camera` unchanged.
    pub fn view(&self, mut camera: Affine2, viewport: Vec2) -> Affine2 {
        if let Some(scroll) = self.scroll {
            let center = viewport * 0.5;
            camera.translation = center + (camera.translation - center) * scroll;
        }
        camera
    }

    /// Looks up a painted tile ID, yielding `None` for an empty cell.
    pub fn get(&self, p: Cell) -> Option<Id> {
        let (key, i) = address(p);
        self.chunks.get(&key)?.tiles.get(&i).copied()
    }
    /// Paints a tile or erases it with `None`, clearing any explicit path mask at this cell.
    pub fn set(&mut self, p: Cell, value: Option<Id>) {
        self.paths.remove(&p);
        self.set_art(p, value);
    }
    fn set_art(&mut self, p: Cell, value: Option<Id>) {
        let (key, i) = address(p);
        if let Some(id) = value {
            let chunk = self.chunks.entry(key).or_default();
            chunk.tiles.insert(i, id);
        } else if let Some(c) = self.chunks.get_mut(&key) {
            c.tiles.remove(&i);
            if c.tiles.is_empty() {
                self.chunks.remove(&key);
            }
        }
    }
    /// Calls the visitor for occupied cells from `lo` inclusive to `hi` exclusive on each axis.
    pub fn visit(&self, lo: Cell, hi: Cell, mut emit: impl FnMut(Cell, Id)) {
        self.visit_chunks(lo, hi, |key, c| {
            for (&i, &id) in &c.tiles {
                let p = cell(key, i);
                if (0..2).all(|k| p[k] >= lo[k] && p[k] < hi[k]) {
                    emit(p, id)
                }
            }
        });
    }
    fn visit_chunks(&self, lo: Cell, hi: Cell, mut draw: impl FnMut(Cell, &Chunk)) {
        if lo[0] >= hi[0] || lo[1] >= hi[1] {
            return;
        }
        let [a, b] = address(lo).0;
        let [u, v] = address(hi.map(|n| n - 1)).0;
        if u - a >= self.chunks.len() as i32 {
            for (&[x, y], chunk) in self.chunks.range([a, b]..=[u, v]) {
                if y >= b && y <= v {
                    draw([x, y], chunk)
                }
            }
        } else {
            for x in a..=u {
                for (&key, c) in self.chunks.range([x, b]..=[x, v]) {
                    draw(key, c)
                }
            }
        }
    }
    /// Recompute only the edited cells and their immediate neighbors.
    pub fn retile(
        &mut self,
        set: &TileSet,
        changed: impl IntoIterator<Item = Cell>,
        mut record: impl FnMut(Cell, Option<Id>),
    ) {
        let mut affected = BTreeSet::new();
        let dirs = set.grid.neighbors();
        let corners = [[1, 1], [-1, 1], [-1, -1], [1, -1]];
        let extra = if dirs.len() == 4
            && set
                .terrains
                .values()
                .any(|t| !t.transitions.is_empty() || t.variants.keys().any(|&m| m > 15))
        {
            &corners[..]
        } else {
            &[]
        };
        for p in changed {
            affected.insert(p);
            affected.extend(dirs.iter().chain(extra).filter_map(|&d| offset(p, d)));
        }
        for p in affected {
            let Some(id) = self.get(p) else { continue };
            let Some(t) = set.terrains.values().find(|t| t.contains(id)) else {
                continue;
            };
            let explicit = self.paths.get(&p).copied();
            let mut mask = 0;
            for (i, &d) in dirs.iter().chain(extra).enumerate() {
                let Some(q) = offset(p, d) else {
                    continue;
                };
                let reciprocal = if dirs.len() == 6 { (i + 3) % 6 } else { i ^ 2 };
                let linked = match (explicit, self.paths.get(&q)) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a & (1 << i) != 0 && b & (1 << reciprocal) != 0,
                    _ => false,
                };
                if linked && self.get(q).is_some_and(|n| t.contains(n)) {
                    mask |= 1 << i;
                }
            }
            let bits = t.mode.bits(&set.grid);
            mask &= bits;
            let transition = t
                .transitions
                .iter()
                .filter(|_| explicit.is_none())
                .find(|rule| {
                    rule.peers.iter().all(|(&index, name)| {
                        if index >= 8 || bits & (1 << index) == 0 {
                            return false;
                        }
                        let Some(&d) = dirs.iter().chain(extra).nth(usize::from(index)) else {
                            return false;
                        };
                        match offset(p, d).and_then(|q| self.get(q)) {
                            Some(id) => set
                                .terrains
                                .get(name)
                                .is_some_and(|other| other.contains(id)),
                            None => name.is_empty(),
                        }
                    })
                });
            let next = *transition
                .map(|rule| &rule.tile)
                .or_else(|| {
                    t.variants.get(&mask).or_else(|| {
                        t.variants
                            .get(&(mask & if dirs.len() == 4 { 15 } else { 63 }))
                    })
                })
                .unwrap_or(&t.fallback);
            if next != id {
                record(p, Some(id));
                self.set_art(p, Some(next));
            }
        }
    }
}
impl TerrainSet {
    fn contains(&self, id: Id) -> bool {
        id == self.fallback
            || self.variants.values().any(|&n| n == id)
            || self.transitions.iter().any(|rule| rule.tile == id)
    }
}
/// Adds a cell displacement, yielding `None` if either coordinate overflows.
pub fn offset([x, y]: Cell, [dx, dy]: Cell) -> Option<Cell> {
    Some([x.checked_add(dx)?, y.checked_add(dy)?])
}

use crate::{Affine2, Vec2};

/// A unit quad centered on the origin, with an atlas rectangle in pixels.
#[derive(Clone, Copy, Debug)]
pub struct TileQuad {
    /// Depth inherited from the layer node for canvas submission.
    pub z: i32,
    /// Whether projected Y breaks ties at this depth.
    pub y_sort: bool,
    /// Maps a centered unit square to the rendered tile’s quadrilateral in viewport pixels.
    pub transform: Affine2,
    /// Texture ID containing the sampled frame.
    pub atlas: Id,
    /// Selected frame’s left, top, width and height in atlas texels.
    pub region: [u32; 4],
}
/// What drawing needs from one tile ID, worked out once per layer and frame instead of for every cell.
#[derive(Clone, Copy)]
struct Art {
    id: Id,
    /// The quad's X and Y edges in viewport pixels.
    edges: [Vec2; 2],
    /// Half of the quad's bounding box in viewport pixels.
    extent: Vec2,
    offset: Vec2,
    atlas: Id,
    region: [u32; 4],
}
/// One slot per low byte of the ID. Two IDs that share a slot replace each other.
struct ArtCache([Option<Art>; 256]);
impl ArtCache {
    fn get(&mut self, set: &TileSet, matrix: glam::Mat2, ms: u64, id: Id) -> Option<Art> {
        let slot = &mut self.0[id as usize % 256];
        if let Some(art) = slot.filter(|art| art.id == id) {
            return Some(art);
        }
        let tile = set.tiles.get(&id)?;
        let visual = Vec2::from_array(tile.visual_size.unwrap_or(set.size).map(|n| n as f32));
        *slot = Some(Art {
            id,
            edges: [matrix.x_axis * visual.x, matrix.y_axis * visual.y],
            extent: (matrix.x_axis.abs() * visual.x + matrix.y_axis.abs() * visual.y) * 0.5,
            offset: Vec2::from_array(tile.visual_offset.map(|n| n as f32)),
            atlas: tile.atlas,
            region: tile.region_at(ms),
        });
        *slot
    }
}
impl TileMap {
    /// Check references before replacing a live map.
    pub fn validate_set(&self) -> Result<(), String> {
        if self.set.size.contains(&0) {
            return Err("Tile dimensions must be positive".into());
        }
        let tiles = &self.set.tiles;
        let mut owners = BTreeMap::new();
        for (name, t) in &self.set.terrains {
            let count = if matches!(self.set.grid, Grid::Hex) {
                6
            } else {
                8
            };
            for rule in &t.transitions {
                if rule.peers.iter().any(|(&index, peer)| {
                    index >= count || (!peer.is_empty() && !self.set.terrains.contains_key(peer))
                }) {
                    return Err(format!("Invalid terrain peer in {name}"));
                }
            }
            for &id in t
                .variants
                .values()
                .chain([&t.fallback])
                .chain(t.transitions.iter().map(|r| &r.tile))
            {
                if !tiles.contains_key(&id) {
                    return Err(format!("Terrain {name} references missing tile {id}"));
                }
                if let Some(previous) = owners.insert(id, name)
                    && previous != name
                {
                    return Err(format!("Tile {id} belongs to both {name} and {previous}"));
                }
            }
        }
        for (&id, tile) in tiles {
            if tile.probability.is_some_and(|v| !v.is_finite() || v < 0.)
                || tile.visual_size.is_some_and(|v| v.contains(&0))
                || tile
                    .material
                    .is_some_and(|[f, r]| !f.is_finite() || f < 0. || !(0.0..=1.0).contains(&r))
            {
                return Err(format!("Tile {id} has invalid dimensions or material"));
            }
            if let Some(i) = tile
                .one_way_polygons
                .iter()
                .find(|i| **i >= tile.collision.len())
            {
                return Err(format!(
                    "Tile {id} has no collision polygon {i} for one_way_polygons"
                ));
            }
            for polygon in &tile.collision {
                let n = polygon.len();
                let mut winding = 0.;
                if n < 3 {
                    return Err(format!("Tile {id} needs at least three vertices"));
                }
                for i in 0..n {
                    let a = Vec2::from_array(polygon[i]);
                    let edge = Vec2::from_array(polygon[(i + 1) % n]) - a;
                    for (j, &v) in polygon.iter().enumerate() {
                        if j == i || j == (i + 1) % n {
                            continue;
                        }
                        let cross = edge.perp_dot(Vec2::from_array(v) - a);
                        if !cross.is_finite() || cross == 0. || winding * cross < 0. {
                            return Err(format!(
                                "Tile {id} needs strictly convex collision polygons"
                            ));
                        }
                        winding = cross.signum();
                    }
                }
            }
            if !self.set.atlases.contains_key(&tile.atlas) {
                return Err(format!("Tile {id} references missing atlas {}", tile.atlas));
            }
            if tile.animation.iter().any(|frame| frame.ms == 0) {
                return Err(format!("Tile {id} has a zero duration frame"));
            }
            for [x, y, w, h] in tile.regions() {
                if w == 0 || h == 0 || x.checked_add(w).is_none() || y.checked_add(h).is_none() {
                    return Err(format!("Tile {id} has an invalid region"));
                }
            }
        }
        Ok(())
    }
    /// Checks the tile set and all layer and pattern references.
    ///
    /// # Errors
    /// Reports the first invalid definition, orphaned path, singular layer transform or missing tile.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_set()?;
        let tiles = &self.set.tiles;
        for layer in &self.layers {
            if layer.paths.keys().any(|&p| layer.get(p).is_none()) {
                return Err(format!(
                    "Layer {} has a path outside its painted cells",
                    layer.name
                ));
            }
            if layer.node.transform.affine().matrix2.determinant() == 0. {
                return Err(format!("Layer {} has a singular transform", layer.name));
            }
            for id in layer.chunks.values().flat_map(|c| c.tiles.values()) {
                if !tiles.contains_key(id) {
                    return Err(format!("Layer {} references missing tile {id}", layer.name));
                }
            }
        }
        for (name, pattern) in &self.patterns {
            if pattern.iter().any(|(_, id)| !tiles.contains_key(id)) {
                return Err(format!("Pattern {name} references a missing tile"));
            }
        }
        Ok(())
    }

    /// Submit to the shared canvas. Supply each source's origin in the packed texture. A tile whose atlas has no
    /// origin is not drawn: see [`Canvas::missing_atlases`](crate::Canvas::missing_atlases).
    /// Low quality (also suitable for WebGL2) uses static artwork.
    pub fn draw(
        &self,
        canvas: &mut crate::Canvas,
        ms: u64,
        origins: &BTreeMap<Id, Vec2>,
        scratch: &mut Vec<TileQuad>,
    ) {
        let view = canvas.camera.view(canvas.viewport, Vec2::ONE);
        let ms = match canvas.preset {
            crate::Preset::Low => 0,
            crate::Preset::Medium => ms / 50 * 50,
            crate::Preset::High => ms,
        };
        scratch.clear();
        self.render(view, canvas.viewport, ms, scratch);
        // Neighbours mostly share an atlas.
        let mut last = None;
        for quad in scratch {
            if last.is_none_or(|(atlas, _)| atlas != quad.atlas) {
                last = Some((quad.atlas, origins.get(&quad.atlas)));
            }
            if let Some((_, Some(origin))) = last {
                quad.submit(canvas, *origin);
            } else if canvas.missing_atlases.insert(quad.atlas) {
                log::warn!(
                    "tiles of atlas {} ({}) are not drawn: no origin was supplied for it",
                    quad.atlas,
                    self.set
                        .atlases
                        .get(&quad.atlas)
                        .map_or("undefined", String::as_str)
                );
            }
        }
    }
    /// Append visible quads in painter order. Reuse the buffer between frames.
    /// The camera maps canvas pixels to viewport pixels.
    pub fn render(&self, camera: Affine2, viewport: Vec2, ms: u64, out: &mut Vec<TileQuad>) {
        self.render_layers(camera, viewport, ms, out, |_, _| {});
    }
    /// Report each visible layer's output range for picking in draw order.
    pub fn render_layers(
        &self,
        camera: Affine2,
        viewport: Vec2,
        ms: u64,
        out: &mut Vec<TileQuad>,
        mut record: impl FnMut(usize, std::ops::Range<usize>),
    ) {
        let size = Vec2::from_array(self.set.size.map(|n| n as f32));
        if size.min_element() <= 0. || viewport.min_element() <= 0. {
            return;
        }
        let padding = self.set.tiles.values().fold(size * 0.5, |max, t| {
            let dims = Vec2::from_array(t.visual_size.unwrap_or(self.set.size).map(|n| n as f32));
            max.max(dims * 0.5 + Vec2::from_array(t.visual_offset.map(|n| n as f32)).abs())
        });
        let mut layers = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.hidden)
            .collect::<Vec<_>>();
        layers.sort_by_key(|(_, layer)| layer.node.z_index);
        for (layer_id, layer) in layers {
            let model = layer.view(camera, viewport) * layer.node.transform.affine();
            if model.matrix2.determinant() == 0. {
                continue;
            }
            let inv = model.inverse();
            let extent =
                model.matrix2.x_axis.abs() * padding.x + model.matrix2.y_axis.abs() * padding.y;
            let mut lo = [i32::MAX; 2];
            let mut hi = [i32::MIN; 2];
            for x in [-extent.x, viewport.x + extent.x] {
                for y in [-extent.y, viewport.y + extent.y] {
                    let p = self
                        .set
                        .grid
                        .pick((inv.transform_point2(Vec2::new(x, y)) / size).to_array());
                    for i in 0..2 {
                        lo[i] = lo[i].min(p[i].saturating_sub(1));
                        hi[i] = hi[i].max(p[i].saturating_add(2));
                    }
                }
            }
            let start = out.len();
            let lattice = lattice(&self.set.grid);
            // For a full, axis-aligned chunk each axis can be sampled independently.
            // Downsample regular grids only. Transformed or overlapping artwork
            // keeps its original geometry and painter order.
            let compact = matches!(self.set.grid, Grid::Square)
                && extent.max_element() < 0.5
                && model.matrix2.x_axis.y == 0.
                && model.matrix2.y_axis.x == 0.
                && self
                    .set
                    .tiles
                    .values()
                    .all(|t| t.visual_offset == [0, 0] && t.visual_size.is_none());
            // A boundary pixel can receive candidates from several chunks.
            // Prefer the nearest centre (the cell covering the sample on a
            // dense grid). Keep isolated cells even when smaller than a pixel.
            // Allocate index pages only where the map touches the screen.
            // Keep source centres in the quads until all candidates have arrived.
            let stride = (viewport.x.ceil() as usize).div_ceil(32);
            let mut pages = if compact && viewport.max_element() <= 8192. {
                vec![None; stride * (viewport.y.ceil() as usize).div_ceil(32)]
            } else {
                Vec::new()
            };
            let mut sparse = BTreeMap::new();
            let mut arts = ArtCache([None; 256]);
            let mut emit = |pos: Vec2, id: Id| {
                let Some(art) = arts.get(&self.set, model.matrix2, ms, id) else {
                    return;
                };
                let center = model.transform_point2(pos * size + art.offset);
                let extent = art.extent;
                if (center + extent).min_element() <= 0.
                    || (center - extent - viewport).max_element() >= 0.
                {
                    return;
                }
                let mut transform = Affine2::from_cols(art.edges[0], art.edges[1], center);
                if compact {
                    let pixel = center
                        .floor()
                        .clamp(Vec2::ZERO, viewport.ceil() - Vec2::ONE);
                    let sample = pixel + Vec2::splat(0.5);
                    let slot = if pages.is_empty() {
                        sparse
                            .entry(pixel.as_ivec2().to_array())
                            .or_insert(u32::MAX)
                    } else {
                        let [x, y] = pixel.as_uvec2().to_array().map(|v| v as usize);
                        let page = pages[y / 32 * stride + x / 32]
                            .get_or_insert_with(|| Box::new([u32::MAX; 1024]));
                        &mut page[(y % 32) * 32 + x % 32]
                    };
                    if *slot != u32::MAX {
                        let quad = &mut out[*slot as usize];
                        if center.distance_squared(sample)
                            < quad.transform.translation.distance_squared(sample)
                        {
                            quad.atlas = art.atlas;
                            quad.region = art.region;
                            quad.transform.translation = center;
                        }
                        return;
                    }
                    *slot = out.len() as u32;
                    transform = Affine2::from_scale_angle_translation(
                        Vec2::new(
                            model.matrix2.x_axis.x.signum(),
                            model.matrix2.y_axis.y.signum(),
                        ),
                        0.,
                        center,
                    );
                }
                out.push(TileQuad {
                    z: layer.node.z_index,
                    y_sort: layer.node.y_sort,
                    transform,
                    atlas: art.atlas,
                    region: art.region,
                });
            };
            layer.visit_chunks(lo, hi, |key, c| {
                let origin = Vec2::from_array(self.set.grid.center(cell(key, 0)));
                if compact && c.tiles.len() == 1024 {
                    let mut samples = [[0u16; 32]; 2];
                    let mut counts = [0; 2];
                    let mut previous = Vec2::splat(f32::NEG_INFINITY);
                    let mut distances = Vec2::splat(f32::INFINITY);
                    for step in 0..32 {
                        let pixel =
                            model.transform_point2((origin + Vec2::splat(step as f32)) * size);
                        let keys = pixel.floor().clamp(Vec2::ZERO, viewport.ceil() - Vec2::ONE);
                        for axis in 0..2 {
                            if pixel[axis] + extent[axis] > 0.
                                && pixel[axis] - extent[axis] < viewport[axis]
                            {
                                let key = keys[axis];
                                let distance = (pixel[axis] - key - 0.5).abs();
                                if key != previous[axis] {
                                    previous[axis] = key;
                                    counts[axis] += 1;
                                    distances[axis] = f32::INFINITY;
                                }
                                if distance < distances[axis] {
                                    samples[axis][counts[axis] - 1] = step;
                                    distances[axis] = distance;
                                }
                            }
                        }
                    }
                    for &y in &samples[1][..counts[1]] {
                        for &x in &samples[0][..counts[0]] {
                            let index = y * 32 + x;
                            emit(origin + lattice[index as usize], c.tiles[&index]);
                        }
                    }
                    return;
                }
                for (&index, &id) in &c.tiles {
                    emit(origin + lattice[index as usize], id)
                }
            });
            if compact {
                for quad in &mut out[start..] {
                    let center = &mut quad.transform.translation;
                    *center = center
                        .floor()
                        .clamp(Vec2::ZERO, viewport.ceil() - Vec2::ONE)
                        + Vec2::splat(0.5);
                }
            }
            record(layer_id, start..out.len());
            if layer.node.y_sort {
                out[start..].sort_by(|a, b| {
                    a.transform
                        .translation
                        .y
                        .total_cmp(&b.transform.translation.y)
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn joins_and_breaks() {
        let mut set = TileSet::default();
        set.terrains.insert(
            "road".into(),
            TerrainSet {
                mode: MatchMode::Connect,
                transitions: vec![],
                fallback: 0,
                variants: (0..16).map(|i| (i, u32::from(i))).collect(),
            },
        );
        let mut l = Layer::default();
        let cells = [[-1, 0], [0, 0], [1, 0], [0, -1], [0, 1]];
        for p in cells {
            l.set(p, Some(0));
        }
        l.retile(&set, cells, |_, _| {});
        assert_eq!(cells.map(|p| l.get(p).unwrap()), [1, 15, 4, 2, 8]);
        l.set([0, 0], None);
        l.retile(&set, [[0, 0]], |_, _| {});
        assert_eq!(
            cells.map(|p| l.get(p)),
            [Some(0), None, Some(0), Some(0), Some(0)]
        );
    }
    #[test]
    fn mixed_terrain_across_chunk_edge() {
        let mut set = TileSet::default();
        set.terrains.insert(
            "water".into(),
            TerrainSet {
                fallback: 2,
                ..Default::default()
            },
        );
        set.terrains.insert(
            "land".into(),
            TerrainSet {
                fallback: 1,
                transitions: vec![Transition {
                    tile: 3,
                    peers: BTreeMap::from([(0, "water".into())]),
                }],
                ..Default::default()
            },
        );
        let mut l = Layer::default();
        l.set([31, 0], Some(1));
        l.set([32, 0], Some(2));
        l.retile(&set, [[32, 0]], |_, _| {});
        assert_eq!(l.get([31, 0]), Some(3));
        l.set([32, 0], None);
        l.retile(&set, [[32, 0]], |_, _| {});
        assert_eq!(l.get([31, 0]), Some(1));
    }
    #[test]
    fn stable_resource() {
        let mut map = TileMap::default();
        let mut layer = Layer::default();
        for p in [[-33, 9], [2, -1], [0, 0]] {
            layer.set(p, Some(1));
        }
        map.layers.push(layer);
        let tile = Tile {
            animation: vec![
                Frame {
                    ms: 80,
                    region: [0; 4],
                },
                Frame {
                    ms: 120,
                    region: [1; 4],
                },
            ],
            collision: vec![vec![[0., 0.], [1., 0.], [1., 1.]]],
            data: BTreeMap::from([("cost".into(), 2.into())]),
            ..Default::default()
        };
        assert_eq!(tile.region_at(280), [1; 4]);
        map.set.tiles.insert(1, tile);
        let s = serde_json::to_string_pretty(&map).unwrap();
        let copy: TileMap = serde_json::from_str(&s).unwrap();
        assert_eq!(s, serde_json::to_string_pretty(&copy).unwrap());
    }
    #[test]
    fn an_atlas_without_an_origin_is_reported() {
        let mut map = TileMap::default();
        map.set.size = [16; 2];
        let mut layer = Layer::default();
        for atlas in [0, 7] {
            let tile = Tile {
                atlas,
                region: [0, 0, 16, 16],
                ..Default::default()
            };
            map.set.tiles.insert(atlas, tile);
            layer.set([atlas as i32, 0], Some(atlas));
        }
        map.layers.push(layer);
        let mut canvas = crate::Canvas::new(Vec2::splat(512.));
        let origins = BTreeMap::from([(0, Vec2::ZERO)]);
        for _ in 0..2 {
            canvas.clear();
            map.draw(&mut canvas, 0, &origins, &mut Vec::new());
            assert_eq!(canvas.missing_atlases().collect::<Vec<_>>(), [7]);
        }
    }
    #[test]
    fn every_cell_draws_its_own_tile() {
        let mut map = TileMap::default();
        map.set.size = [16; 2];
        let mut layer = Layer::default();
        // These IDs share their low byte.
        let ids = [3, 259, 515];
        for (i, id) in ids.into_iter().enumerate() {
            let n = i as u32 + 1;
            map.set.tiles.insert(
                id,
                Tile {
                    atlas: n,
                    visual_size: Some([16 * n; 2]),
                    visual_offset: [i as i32, 0],
                    animation: vec![
                        Frame {
                            region: [n, 0, 8, 8],
                            ms: 100,
                        },
                        Frame {
                            region: [n, 8, 8, 8],
                            ms: 100 * n,
                        },
                    ],
                    ..Default::default()
                },
            );
        }
        for x in 0..9 {
            layer.set([x, 0], Some(ids[x as usize % 3]));
        }
        map.layers.push(layer);
        for ms in [0, 150, 250] {
            let mut out = Vec::new();
            let camera = Affine2::from_translation(Vec2::splat(64.));
            map.render(camera, Vec2::splat(512.), ms, &mut out);
            assert_eq!(out.len(), 9);
            for (x, quad) in out.iter().enumerate() {
                let tile = &map.set.tiles[&ids[x % 3]];
                assert_eq!(quad.atlas, tile.atlas);
                assert_eq!(quad.region, tile.region_at(ms));
                let side = tile.visual_size.unwrap()[0] as f32;
                assert_eq!(quad.transform.matrix2.x_axis, Vec2::new(side, 0.));
                let center = 64. + x as f32 * 16. + (x % 3) as f32;
                assert_eq!(quad.transform.translation, Vec2::new(center, 64.));
            }
        }
    }
    #[test]
    fn distant_tiles_sample_the_cell_nearest_the_pixel_centre() {
        let mut map = TileMap::default();
        map.set.size = [16; 2];
        for id in 0..4 {
            map.set.tiles.insert(
                id,
                Tile {
                    region: [id, 0, 1, 1],
                    ..Default::default()
                },
            );
        }
        let mut layer = Layer::default();
        // Four cells to a pixel, with centres at 1/8, 3/8, 5/8 and 7/8 of it.
        for id in 0..4 {
            layer.set([id, 0], Some(id as Id));
        }
        map.layers.push(layer);
        let camera =
            Affine2::from_scale_angle_translation(Vec2::splat(1. / 64.), 0., Vec2::new(4.125, 4.5));
        let mut out = Vec::new();
        let mut picked = |map: &TileMap| {
            out.clear();
            map.render(camera, Vec2::splat(8.), 0, &mut out);
            assert_eq!(out.len(), 1);
            out[0].region[0]
        };
        // Cells 1 and 2 are equally near, so the first in chunk order wins.
        assert_eq!(picked(&map), 1);
        map.layers[0].set([1, 0], None);
        assert_eq!(picked(&map), 2);
    }
    #[test]
    fn pick_centers() {
        for g in [Grid::Square, Grid::Isometric, Grid::Hex] {
            for p in [[0, 0], [-4, 9], [11, -1]] {
                assert_eq!(p, g.pick(g.center(p)));
            }
        }
    }
    #[test]
    fn terrain_modes() {
        let mut set = TileSet::default();
        set.terrains.insert(
            "road".into(),
            TerrainSet {
                variants: BTreeMap::from([(1, 1), (16, 2), (17, 3)]),
                ..Default::default()
            },
        );
        for (mode, id) in [
            (MatchMode::Sides, 1),
            (MatchMode::Corners, 2),
            (MatchMode::Connect, 3),
        ] {
            set.terrains.get_mut("road").unwrap().mode = mode;
            let mut l = Layer::default();
            for p in [[0, 0], [1, 0], [1, 1]] {
                l.set(p, Some(0));
            }
            l.retile(&set, [[1, 1], [1, 0]], |_, _| {});
            assert_eq!(l.get([0, 0]), Some(id));
        }
    }
    #[test]
    #[ignore = "allocates a 100 million cell layer"]
    #[allow(
        clippy::disallowed_methods,
        reason = "measure elapsed CPU preparation time in this benchmark"
    )]
    fn dense_ten_thousand_square() {
        let mut l = Layer::default();
        let full = Chunk {
            tiles: (0..1024).map(|i| (i, 2)).collect(),
        };
        for x in 0..313 {
            for y in 0..313 {
                let mut chunk = full.clone();
                if x == 312 || y == 312 {
                    chunk
                        .tiles
                        .retain(|&i, _| cell([x, y], i).into_iter().all(|v| v < 10000));
                }
                l.chunks.insert([x, y], chunk);
            }
        }
        assert_eq!(
            l.chunks.values().map(|c| c.tiles.len()).sum::<usize>(),
            100_000_000
        );
        let mut count = 0;
        l.visit([9936; 2], [10000; 2], |_, id| {
            assert_eq!(id, 2);
            count += 1
        });
        assert_eq!(count, 4096);
        let mut map = TileMap::default();
        map.layers.push(l);
        map.set.size = [16; 2];
        map.set.tiles.insert(
            2,
            Tile {
                region: [0, 0, 16, 16],
                ..Default::default()
            },
        );
        let mut out = Vec::new();
        let camera = Affine2::from_translation(Vec2::splat(8. - 9936. * 16.));
        // wall-clock: real time for visible frame preparation on a dense map.
        let start = std::time::Instant::now();
        for _ in 0..100 {
            out.clear();
            map.render(camera, Vec2::splat(1024.), 0, &mut out);
            std::hint::black_box(&out);
        }
        eprintln!(
            "CPU visible frame {:?}, quads {} B, process {}",
            start.elapsed() / 100,
            std::mem::size_of_val(out.as_slice()),
            std::fs::read_to_string("/proc/self/status")
                .unwrap_or_default()
                .lines()
                .find(|l| l.starts_with("VmRSS"))
                .unwrap_or("RSS unavailable")
        );
        assert_eq!(out.len(), 4096);
        assert!(std::mem::size_of_val(out.as_slice()) <= 256 * 1024);
        out.clear();
        let mut canvas = crate::Canvas::new(Vec2::splat(1024.));
        canvas.camera.center = Vec2::splat(9936. * 16. + 504.);
        for preset in [
            crate::Preset::High,
            crate::Preset::Medium,
            crate::Preset::Low,
        ] {
            canvas.clear();
            canvas.preset = preset;
            map.draw(&mut canvas, 0, &BTreeMap::from([(0, Vec2::ZERO)]), &mut out);
            assert_eq!(out.len(), 4096);
            let bytes = canvas.prepare();
            assert_eq!(bytes, 4096 * std::mem::size_of::<crate::canvas::Quad>());
            assert!(bytes <= 1024 * 1024);
            eprintln!("GPU upload {bytes} B");
            assert!((1..=1024 * 1024).contains(&bytes));
        }
        out.clear();
        map.layers[0].set([9999, 9999], None);
        map.render(camera, Vec2::splat(1024.), 0, &mut out);
        assert_eq!(out.len(), 4095);
        out.clear();
        map.set.tiles.insert(1, Tile::default());
        // wall-clock: real time for the fully zoomed out overview.
        let overview = std::time::Instant::now();
        map.render(
            Affine2::from_scale(Vec2::splat(0.0064)),
            Vec2::splat(1024.),
            0,
            &mut out,
        );
        eprintln!("Overview CPU {:?}, {} quads", overview.elapsed(), out.len());
        assert_eq!(out.len(), 1024 * 1024);
        out.clear();
        map.layers[0].set([17, 19], Some(2));
        map.render(
            Affine2::from_scale(Vec2::splat(0.5)),
            Vec2::new(3840., 2160.),
            0,
            &mut out,
        );
        assert!(
            out.iter()
                .any(|q| q.transform.translation == Vec2::new(136., 152.))
        );
        out.clear();
        map.layers[0].hidden = true;
        map.render(camera, Vec2::splat(1024.), 0, &mut out);
        assert!(out.is_empty());
    }
}

#[test]
fn parallax_scales_only_camera_displacement() {
    let mut layer = Layer::default();
    let camera = Affine2::from_scale_angle_translation(Vec2::splat(2.), 0., Vec2::new(120., 70.));
    let size = Vec2::new(400., 200.);
    assert_eq!(layer.view(camera, size), camera);
    layer.scroll = Some(Vec2::new(0.5, 0.));
    let view = layer.view(camera, size);
    assert_eq!(view.translation, Vec2::new(160., 100.));
    assert_eq!(view.matrix2, camera.matrix2);
}

impl TileQuad {
    /// Submit a visible tile relative to its atlas origin in the batch texture.
    pub fn submit(&self, canvas: &mut crate::Canvas, origin: Vec2) {
        let mut painter = canvas.layer(crate::CanvasLayer {
            fixed: true,
            y_sort: self.y_sort,
            ..Default::default()
        });
        painter.z = self.z;
        let [x, y, w, h] = self.region.map(|v| v as f32);
        let mut sprite = crate::Sprite2D::new(origin + Vec2::new(x, y), Vec2::new(w, h));
        sprite.size = Vec2::ONE;
        painter.sprite(self.transform, sprite);
    }
}
