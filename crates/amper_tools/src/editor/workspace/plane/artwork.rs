//! Translate editable rows into the same canvas submissions as the runtime.
use super::*;
use amper_2d::{Affine2, CanvasLayer, Node2D, Scene2D, Sprite2D};
use amper_edit::{Component, Value as V};
use std::collections::BTreeMap;
use tilemap::Atlas;

const FLIP: Vec2 = Vec2::new(1., -1.);
const KEY: &str = "editor/xy";

#[derive(PartialEq)]
struct Layer {
    path: Option<PathBuf>,
    points: [Vec2; 4],
    region: [Vec2; 2],
    tint: [f32; 4],
}

#[derive(Default)]
pub(super) struct Artwork {
    textures: BTreeMap<PathBuf, (std::time::SystemTime, Atlas)>,
    pub warning: String,
    layers: Vec<Layer>,
    viewport: (Vec2, Vec2),
    // The foreground gizmos are painted into pixels each frame.
    background: Vec<u8>,
    #[cfg(test)]
    pub rasterizations: usize,
    pub pixels: Vec<u8>,
    pub size: [u32; 2],
    pub bounds: BTreeMap<String, (Vec2, Vec2)>,
    pub parents: BTreeMap<String, Affine2>,
    pub origins: BTreeMap<String, Vec2>,
    pub hidden: BTreeSet<String>,
}

impl Workspace {
    pub(in crate::editor) fn upload_plane(&mut self, cx: &mut UiCx<'_>) {
        let art = &self.plane.art;
        if self.page == Some(Page::Two)
            && !art.pixels.is_empty()
            && let Err(e) = cx.ui.register_image(KEY, art.size, &art.pixels)
        {
            self.message = e.to_string();
        }
    }
}

fn field<'a>(c: &'a Component, name: &str) -> Option<&'a V> {
    c.get(name).map(|f| &f.value)
}
fn vector(c: &Component, key: &str, default: Vec2) -> Vec2 {
    match field(c, key) {
        Some(V::Vec2(v)) => Vec2::from(*v),
        _ => default,
    }
}
fn color(c: &Component, key: &str) -> [f32; 4] {
    match field(c, key) {
        Some(V::Color(v)) => *v,
        _ => [1.; 4],
    }
}
fn multiply(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| a[i] * b[i])
}

fn reflected(c: &Component, atlas: &Atlas) -> Sprite2D {
    let origin = vector(c, "region_origin", Vec2::ZERO);
    let extent = vector(
        c,
        "region_size",
        Vec2::new(atlas.width as f32, atlas.height as f32),
    );
    let extent = if extent == Vec2::ZERO {
        Vec2::new(atlas.width as f32, atlas.height as f32)
    } else {
        extent
    };
    let mut sprite = Sprite2D::new(origin, extent);
    sprite.size = vector(c, "size", extent.abs());
    sprite.pivot = vector(c, "pivot", sprite.pivot);
    sprite.tint = color(c, "tint");
    sprite.flipped(
        matches!(field(c, "flip_h"), Some(V::Bool(true))),
        matches!(field(c, "flip_v"), Some(V::Bool(true))),
    )
}

fn texture(d: &Desktop, c: Option<&Component>) -> Option<PathBuf> {
    let Some(V::Asset { path, .. } | V::Text(path)) = c.and_then(|c| field(c, "texture")) else {
        return Some(d.scene.path().with_extension("png"));
    };
    let project = d.editor.project.as_ref()?;
    project
        .asset_roots
        .iter()
        .chain(&project.scene_roots)
        .find_map(|root| {
            let root = root.canonicalize().ok()?;
            let file = root.join(path).canonicalize().ok()?;
            (file.starts_with(root) && file.is_file()).then_some(file)
        })
}

fn canvas_relative(parent: Affine2, world: Affine2) -> amper_2d::Transform2D {
    let relative = parent.inverse() * world;
    let x = relative.matrix2.x_axis;
    let y = relative.matrix2.y_axis;
    let rotation = x.to_angle();
    // Nonuniform parent scale can require skew to reproduce the world axes.
    amper_2d::Transform2D {
        position: relative.translation,
        rotation,
        scale: Vec2::new(x.length(), y.length()),
        skew: (-y.perp()).to_angle() - rotation,
    }
}

