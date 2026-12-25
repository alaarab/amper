//! Batch sprites, shapes and lighting in pixel coordinates.
// Presentation math only, outside deterministic rules.
#![allow(clippy::disallowed_methods)]
use crate::{Affine2, Vec2};
pub use amper_vfx::Particles;
use serde::{Deserialize, Serialize};
/// Red, green, blue and alpha factors, with alpha from zero (transparent) to one (opaque).
pub type Color = [f32; 4];

/// Per-draw limits on visible lights and shadow edges.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// Up to four lights without shadow edges.
    Low,
    /// Up to eight lights and 32 shadow edges.
    Medium,
    /// Up to 16 lights and 128 shadow edges.
    #[default]
    High,
}

/// Maps world pixels into a viewport with optional bounded, smooth tracking.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Camera2D {
    /// World point at the middle of a normally scrolling view before limits apply.
    pub center: Vec2,
    /// Screen pixels per world pixel on each axis. Negative factors flip the view.
    pub zoom: Vec2,
    /// Optional minimum and maximum world corners. An oversized view centers on the constrained axis.
    pub limits: Option<[Vec2; 2]>,
    /// Exponential response rate per second. Zero follows immediately.
    pub smoothing: f32,
    /// Round zoom magnitudes to positive integers and align view translation and drawing anchors to pixels.
    pub pixel_snap: bool,
}
impl Default for Camera2D {
    fn default() -> Self {
        Self {
            center: Vec2::ZERO,
            zoom: Vec2::ONE,
            limits: None,
            smoothing: 0.,
            pixel_snap: false,
        }
    }
}
impl Camera2D {
    /// Tracks a world point over `dt` seconds and applies limits using the viewport size in pixels.
    pub fn follow(&mut self, target: Vec2, dt: f32, viewport: Vec2) {
        let weight = if self.smoothing > 0. {
            1. - (-self.smoothing * dt.max(0.)).exp()
        } else {
            1.
        };
        self.center = self.constrain(self.center.lerp(target, weight), viewport)
    }
    pub(crate) fn scale(self) -> Vec2 {
        let z = self.zoom.abs().max(Vec2::splat(0.0001));
        let z = if self.pixel_snap {
            z.round().max(Vec2::ONE)
        } else {
            z
        };
        z * self.zoom.signum()
    }
    fn constrain(self, p: Vec2, size: Vec2) -> Vec2 {
        if let Some([min, max]) = self.limits {
            let mid = (min + max) * 0.5;
            let span = ((max - min - size / self.scale().abs()) * 0.5).max(Vec2::ZERO);
            p.clamp(mid - span, mid + span)
        } else {
            p
        }
    }
    /// Maps world points into a viewport of the given pixel size, multiplying camera movement by `scroll`.
    pub fn view(self, size: Vec2, scroll: Vec2) -> Affine2 {
        let z = self.scale();
        let pos = size * 0.5 - self.constrain(self.center, size) * scroll * z;
        Affine2::from_scale_angle_translation(
            z,
            0.,
            if self.pixel_snap { pos.round() } else { pos },
        )
    }
}
/// Groups submissions under one camera mapping. Layers with equal order sort together by depth and then optional Y.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CanvasLayer {
    /// Lower layers draw first, before comparing depth.
    pub order: i32,
    /// Draw smaller projected Y values first at equal depth. Scene descendants can share an ancestor’s sorting origin.
    pub y_sort: bool,
    /// Per-axis camera translation multiplier for parallax, normally one.
    pub scroll: Vec2,
    /// Draw directly in viewport pixels, bypassing camera scroll and zoom.
    pub fixed: bool,
}
impl Default for CanvasLayer {
    fn default() -> Self {
        Self {
            order: 0,
            y_sort: false,
            scroll: Vec2::ONE,
            fixed: false,
        }
    }
}