fn project_pose(t: amper_edit::Transform, node: &mut Node2D) {
    // The adapter exposes the editable transform separately from opaque node data.
    node.transform.position = t.translation.truncate() * FLIP;
    node.transform.rotation = -t.rotation.to_euler(glam::EulerRot::ZYX).0;
    node.transform.scale = t.scale.truncate();
}

// Embedded nodes have no editor row. Keep their traversal order and select
// their owning entity, regardless of duplicate or empty serialized names.
fn embedded(node: &mut Node2D, tint: [f32; 4], atlas: bool, warning: &mut String) {
    node.name.clear();
    node.sprite = node.artwork(0.);
    node.animation = None;
    node.clip = None;
    if let Some(sprite) = &mut node.sprite {
        if atlas && sprite.region[1].abs().min_element() > 0. {
            sprite.tint = multiply(sprite.tint, tint);
        } else {
            *warning = "Missing scene PNG or invalid embedded sprite region".into();
            node.sprite = None;
        }
    }
    for child in &mut node.children {
        embedded(child, tint, atlas, warning);
    }
}

fn collect_sources<'a>(
    node: &'a Node2D,
    owner: &'a str,
    sources: &BTreeMap<&str, Option<PathBuf>>,
    atlas: &Path,
    submissions: &mut Vec<(&'a str, Option<PathBuf>)>,
) {
    let nested = node.name.is_empty();
    let id = if nested { owner } else { node.name.as_str() };
    if node.sprite.is_some() {
        let path = if nested {
            Some(atlas.to_owned())
        } else {
            sources.get(id).cloned().flatten()
        };
        submissions.push((id, path));
    }
    for child in &node.children {
        collect_sources(child, id, sources, atlas, submissions);
    }
}

impl Artwork {
    fn atlas(&mut self, path: &Path) -> Option<&Atlas> {
        let stamp = fs::metadata(path).ok()?.modified().ok()?;
        if self.textures.get(path).is_none_or(|(old, _)| *old != stamp) {
            self.layers.clear();
            self.textures
                .insert(path.into(), (stamp, Atlas::read(path.into()).ok()?));
        }
        Some(&self.textures.get(path)?.1)
    }