/// A textured rectangle drawn relative to its pivot.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sprite2D {
    /// Atlas origin and extent in texels. A negative extent flips that axis.
    pub region: [Vec2; 2],
    /// Local width and height in pixels before transformation.
    pub size: Vec2,
    /// Anchor as fractions of size from the top left, defaulting to the center.
    pub pivot: Vec2,
    /// RGBA multiplier applied to the sampled artwork.
    pub tint: Color,
    /// Use the matching normal atlas for lighting, accounting for sprite flips.
    pub normals: bool,
}
impl Sprite2D {
    /// Reverses texture sampling on the selected axes while retaining the same texels.
    pub fn flipped(mut self, horizontal: bool, vertical: bool) -> Self {
        for (i, flip) in [horizontal, vertical].into_iter().enumerate() {
            if flip {
                self.region[0][i] += self.region[1][i];
                self.region[1][i] *= -1.;
            }
        }
        self
    }

    /// Moves the region from the first cell of a sheet to cell `index`, counted along the rows.
    pub(crate) fn sheet_cell(mut self, index: u32, columns: u32) -> Self {
        let columns = columns.max(1);
        self.region[0] +=
            self.region[1].abs() * Vec2::new((index % columns) as f32, (index / columns) as f32);
        self
    }

    /// Creates a centered, untinted sprite at one pixel per atlas texel.
    pub fn new(origin: Vec2, size: Vec2) -> Self {
        Self {
            region: [origin, size],
            size,
            pivot: Vec2::splat(0.5),
            tint: [1.; 4],
            normals: false,
        }
    }
}
/// Samples equally sized frames in row-major order from a sprite sheet.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AnimatedSprite2D {
    /// First frame and drawing settings shared across frames.
    pub sprite: Sprite2D,
    /// Frames per row, treating zero as one.
    pub columns: u32,
    /// Number of frames to sample, treating zero as one.
    pub frames: u32,
    /// Frames per second. Negative rates play backward from the last frame.
    pub fps: f32,
    /// Wrap at the end of playback instead of holding the final playback frame.
    pub looping: bool,
}
impl AnimatedSprite2D {
    /// Selects the sprite at elapsed seconds, treating negative time as zero.
    pub fn at(self, seconds: f32) -> Sprite2D {
        let n = self.frames.max(1);
        let tick = ((seconds.max(0.) * self.fps.abs()).floor()) as u64;
        let i = if self.looping {
            (tick % n as u64) as u32
        } else {
            tick.min(u64::from(n - 1)) as u32
        };
        let i = if self.fps < 0. { n - 1 - i } else { i };
        self.sprite.sheet_cell(i, self.columns)
    }
}