    /// Paint the visible entities' sprites and canvas shapes into the XY view, in draw order.
    pub fn draw(
        &mut self,
        d: &Desktop,
        ids: &[String],
        ui: &mut Canvas<'_>,
        viewport: Rect,
        origin: Vec2,
        zoom: f32,
    ) -> Vec<(String, Vec2)> {
        let click = ui.cursor.filter(|p| {
            ui.pressed && p.cmpgt(viewport.min).all() && p.cmplt(viewport.min + viewport.size).all()
        });
        self.warning.clear();
        self.bounds.clear();
        self.parents.clear();
        self.origins.clear();
        self.hidden.clear();
        self.pixels.clear();
        let embedded_atlas = d.scene.path().with_extension("png");
        let mut nodes = BTreeMap::new();
        let mut sources = BTreeMap::new();
        let mut globals = BTreeMap::new();
        let mut used = BTreeSet::new();
        for id in ids {
            let Some(e) = d.scene.inspect(id) else {
                continue;
            };
            let mut parent = id.as_str();
            let mut inherited = (Affine2::IDENTITY, [1.; 4]);
            while let Some((path, _)) = parent.rsplit_once('/') {
                parent = path;
                if self.hidden.contains(path) {
                    self.hidden.insert(id.clone());
                    break;
                }
                if let Some(&global) = globals.get(path) {
                    inherited = global;
                    break;
                }
            }
            let canvas = e.components.get("CanvasItem");
            let sprite = e
                .components
                .get("Sprite2D")
                .or_else(|| canvas.filter(|c| c.contains_key("texture")));
            if e.hidden
                || d.editor.hidden.contains(id)
                || self.hidden.contains(id)
                || [canvas, sprite]
                    .into_iter()
                    .flatten()
                    .any(|c| matches!(field(c, "visible"), Some(V::Bool(false))))
            {
                self.hidden.insert(id.clone());
                continue;
            }
            let mut node = if e.opaque.is_empty() {
                Node2D::default()
            } else {
                serde_json::from_slice(&e.opaque).unwrap_or_else(|_| {
                    self.warning = format!("{id}: Invalid 2D node data");
                    Node2D::default()
                })
            };
            project_pose(d.scene.display_transform(id, &e), &mut node);
            let mut tint = inherited.1;
            // Explicit CanvasItem ordering overrides a sprite template's defaults.
            for c in [e.components.get("Sprite2D"), canvas].into_iter().flatten() {
                tint = multiply(tint, color(c, "modulate"));
                node.z_index = match field(c, "z_index") {
                    Some(V::Int { value, .. }) => *value as i32,
                    Some(V::Number(z)) => *z as i32,
                    _ => node.z_index,
                };
                if let Some(V::Bool(sort)) = field(c, "y_sort") {
                    node.y_sort = *sort
                }
            }
            let global = node.transform.affine();
            // Keep the canvas hierarchy for relative Z and Y sorting. Project the
            // resolved pose back through the canvas parent even for World rows.
            if inherited.0 != Affine2::IDENTITY {
                node.transform = canvas_relative(inherited.0, global);
            }
            globals.insert(id.as_str(), (global, tint));
            if e.local {
                self.parents.insert(id.clone(), inherited.0);
            }
            self.origins.insert(id.clone(), global.translation * FLIP);
            node.name = id.clone();
            node.sprite = node.artwork(0.);
            node.animation = None;
            node.clip = None;
            if sprite.is_some() || node.sprite.is_some() {
                let raw = node.sprite.take();
                if let Some(path) = texture(d, sprite)
                    && let Some(atlas) = self.atlas(&path)
                    && let Some(mut s) = sprite.map(|c| reflected(c, atlas)).or(raw)
                    && s.region[1].abs().min_element() > 0.
                {
                    s.tint = multiply(s.tint, tint);
                    node.sprite = Some(s);
                    used.insert(path.clone());
                    sources.insert(id.as_str(), Some(path));
                } else {
                    let path = match sprite.and_then(|c| field(c, "texture")) {
                        Some(V::Asset { path, .. } | V::Text(path)) if path.is_empty() => {
                            "Choose a PNG in Sprite2D".into()
                        }
                        Some(V::Asset { path, .. } | V::Text(path)) => path.clone(),
                        _ => d.scene.path().with_extension("png").display().to_string(),
                    };
                    self.warning = format!("{id} · Missing or invalid sprite: {path}");
                }
            }
            if node.sprite.is_none()
                && let Some(c) = canvas
                && !c.contains_key("texture")
                && let Some(V::Vec2(size)) = field(c, "size")
            {
                let mut rect = Sprite2D::new(Vec2::ZERO, Vec2::ONE);
                rect.size = (*size).into();
                rect.pivot = vector(c, "pivot", rect.pivot);
                rect.tint = multiply(color(c, "color"), tint);
                node.sprite = Some(rect);
                sources.insert(id.as_str(), None);
            }
            if !node.children.is_empty() {
                let loaded = self.atlas(&embedded_atlas).is_some();
                if loaded {
                    used.insert(embedded_atlas.clone());
                }
                for child in &mut node.children {
                    embedded(child, tint, loaded, &mut self.warning);
                }
                // Reflected rows are appended in reverse order below.
                node.children.reverse();
            }
            nodes.insert(id.as_str(), node);
        }
        self.textures.retain(|path, _| used.contains(path));
        if sources.is_empty() && used.is_empty() {
            self.layers.clear();
            self.background.clear();
            return vec![];
        }
        let mut scene = Scene2D::default();
        for id in ids.iter().rev() {
            let Some(mut node) = nodes.remove(id.as_str()) else {
                continue;
            };
            node.children.reverse();
            let mut parent = id.as_str();
            while let Some((path, _)) = parent.rsplit_once('/') {
                parent = path;
                if nodes.contains_key(path) {
                    break;
                }
            }
            if let Some(p) = nodes.get_mut(parent) {
                p.children.push(node)
            } else {
                scene.nodes.push(node)
            }
        }
        scene.nodes.reverse();
        let mut submissions = vec![];
        for root in &scene.nodes {
            collect_sources(
                root,
                &root.name,
                &sources,
                &embedded_atlas,
                &mut submissions,
            );
        }
        let mut canvas = amper_2d::Canvas::new(Vec2::ZERO);
        canvas.camera.center = -origin / zoom;
        canvas.camera.zoom = Vec2::splat(zoom);
        canvas.layer(CanvasLayer::default()).scene(&scene, 0.);
        canvas.prepare();
        let wh = viewport.size.ceil().min(Vec2::splat(2046.));
        let step = viewport.size / wh;
        self.size = wh.as_uvec2().to_array();
        let layers: Vec<_> = canvas
            .sprite_order()
            .zip(canvas.sprite_quads())
            .map(|((submission, _), (points, region, tint))| Layer {
                path: submissions[submission].1.clone(),
                points,
                region,
                tint,
            })
            .collect();
        let cached = self.viewport == (viewport.min, viewport.size)
            && self.layers == layers
            && !self.background.is_empty();
        if cached {
            self.pixels.clone_from(&self.background);
        } else {
            self.viewport = (viewport.min, viewport.size);
            self.layers = layers;
            self.pixels.resize((wh.x * wh.y) as usize * 4, 0);
            #[cfg(test)]
            {
                self.rasterizations += 1;
            }
        }
        let mut hits = vec![];
        for ((submission, _), (points, region, tint)) in
            canvas.sprite_order().zip(canvas.sprite_quads())
        {
            let (id, path) = &submissions[submission];
            let id = *id;
            let atlas = path.as_ref().map(|path| &self.textures[path].1);
            let [a, b, c, _] = points;
            let model = Affine2::from_cols(b - a, c - a, a);
            if tint[3] <= 0. {
                if !self.bounds.contains_key(id) {
                    self.hidden.insert(id.to_owned());
                }
                continue;
            }
            if model.matrix2.determinant() == 0. {
                continue;
            }
            let inv = model.inverse();
            let lo = points
                .into_iter()
                .fold(Vec2::splat(f32::INFINITY), Vec2::min);
            let hi = points
                .into_iter()
                .fold(Vec2::splat(f32::NEG_INFINITY), Vec2::max);
            self.hidden.remove(id);
            self.bounds
                .entry(id.to_owned())
                .and_modify(|(min, max)| {
                    *min = min.min(lo);
                    *max = max.max(hi);
                })
                .or_insert((lo, hi));
            let sample = |p| {
                let uv = inv.transform_point2(p);
                if uv.min_element() < 0. || uv.max_element() >= 1. {
                    return None;
                }
                let Some(atlas) = atlas else {
                    return Some(tint);
                };
                let texel = region[0] + uv * region[1];
                if texel.min_element() < 0.
                    || texel.x >= atlas.width as f32
                    || texel.y >= atlas.height as f32
                {
                    return None;
                }
                let index = (texel.y as usize * atlas.width as usize + texel.x as usize) * 4;
                let rgba = std::array::from_fn(|i| atlas.bytes[index + i] as f32 / 255. * tint[i]);
                Some(rgba)
            };
            if click
                .and_then(sample)
                .is_some_and(|rgba: [f32; 4]| rgba[3] > 0.)
            {
                hits.push((id.to_owned(), self.origins[id]));
            }
            if cached {
                continue;
            }
            let start = ((lo - viewport.min) / step).as_uvec2();
            let end = ((hi - viewport.min) / step).ceil().min(wh).as_uvec2();
            for y in start.y..end.y {
                for x in start.x..end.x {
                    let point = viewport.min + (Vec2::new(x as f32, y as f32) + 0.5) * step;
                    if let Some(src) = sample(point) {
                        let index = ((y * self.size[0] + x) * 4) as usize;
                        blend(&mut self.pixels[index..index + 4], src);
                    }
                }
            }
        }
        if !cached {
            self.background.clone_from(&self.pixels);
        }
        ui.frame.images.push((viewport, KEY.into()));
        hits.reverse();
        let mut seen = BTreeSet::new();
        hits.retain(|(id, _)| seen.insert(id.clone()));
        hits
    }
}

fn blend(dst: &mut [u8], src: [f32; 4]) {
    let alpha = src[3].clamp(0., 1.);
    if alpha == 0. {
        return;
    }
    if alpha == 1. || dst[3] == 0 {
        dst.copy_from_slice(&src.map(|v| (v * 255.).round() as u8));
        return;
    }
    let old = dst[3] as f32 / 255. * (1. - alpha);
    for i in 0..3 {
        dst[i] = ((src[i] * 255. * alpha + dst[i] as f32 * old) / (alpha + old)).round() as u8;
    }
    dst[3] = ((alpha + old) * 255.).round() as u8;
}

impl Artwork {
    fn parent(&self, id: &str) -> Affine2 {
        self.parents.get(id).copied().unwrap_or(Affine2::IDENTITY)
    }
    /// Project the resolved world origin onto the XY editing plane.
    pub fn position(&self, d: &Desktop, id: &str) -> Result<Vec2, Error> {
        let e = d.scene.inspect(id).ok_or("Unknown entity")?;
        Ok(d.scene.display_transform(id, &e).translation.truncate())
    }
    /// Turn a view-space position into the entity's parent space; fails when a parent has zero scale.
    pub fn local_position(&self, id: &str, xy: Vec2) -> Result<Vec2, Error> {
        let parent = self.parent(id);
        if parent.matrix2.determinant() == 0. {
            return Err("Parent scale is zero".into());
        }
        Ok(parent.inverse().transform_point2(xy * FLIP) * FLIP)
    }
    /// Turn a step along the entity's own coordinates into a view-space offset.
    pub fn world_step(&self, id: &str, step: Vec2) -> Vec2 {
        self.parent(id).transform_vector2(step * FLIP) * FLIP
    }
}