/// A point light whose attenuation falls linearly to zero at its radius. Height affects the angle of light against the surface normal.
#[derive(Clone, Copy, Debug)]
pub struct Light2D {
    /// Light center in layer pixels.
    pub position: Vec2,
    /// Reach in layer pixels. Nonpositive lights are culled.
    pub radius: f32,
    /// Distance above the drawing plane in layer pixels.
    pub height: f32,
    /// Red, green and blue intensities, which may exceed one.
    pub rgb: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Quad {
    pub points: [Vec2; 4],
    pub uv: [Vec2; 2],
    pub tint: Color,
    pub basis: [Vec2; 2],
}
#[derive(Clone, Copy)]
struct Item {
    submission: usize,
    key: (i32, i32, u32),
    quad: Quad,
}

/// One batch shares a diffuse atlas and a matching normal atlas.
pub struct Canvas {
    /// Render target width and height in pixels.
    pub viewport: Vec2,
    /// View used when opening each nonfixed layer.
    pub camera: Camera2D,
    /// RGB illumination independent of point lights.
    pub ambient: [f32; 3],
    /// Light and shadow budget applied by the renderer.
    pub preset: Preset,
    pub(crate) lights: Vec<Light2D>,
    pub(crate) edges: Vec<[Vec2; 2]>,
    pub(crate) polygon_ends: Vec<usize>,
    items: Vec<Item>,
    pub(crate) packed: Vec<Quad>,
    pub(crate) missing_atlases: std::collections::BTreeSet<u32>,
}
impl Canvas {
    /// Starts an empty batch with white ambient light for a viewport measured in pixels.
    pub fn new(viewport: Vec2) -> Self {
        Self {
            viewport,
            camera: Camera2D::default(),
            ambient: [1.; 3],
            preset: Preset::High,
            lights: vec![],
            edges: vec![],
            polygon_ends: vec![],
            items: vec![],
            packed: vec![],
            missing_atlases: Default::default(),
        }
    }
    /// Atlas IDs that [`TileMap::draw`](crate::tilemap::TileMap::draw) had tiles for but no origin, since this
    /// canvas was made. Their tiles are not drawn. Each ID is also logged once.
    pub fn missing_atlases(&self) -> impl Iterator<Item = u32> + '_ {
        self.missing_atlases.iter().copied()
    }
    /// Discards submitted geometry and lighting while keeping the camera and rendering settings.
    pub fn clear(&mut self) {
        self.items.clear();
        self.packed.clear();
        self.lights.clear();
        self.edges.clear();
        self.polygon_ends.clear()
    }
    /// Opens a painter at depth zero with the current view for this layer.
    pub fn layer(&mut self, layer: CanvasLayer) -> Painter<'_> {
        let view = if layer.fixed {
            Affine2::IDENTITY
        } else {
            self.camera.view(self.viewport, layer.scroll)
        };
        Painter {
            canvas: self,
            view,
            layer,
            z: 0,
            sort_origin: None,
        }
    }
    /// Original submission indices and global Z after scene sorting.
    pub fn sprite_order(&self) -> impl Iterator<Item = (usize, i32)> + '_ {
        self.items.iter().map(|item| (item.submission, item.key.1))
    }
    /// Sprite batches for software views, in submission order before prepare.
    /// Each tuple contains the corners, signed atlas region and modulation.
    pub fn sprite_quads(&self) -> impl Iterator<Item = ([Vec2; 4], [Vec2; 2], Color)> + '_ {
        self.items.iter().map(|item| {
            let q = item.quad;
            (q.points, q.uv, q.tint)
        })
    }
    /// Stably sorts by layer, depth and optional Y, then reports the packed quad size in bytes.
    pub fn prepare(&mut self) -> usize {
        // Items are append-only until clear, so a prepared frame can be redrawn.
        if self.packed.len() == self.items.len() {
            return std::mem::size_of_val(self.packed.as_slice());
        }
        self.items.sort_by_key(|i| i.key);
        self.packed.clear();
        self.packed.extend(self.items.iter().map(|i| i.quad));
        std::mem::size_of_val(self.packed.as_slice())
    }
}
/// Submits drawing commands to a single [`CanvasLayer`] of a borrowed [`Canvas`].
pub struct Painter<'a> {
    canvas: &'a mut Canvas,
    view: Affine2,
    layer: CanvasLayer,
    /// Depth for subsequent geometry within the layer, with larger values drawn later.
    pub z: i32,
    sort_origin: Option<f32>,
}
impl Painter<'_> {
    fn emit(&mut self, y: f32, anchor: Vec2, mut q: Quad) {
        if self.canvas.camera.pixel_snap {
            let delta = (anchor + Vec2::splat(0.5)).floor() - anchor;
            for p in &mut q.points {
                *p += delta
            }
        }
        let order = if self.layer.y_sort {
            sort_key(self.sort_origin.unwrap_or(y))
        } else {
            0
        };
        self.canvas.items.push(Item {
            submission: self.canvas.items.len(),
            key: (self.layer.order, self.z, order),
            quad: q,
        });
    }
    /// Places the pivot at the transformed origin before pixel snapping, which can shift the whole sprite. Skips zero-area atlas regions.
    pub fn sprite(&mut self, transform: Affine2, s: Sprite2D) {
        self.sprite_piece(transform, s, None)
    }
    fn sprite_piece(&mut self, transform: Affine2, s: Sprite2D, panel_origin: Option<Vec2>) {
        if s.region[1].x == 0. || s.region[1].y == 0. {
            return;
        }
        let t = self.view * transform;
        let a = t.transform_point2(-s.pivot * s.size);
        let x = t.matrix2.x_axis * s.size.x;
        let y = t.matrix2.y_axis * s.size.y;
        let basis = if s.normals {
            [
                x.normalize_or_zero() * s.region[1].x.signum(),
                y.normalize_or_zero() * s.region[1].y.signum(),
            ]
        } else {
            [Vec2::ZERO; 2]
        };
        self.emit(
            t.translation.y,
            panel_origin.unwrap_or(a),
            Quad {
                points: [a, a + x, a + y, a + x + y],
                uv: s.region,
                tint: s.tint,
                basis,
            },
        );
    }
    /// Left, top, right and bottom in source texels.
    pub fn nine_patch(&mut self, t: Affine2, s: Sprite2D, m: [f32; 4]) {
        fn cuts(n: f32, a: f32, b: f32) -> [f32; 4] {
            let f = (n / (a + b).max(f32::EPSILON)).min(1.);
            [0., a * f, n - b * f, n]
        }
        let [l, u, r, b] = m.map(|v| v.max(0.));
        let [o, e] = s.region;
        let sx = cuts(e.x.abs(), l, r);
        let sy = cuts(e.y.abs(), u, b);
        let anchor = (self.view * t).transform_point2(-s.pivot * s.size);
        let dx = cuts(s.size.x, l, r);
        let dy = cuts(s.size.y, u, b);
        for j in 0..3 {
            for i in 0..3 {
                let size = Vec2::new(dx[i + 1] - dx[i], dy[j + 1] - dy[j]);
                let src = Vec2::new(sx[i + 1] - sx[i], sy[j + 1] - sy[j]);
                if size.min_element() <= 0. || src.min_element() <= 0. {
                    continue;
                }
                let pos = Vec2::new(dx[i], dy[j]);
                self.sprite_piece(
                    t,
                    Sprite2D {
                        size,
                        pivot: (s.pivot * s.size - pos) / size,
                        region: [o + Vec2::new(sx[i], sy[j]) * e.signum(), src * e.signum()],
                        ..s
                    },
                    Some(anchor),
                );
            }
        }
    }
    fn solid(&mut self, t: Affine2, p: [Vec2; 4], color: Color) {
        let world = self.view * t;
        self.emit(
            world.translation.y,
            if p[2] == p[3] {
                world.translation
            } else {
                world.transform_point2(p[0])
            },
            Quad {
                points: p.map(|v| world.transform_point2(v)),
                uv: [Vec2::ZERO; 2],
                tint: color,
                basis: [Vec2::ZERO; 2],
            },
        )
    }
    /// Draws a solid segment centered between local endpoints with width in local pixels.
    pub fn line(&mut self, t: Affine2, a: Vec2, b: Vec2, width: f32, color: Color) {
        let n = (b - a).normalize_or_zero().perp() * width * 0.5;
        self.solid(t, [a - n, b - n, a + n, b + n], color)
    }
    /// Ear clipping for a simple polygon in either winding. Reject degenerate input atomically.
    pub fn polygon(&mut self, t: Affine2, p: &[Vec2], color: Color) -> bool {
        if p.len() < 3 {
            return false;
        }
        let start = self.canvas.items.len();
        let mut ids: Vec<_> = (0..p.len()).collect();
        let area: f32 = (0..p.len())
            .map(|i| p[i].perp_dot(p[(i + 1) % p.len()]))
            .sum();
        if area < 0. {
            ids.reverse()
        }
        while ids.len() >= 3 {
            let n = ids.len();
            let mut found = false;
            for i in 0..n {
                let tri = [ids[(i + n - 1) % n], ids[i], ids[(i + 1) % n]];
                let [a, b, c] = tri.map(|j| p[j]);
                if (b - a).perp_dot(c - a) <= 0. {
                    continue;
                }
                if ids.iter().any(|j| {
                    !tri.contains(j)
                        && [(a, b), (b, c), (c, a)]
                            .iter()
                            .all(|&(v, w)| (w - v).perp_dot(p[*j] - v) >= 0.)
                }) {
                    continue;
                }
                self.solid(t, [a, b, c, c], color);
                ids.remove(i);
                found = true;
                break;
            }
            if !found {
                self.canvas.items.truncate(start);
                return false;
            }
        }
        true
    }
    /// Adds a light in layer coordinates, scaling radius and height by the view’s horizontal zoom magnitude.
    pub fn light(&mut self, mut l: Light2D) {
        l.position = self.view.transform_point2(l.position);
        if self.canvas.camera.pixel_snap {
            l.position = (l.position + Vec2::splat(0.5)).floor()
        }
        let scale = self.view.matrix2.x_axis.length();
        l.radius *= scale;
        l.height *= scale;
        self.canvas.lights.push(l)
    }
    /// Closes a transformed shadow polygon, ignoring inputs with fewer than three vertices.
    pub fn occluder(&mut self, t: Affine2, p: &[Vec2]) {
        if p.len() < 3 {
            return;
        }
        let mut t = self.view * t;
        if self.canvas.camera.pixel_snap {
            t.translation = (t.translation + Vec2::splat(0.5)).floor();
        }
        for i in 0..p.len() {
            self.canvas
                .edges
                .push([p[i], p[(i + 1) % p.len()]].map(|v| t.transform_point2(v)))
        }
        self.canvas.polygon_ends.push(self.canvas.edges.len());
    }
    /// Sample a seeded CPU burst at an absolute age. Positive gravity points up in VFX.
    pub fn burst(
        &mut self,
        t: Affine2,
        recipe: &Particles,
        mut seed: u32,
        age: f32,
        sprite: Sprite2D,
    ) {
        let dt = age - recipe.delay;
        if dt < 0. {
            return;
        }
        let mut random = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / 16777216.
        };
        let [lo, hi] = recipe.count.map(|v| v.min(amper_vfx::LAYER_PARTICLES));
        let count = lo + (random() * (hi.saturating_sub(lo) + 1) as f32) as u32;
        for i in 0..count {
            let [a, b] = recipe.life;
            let life = a + (b - a) * random();
            let [a, b] = recipe.speed;
            let speed = a + (b - a) * random();
            let dir = Vec2::from_angle(
                (random() - 0.5) * recipe.cone.to_radians() - std::f32::consts::FRAC_PI_2,
            );
            if dt >= life {
                continue;
            }
            let pos = dir * speed * dt / (1. + recipe.drag.max(0.) * dt)
                - Vec2::Y * recipe.gravity * dt * dt * 0.5;
            let [a, b] = recipe.size;
            let tint = if i % 2 == 1 {
                recipe.style.secondary
            } else {
                None
            }
            .or(recipe.style.color)
            .unwrap_or(sprite.tint);
            self.sprite(
                t * Affine2::from_translation(pos),
                Sprite2D {
                    size: Vec2::splat(a + (b - a) * dt / life),
                    tint,
                    ..sprite
                },
            )
        }
    }
}