impl Artwork {
    /// Repaint the overlay lines drawn after `first` on top of the artwork.
    // DevOverlay paints images after lines. Keep the grid behind the image but
    // let gizmos, colliders and button backgrounds show through opaque artwork.
    pub fn foreground(&mut self, frame: &DevOverlay, first: usize, viewport: Rect) {
        if self.pixels.is_empty() {
            return;
        }
        let wh = Vec2::from_array(self.size.map(|n| n as f32));
        let step = viewport.size / wh;
        for &(a, b, width, color) in &frame.lines[first..] {
            let radius = width * 0.5;
            let start = ((a.min(b) - radius - viewport.min) / step).as_uvec2();
            let end = ((a.max(b) + radius - viewport.min) / step)
                .ceil()
                .min(wh)
                .as_uvec2();
            let ab = b - a;
            for y in start.y..end.y {
                for x in start.x..end.x {
                    let i = ((y * self.size[0] + x) * 4) as usize;
                    if self.pixels[i + 3] == 0 {
                        continue;
                    }
                    let p = viewport.min + (Vec2::new(x as f32, y as f32) + 0.5) * step;
                    let t = ((p - a).dot(ab) / ab.length_squared().max(f32::EPSILON)).clamp(0., 1.);
                    if p.distance_squared(a + t * ab) <= radius * radius {
                        blend(&mut self.pixels[i..i + 4], color);
                    }
                }
            }
        }
    }
}

#[test]
fn round6_canvas_preserves_world_axes() {
    let parent = Affine2::from_scale_angle_translation(Vec2::new(-2., 3.), 0.7, Vec2::splat(10.));
    let world = Affine2::from_scale_angle_translation(Vec2::ONE, 0.2, Vec2::X);
    assert!((parent * canvas_relative(parent, world).affine()).abs_diff_eq(world, 1e-5));
}