impl Painter<'_> {
    /// Submit an ordered scene. Child Z values are relative to their parents.
    pub fn scene(&mut self, scene: &crate::Scene2D, seconds: f32) {
        for node in &scene.nodes {
            self.node(node, Affine2::IDENTITY, seconds)
        }
    }
    fn node(&mut self, node: &crate::Node2D, parent: Affine2, seconds: f32) {
        let z = self.z;
        self.z = z.saturating_add(node.z_index);
        let global = parent * node.transform.affine();
        let previous = self.sort_origin;
        let layer = self.layer.y_sort;
        let local = node.y_sort && (!layer || previous.is_some());
        let start = self.canvas.items.len();
        if local {
            self.layer.y_sort = true;
            self.sort_origin = None;
        } else if layer && !node.y_sort && previous.is_none() {
            self.sort_origin = Some((self.view * global).translation.y);
        }
        if let Some(sprite) = node.artwork(seconds) {
            self.sprite(global, sprite)
        }
        for child in &node.children {
            self.node(child, global, seconds)
        }
        if local {
            // Keep this entire local sort domain together at the inherited origin.
            let group = &mut self.canvas.items[start..];
            group.sort_by_key(|item| item.key);
            for item in group {
                item.key.2 = previous.map_or(0, sort_key)
            }
            self.layer.y_sort = layer;
        }
        self.sort_origin = previous;
        self.z = z;
    }
}

fn sort_key(y: f32) -> u32 {
    let y = y + 0.;
    let bits = y.to_bits();
    if y.is_sign_negative() {
        !bits
    } else {
        bits ^ 0x80000000
    }
}
