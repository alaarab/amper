//! Offline scene lighting and reflection baking.

use amper_assets::bake::{BakedGi, Layout, MAX_PROBES, MAX_SIDE, Probe, Volume};
use amper_client_core::glam::{Mat4, Vec2, Vec3};
use amper_core::det;
use amper_edit::{JsonScene, SceneAdapter, Value};
use rayon::prelude::*;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Instant,
};

const USAGE: &str = "amper bake SCENE [--quality draft|final] [--out FILE] [--bounces 0..8] [--reflection ENTITY --out FILE]";
fn protect_input(file: &Path, out: &Path) -> io::Result<()> {
    if out.try_exists()? {
        let same = out.canonicalize()? == file.canonicalize()?;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            let (a, b) = (fs::metadata(file)?, fs::metadata(out)?);
            same || (a.dev() == b.dev() && a.ino() == b.ino())
        };
        if same {
            return Err(io::Error::other(format!(
                "output would replace scene input {}",
                file.display()
            )));
        }
    }
    Ok(())
}

/// Bake scene lighting with zero to eight bounces or capture a named reflection probe to an
/// explicit output file.
///
/// # Errors
///
/// Rejects invalid settings and unsafe destinations and reports scene, baking or output errors.
pub fn run(args: &[String]) -> io::Result<()> {
    if args == ["--help"] {
        println!("{USAGE}");
        return Ok(());
    }
    let usage = || io::Error::other(USAGE);
    let (file, opts) = args.split_first().ok_or_else(usage)?;
    let mut out: Option<PathBuf> = None;
    let mut reflection = None;
    let mut draft = true;
    let mut bounces = 1;
    for pair in opts.chunks(2) {
        let [key, val] = pair else {
            return Err(usage());
        };
        match key.as_str() {
            "--reflection" => reflection = Some(val.as_str()),
            "--out" => out = Some(val.into()),
            "--quality" => {
                draft = match val.as_str() {
                    "draft" => true,
                    "final" => false,
                    _ => return Err(usage()),
                }
            }
            "--bounces" => {
                bounces = val
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n <= 8)
                    .ok_or_else(usage)?
            }
            _ => return Err(usage()),
        }
    }
    let out = match (out, reflection) {
        (Some(path), _) => path,
        (None, None) => PathBuf::from(file).with_extension("agi"),
        (None, Some(_)) => return Err(io::Error::other("--reflection requires --out FILE")),
    };
    protect_input(Path::new(file), &out)?;
    #[allow(clippy::disallowed_methods, reason = "offline CLI timing")]
    let start = Instant::now();
    let scene = JsonScene::load(file)?;
    let bytes = if let Some(id) = reflection {
        let e = scene
            .world_entity(id)
            .ok_or_else(|| io::Error::other("unknown reflection entity"))?;
        let value = |key: &str| match e
            .components
            .get("reflection")
            .and_then(|f| f.get(key))
            .map(|f| &f.value)
        {
            Some(Value::Number(v)) => Ok(*v),
            _ => Err(io::Error::other(format!(
                "missing reflection.{key} on {id}"
            ))),
        };
        let resolution = value("resolution")?;
        if resolution.fract() != 0. {
            return Err(io::Error::other("expected integer resolution"));
        }
        let probe = amper_render::ProbeBox {
            center: e.transform.translation,
            half_extent: e.transform.scale.abs() * 0.5,
            blend: value("blend")? as f32,
            resolution: resolution as u32,
        };
        probe.validate().map_err(io::Error::other)?;
        let world = prepare(scene, draft, bounces, true, &out)?.world;
        crate::bake_probes::capture(probe, draft, |d, seed| world.trace(probe.center, d, seed))
            .map_err(io::Error::other)?
    } else {
        bake(scene, draft, bounces, &out)?.encode()?
    };
    fs::write(&out, &bytes)?;
    eprintln!(
        "{} bytes to {} in {:?}",
        bytes.len(),
        out.display(),
        start.elapsed()
    );
    Ok(())
}

struct Face {
    p: Vec3,
    a: Vec3,
    b: Vec3,
    n: Vec3,
    uv: [Vec2; 3],
    albedo: Vec3,
    emission: Vec3,
}
impl Face {
    fn hit(&self, o: Vec3, d: Vec3) -> Option<f32> {
        let h = d.cross(self.b);
        let det = self.a.dot(h);
        if det.abs() < 1e-8 {
            return None;
        }
        let s = o - self.p;
        let u = s.dot(h) / det;
        let q = s.cross(self.a);
        let v = d.dot(q) / det;
        let t = self.b.dot(q) / det;
        (u >= 0. && v >= 0. && u + v <= 1. && t > 0.0001).then_some(t)
    }
}
// A median split keeps traversal depth bounded even for coincident triangles.
// Leaves refer to ranges in the reordered array, shared by all Rayon jobs.
struct Node {
    lo: Vec3,
    hi: Vec3,
    children: Option<Box<[Node; 2]>>,
}

impl Node {
    fn build(faces: &mut [Face]) -> Self {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = -lo;
        for f in faces.iter() {
            lo = lo.min(f.p).min(f.p + f.a).min(f.p + f.b);
            hi = hi.max(f.p).max(f.p + f.a).max(f.p + f.b);
        }
        let children = (faces.len() > 8).then(|| {
            let axis = (hi - lo).max_position();
            let mid = faces.len() / 2;
            let center = |f: &Face| 3. * f.p[axis] + f.a[axis] + f.b[axis];
            faces.select_nth_unstable_by(mid, |a, b| center(a).total_cmp(&center(b)));
            let (left, right) = faces.split_at_mut(mid);
            Box::new([Self::build(left), Self::build(right)])
        });
        Self { lo, hi, children }
    }
    fn hit<'a>(&self, faces: &'a [Face], o: Vec3, d: Vec3, limit: f32) -> Option<(&'a Face, f32)> {
        let mut near = 0.0_f32;
        let mut far = limit;
        for axis in 0..3 {
            if d[axis] == 0. {
                if o[axis] < self.lo[axis] || o[axis] > self.hi[axis] {
                    return None;
                }
                continue;
            }
            let a = (self.lo[axis] - o[axis]) / d[axis];
            let b = (self.hi[axis] - o[axis]) / d[axis];
            near = det::max(near, det::min(a, b));
            far = det::min(far, det::max(a, b));
            if near > far {
                return None;
            }
        }
        if let Some(nodes) = &self.children {
            let (left, right) = faces.split_at(faces.len() / 2);
            let first = nodes[0].hit(left, o, d, limit);
            return nodes[1]
                .hit(right, o, d, first.map_or(limit, |(_, t)| t))
                .or(first);
        }
        faces
            .iter()
            .filter_map(|face| Some((face, face.hit(o, d)?)))
            .filter(|(_, t)| *t < limit)
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }
}

#[derive(Default)]
struct World {
    faces: Vec<Face>,
    tree: Option<Node>,
    suns: Vec<(Vec3, Vec3)>,
    sky: Vec3,
    lights: Vec<(Vec3, Vec3, f32)>,
    bounces: usize,
}
// Uniform sphere samples in antipodal pairs cancel the first moment of a constant sky.
fn direction(i: usize, count: usize) -> Vec3 {
    let y = (i / 2) as f32 * 2. / count as f32 + 1. / count as f32;
    let r = (1. - y * y).sqrt();
    let angle = (i / 2) as f32 * 2.3999631;
    let (s, c) = (det::sin(angle), det::cos(angle));
    Vec3::new(c * r, y, s * r) * if i.is_multiple_of(2) { 1. } else { -1. }
}
impl World {
    fn hit(&self, o: Vec3, d: Vec3, limit: f32) -> Option<(&Face, f32)> {
        self.tree.as_ref()?.hit(&self.faces, o, d, limit)
    }
    fn trace(&self, mut o: Vec3, mut d: Vec3, mut seed: u32) -> Vec3 {
        let mut throughput = Vec3::ONE;
        let mut result = Vec3::ZERO;
        for depth in 0..=self.bounces {
            let Some((face, t)) = self.hit(o, d, f32::INFINITY) else {
                return result + throughput * self.sky;
            };
            result += throughput * face.emission;
            if depth == self.bounces {
                break;
            }
            let n = if face.n.dot(d) > 0. { -face.n } else { face.n };
            o += d * t + n * 0.001;
            throughput *= face.albedo;
            for &(pos, color, radius) in &self.lights {
                let delta = pos - o;
                let d2 = delta.length_squared();
                if d2 >= radius * radius {
                    continue;
                }
                let l = delta / det::sqrt(det::max(d2, 0.000001));
                let cosine = n.dot(l);
                if cosine > 0. && self.hit(o, l, det::sqrt(d2)).is_none() {
                    let range = 1. - d2 / (radius * radius);
                    result += throughput * color * cosine * range * range / (1. + d2);
                }
            }
            for &(toward, color) in &self.suns {
                let cosine = n.dot(toward);
                if cosine > 0. && self.hit(o, toward, f32::INFINITY).is_none() {
                    result += throughput * color * cosine;
                }
            }
            // A uniform sphere offset by the normal gives a cosine-weighted hemisphere.
            seed = seed.wrapping_mul(747796405).wrapping_add(2891336453);
            d = (n + direction((seed >> 16) as usize, 65536)).normalize_or_zero();
        }
        result
    }
    fn probe(&self, p: Vec3, rays: usize) -> Probe {
        let mut sh = [Vec3::ZERO; 4];
        for i in 0..rays {
            let d = direction(i, rays);
            let l = self.trace(p, d, i as u32) / rays as f32;
            for (c, w) in sh.iter_mut().zip([1., 2. * d.x, 2. * d.y, 2. * d.z]) {
                *c += l * w
            }
        }
        sh
    }
    fn indirect(&self, p: Vec3, n: Vec3, rays: usize) -> Vec3 {
        (0..rays)
            .map(|i| {
                let d = (n + direction(i, rays)).normalize_or_zero();
                self.trace(p + n * 0.001, d, i as u32)
            })
            .sum::<Vec3>()
            / rays as f32
    }
}

struct Prepared {
    world: World,
    layout: Layout,
    pixels: Vec<Option<(Vec3, Vec3)>>,
}
fn prepare(
    scene: JsonScene,
    draft: bool,
    bounces: usize,
    reflection: bool,
    out: &Path,
) -> io::Result<Prepared> {
    let mut world = World {
        bounces,
        ..Default::default()
    };
    let mut layout = Layout::default();
    let mut models = Vec::new();
    let mut charts = 0;
    for (id, e) in &scene.entities {
        let pose = scene.world_transform(id, e);
        let pos = pose.translation;
        for (kind, fields) in &e.components {
            let field = |k: &str| fields.get(k).map(|f| &f.value);
            let invalid = || io::Error::other(format!("invalid {kind} on {id}"));
            let number = |k: &str| match field(k) {
                Some(Value::Number(v)) if *v >= 0. && (*v as f32).is_finite() => Ok(*v as f32),
                _ => Err(invalid()),
            };
            let rgb =
                || -> io::Result<Vec3> { Ok(Vec3::new(number("r")?, number("g")?, number("b")?)) };
            match kind.as_str() {
                "sky" => world.sky += rgb()?,
                "sun" => world.suns.push((pose.rotation * Vec3::Z, rgb()?)),
                "point" => {
                    let radius = number("radius")?;
                    if radius <= 0. {
                        return Err(invalid());
                    }
                    world.lights.push((pos, rgb()?, radius));
                }
                "probes" => {
                    let half = pose.scale.abs() * 0.5;
                    layout.volumes.push(Volume {
                        min: pos - half,
                        max: pos + half,
                        spacing: number("spacing")?,
                    })
                }
                "mesh" if field("static") == Some(&Value::Bool(true)) => {
                    let Some(Value::Text(path)) = field("path") else {
                        return Err(invalid());
                    };
                    let path = scene.path.with_file_name(path);
                    protect_input(&path, out)?;
                    let bytes = fs::read(&path)?;
                    let model = if path.extension().is_some_and(|s| s == "zpak" || s == "apak") {
                        amper_assets::read_zpak(&bytes)
                    } else {
                        amper_assets::import(&bytes, None, |uri| {
                            let resource = path.with_file_name(uri);
                            protect_input(&resource, out)
                                .and_then(|()| fs::read(resource))
                                .map_err(|e| e.to_string().into())
                        })
                    }
                    .map_err(|e| io::Error::other(e.to_string()))?;
                    let first = charts;
                    for p in model.meshes.iter().flat_map(|m| &m.primitives) {
                        charts += if p.uv1.is_some() {
                            1
                        } else {
                            p.indices.len() / 3
                        };
                    }
                    layout.charts.insert(id.clone(), [first, charts]);
                    models.push((id.clone(), Mat4::from(pose.affine()), model));
                }
                _ => {}
            }
        }
    }
    trace_scene(world, layout, models, charts, draft, reflection)
}

fn trace_scene(
    mut world: World,
    mut layout: Layout,
    models: Vec<(String, Mat4, amper_assets::Model)>,
    mut charts: usize,
    draft: bool,
    reflection: bool,
) -> io::Result<Prepared> {
    if !reflection && charts == 0 && layout.volumes.is_empty() {
        return Err(io::Error::other("no probes or static meshes"));
    }
    if reflection {
        charts = 0;
    }
    let cols = (charts as f64).sqrt().ceil() as usize;
    layout.tile = (MAX_SIDE / cols.max(1)).min(if draft { 8 } else { 32 });
    if layout.tile < 4 {
        return Err(io::Error::other(
            "atlas full: author UV1 or reduce static geometry",
        ));
    }
    layout.side = cols * layout.tile;
    let mut pixels = vec![None; layout.side * layout.side];
    for (id, root, mut model) in models {
        if !reflection {
            layout.prepare_static(&id, &mut model)?;
        }
        let finest = model.meshes.iter().map(|m| m.lod).min();
        for m in model.meshes {
            let xf = root * m.transform;
            for p in m.primitives {
                let mat = p.material.and_then(|i| model.materials.get(i as usize));
                let uv = p.uv1;
                let ids: Vec<_> = p.indices.iter().map(|i| i as usize).collect();
                if !ids.len().is_multiple_of(3) || ids.iter().any(|&i| i >= p.vertices.len()) {
                    return Err(io::Error::other("invalid static mesh indices"));
                }
                for &ids in ids.as_chunks::<3>().0 {
                    let [a, b, c] = ids.map(|i| xf.transform_point3(p.vertices[i].position.into()));
                    let face = Face {
                        p: a,
                        a: b - a,
                        b: c - a,
                        n: (b - a).cross(c - a).normalize_or_zero() * xf.determinant().signum(),
                        uv: if reflection {
                            [Vec2::ZERO; 3]
                        } else {
                            ids.map(|i| Vec2::from(uv.as_ref().unwrap()[i]) * layout.side as f32)
                        },
                        albedo: mat.map_or(Vec3::ONE, |m| {
                            Vec3::from_slice(&m.base_color) * (1. - m.metallic)
                        }),
                        emission: mat
                            .map_or(Vec3::ZERO, |m| Vec3::from(m.emissive) * m.emissive_strength),
                    };
                    if !reflection {
                        raster(&face, &mut pixels, layout.side)?;
                    }
                    if Some(m.lod) == finest {
                        world.faces.push(face)
                    }
                }
            }
        }
    }
    if !world.faces.is_empty() {
        world.tree = Some(Node::build(&mut world.faces));
    }
    Ok(Prepared {
        world,
        layout,
        pixels,
    })
}

fn bake(scene: JsonScene, draft: bool, bounces: usize, out: &Path) -> io::Result<BakedGi> {
    finish(prepare(scene, draft, bounces, false, out)?, draft)
}
fn finish(prepared: Prepared, draft: bool) -> io::Result<BakedGi> {
    let Prepared {
        world,
        layout,
        pixels,
    } = prepared;
    let rays = if draft { 16 } else { 128 };
    let mut probes = Vec::new();
    for v in &layout.volumes {
        let [x, y, z] = v.dimensions()?;
        let count = x * y * z;
        if probes.len() + count > MAX_PROBES {
            return Err(io::Error::other("probe budget exceeded"));
        }
        eprintln!(
            "Tracing {count} probes, {rays} rays each, {} bounces",
            world.bounces
        );
        probes.par_extend((0..count).into_par_iter().map(|i| {
            world.probe(
                v.min
                    + Vec3::new((i % x) as f32, (i / x % y) as f32, (i / x / y) as f32) * v.spacing,
                rays,
            )
        }));
    }
    eprintln!("Baking charts into {}²", layout.side);
    let mut atlas = vec![0; pixels.len() * 4];
    atlas
        .par_chunks_mut(4)
        .zip(&pixels)
        .for_each(|(rgba, hit)| {
            if let Some((p, n)) = *hit {
                let c = world
                    .indirect(p, n, rays)
                    .clamp(Vec3::ZERO, Vec3::splat(16.));
                let m = det::max((c.max_element() * 255. / 16.).ceil(), 1.);
                rgba[..3].copy_from_slice(
                    &(c * (255. * 255. / (16. * m)))
                        .to_array()
                        .map(|x| det::round(x) as u8),
                );
                rgba[3] = m as u8;
            }
        });
    // Extrude one texel into chart gutters for bilinear filtering.
    let src = atlas.clone();
    for (i, pixel) in pixels.iter().enumerate() {
        if pixel.is_some() {
            continue;
        }
        let x = i % layout.side;
        let y = i / layout.side;
        for (dx, dy) in [
            (-1, 0),
            (1, 0),
            (0, 1),
            (0, -1),
            (-1, -1),
            (1, 1),
            (-1, 1),
            (1, -1),
        ] {
            let u = x.wrapping_add_signed(dx);
            let v = y.wrapping_add_signed(dy);
            if u / layout.tile == x / layout.tile && v / layout.tile == y / layout.tile {
                let j = v * layout.side + u;
                if pixels[j].is_some() {
                    atlas[i * 4..i * 4 + 4].copy_from_slice(&src[j * 4..j * 4 + 4]);
                    break;
                }
            }
        }
    }
    BakedGi::new(layout, probes, atlas)
}
fn raster(f: &Face, pixels: &mut [Option<(Vec3, Vec3)>], side: usize) -> io::Result<()> {
    let [a, b, c] = f.uv;
    let lo = a.min(b).min(c);
    let hi = a.max(b).max(c);
    let det = (b - a).perp_dot(c - a);
    if det.abs() < 1e-8 {
        return Err(io::Error::other("degenerate UV1 triangle"));
    }
    let mut covered = false;
    for y in lo.y as usize..=hi.y as usize {
        for x in lo.x as usize..=hi.x as usize {
            let delta = Vec2::new(x as f32, y as f32) + 0.5 - a;
            let u = delta.perp_dot(c - a) / det;
            let v = (b - a).perp_dot(delta) / det;
            if u >= -1e-5 && v >= -1e-5 && u + v <= 1.00001 {
                covered = true;
                pixels[y * side + x] = Some((f.p + f.a * u + f.b * v, f.n))
            }
        }
    }
    if !covered {
        // Preserve sub-texel islands without displacing a texel centre hit.
        let centre = (a + b + c) / 3.;
        let slot = &mut pixels[centre.y as usize * side + centre.x as usize];
        slot.get_or_insert((f.p + (f.a + f.b) / 3., f.n));
    }
    Ok(())
}

#[test]
fn bake_deterministic() {
    let source=br#"{"room":{"transform":{"translation":[0,0,0],"rotation":[0,0,0,1],"scale":[4,2,4]},"components":{"probes":{"spacing":{"kind":"m","value":{"Number":1}}},"sky":{"r":{"kind":"linear","value":{"Number":1}},"g":{"kind":"linear","value":{"Number":0.5}},"b":{"kind":"linear","value":{"Number":0.25}}}}}}"#;
    let bytes = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                let scene = JsonScene::parse("room.json".into(), source).unwrap();
                bake(scene, true, 1, Path::new("room.agi"))
                    .unwrap()
                    .encode()
                    .unwrap()
            })
    };
    let one = bytes(1);
    assert_eq!(one, bytes(3));
    let gi = BakedGi::decode(&one).unwrap();
    assert_eq!(gi.probes().len(), 75);
    assert_eq!(gi.probes()[0][0], Vec3::new(1., 0.5, 0.25));
    assert_eq!(gi.probes()[0][1], Vec3::ZERO);
}

#[test]
fn static_atlas_is_deterministic_with_generated_and_authored_charts() {
    use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
    let positions = [Vec3::ZERO, Vec3::Z, Vec3::X];
    let primitive = Primitive {
        material: None,
        bounds: Bounds {
            min: Vec3::ZERO,
            max: Vec3::X + Vec3::Z,
        },
        vertices: positions
            .map(|p| Vertex::new(p, Vec3::Y, Vec2::ZERO, [0; 4], [255, 0, 0, 0]))
            .to_vec(),
        indices: Indices::U16(vec![0, 1, 2]),
        uv_scale: [1.; 2],
        uv_offset: [0.; 2],
        uv1: None,
        colors: vec![],
    };
    let authored = Primitive {
        uv1: Some(vec![[0., 0.], [0., 1.], [1., 0.]]),
        ..primitive.clone()
    };
    let model = Model {
        meshes: vec![Mesh {
            name: String::new(),
            lod: 1,
            transform: Mat4::from_scale(Vec3::new(-1., 1., 1.)),
            skinned: false,
            primitives: vec![primitive, authored],
        }],
        ..Default::default()
    };
    let bytes = |threads| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
            .install(|| {
                let layout = Layout {
                    volumes: vec![Volume {
                        min: Vec3::new(-0.25, 0.05, 0.25),
                        max: Vec3::new(0.75, 1.05, 1.25),
                        spacing: 1.,
                    }],
                    charts: [("floor".into(), [0, 2])].into(),
                    ..Default::default()
                };
                let world = World {
                    sky: Vec3::new(2., 1., 0.),
                    bounces: 2,
                    lights: vec![(Vec3::Y, Vec3::Z, 3.)],
                    ..Default::default()
                };
                finish(
                    trace_scene(
                        world,
                        layout,
                        vec![("floor".into(), Mat4::IDENTITY, model.clone())],
                        2,
                        true,
                        false,
                    )
                    .unwrap(),
                    true,
                )
                .unwrap()
                .encode()
                .unwrap()
            })
    };
    let encoded = bytes(1);
    assert_eq!(encoded, bytes(4));
    let gi = BakedGi::decode(&encoded).unwrap();
    // Even a model with only LOD 1 reflects the blue light into nearby probes.
    assert!(gi.probes()[0][0].z > 0.);
    assert_ne!(gi.probes()[0], gi.probes()[7]);
    for x in [2, 10] {
        let at = (x + 2 * gi.layout().side) * 4;
        assert_eq!(&gi.atlas()[at..at + 4], &[254, 127, 0, 32]);
    }
}

#[test]
fn nearest_emitter_and_reflected_lights() {
    let mut world = World {
        lights: vec![(Vec3::Y, Vec3::X, 2.)],
        suns: vec![(Vec3::Y, Vec3::Z)],
        ..Default::default()
    };
    for i in 0..16 {
        world.faces.push(Face {
            p: Vec3::new(-1., -(i as f32), -1.),
            a: Vec3::Z * 4.,
            b: Vec3::X * 4.,
            n: Vec3::Y,
            uv: [Vec2::ZERO; 3],
            albedo: Vec3::splat(0.5),
            emission: Vec3::Y * (i + 1) as f32,
        });
    }
    world.tree = Some(Node::build(&mut world.faces));
    assert_eq!(world.trace(Vec3::Y, -Vec3::Y, 0), Vec3::Y);
    world.bounces = 1;
    let reflected = world.trace(Vec3::Y, -Vec3::Y, 0);
    world.lights[0].2 = 0.5;
    assert_eq!(world.trace(Vec3::Y, -Vec3::Y, 0).x, 0.);
    assert!((reflected - Vec3::new(0.140625, 1., 0.5)).length() < 0.002);
}

#[test]
fn subtexel_triangle_keeps_a_sample() {
    let f = Face {
        p: Vec3::ZERO,
        a: Vec3::Z,
        b: Vec3::X,
        n: Vec3::Y,
        uv: [Vec2::splat(1.1), Vec2::new(1.2, 1.1), Vec2::new(1.1, 1.2)],
        albedo: Vec3::ONE,
        emission: Vec3::ZERO,
    };
    let mut pixels = [None; 16];
    raster(&f, &mut pixels, 4).unwrap();
    assert_eq!(pixels[5], Some(((Vec3::Z + Vec3::X) / 3., Vec3::Y)));
}

#[cfg(unix)]
#[test]
fn reflection_preserves_scene_and_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input.json");
    let alias = dir.path().join("alias.probe");
    fs::write(&source, b"original").unwrap();
    std::os::unix::fs::symlink(&source, &alias).unwrap();
    let hard = dir.path().join("hard.probe");
    fs::hard_link(&source, &hard).unwrap();
    for out in [&source, &alias, &hard] {
        let result = run(&[
            source.display().to_string(),
            "--reflection".into(),
            "room".into(),
            "--out".into(),
            out.display().to_string(),
        ]);
        assert!(result.unwrap_err().to_string().contains("replace scene"));
        assert_eq!(fs::read(&source).unwrap(), b"original");
    }
}

#[test]
fn reflection_sees_nearest_emitter() {
    let face = |z, emission| Face {
        p: Vec3::new(-1., -1., z),
        a: Vec3::X * 3.,
        b: Vec3::Y * 3.,
        n: Vec3::Z,
        uv: [Vec2::ZERO; 3],
        albedo: Vec3::ZERO,
        emission,
    };
    let mut world = World {
        faces: vec![face(2., Vec3::X), face(1., Vec3::Y)],
        ..Default::default()
    };
    world.tree = Some(Node::build(&mut world.faces));
    assert_eq!(world.trace(Vec3::ZERO, Vec3::Z, 0), Vec3::Y);
}

#[cfg(unix)]
#[test]
fn book_reflection_scene_bakes_and_decodes() {
    let page = include_str!("../../../book/src/reflections.md");
    let scene = page
        .split_once("```json\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("room.json");
    fs::write(&file, scene).unwrap();
    let mut args = vec![
        file.display().to_string(),
        "--reflection".into(),
        "room".into(),
    ];
    assert!(run(&args).unwrap_err().to_string().contains("--out"));
    args.extend([
        "--out".into(),
        file.with_extension("probe").display().to_string(),
    ]);
    fs::write(&file, scene.replace("0.25", "1.75")).unwrap();
    assert!(run(&args).is_err());
    fs::write(&file, scene).unwrap();
    run(&args).unwrap();
    let mut nested: serde_json::Value = serde_json::from_str(scene).unwrap();
    nested["group/room"] = nested["room"].take();
    nested["group/room"]["local"] = true.into();
    nested["group"] = serde_json::json!({"transform":{"translation":[10,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"components":{}});
    nested.as_object_mut().unwrap().remove("room");
    fs::write(&file, nested.to_string()).unwrap();
    args[2] = "group/room".into();
    let nested_out = file.with_extension("nested");
    args[4] = nested_out.display().to_string();
    run(&args).unwrap();
    assert_eq!(
        amper_render::ReflectionProbe::decode(&fs::read(nested_out).unwrap())
            .unwrap()
            .bounds()
            .center,
        Vec3::new(10., 1., 0.)
    );
    args[2] = "room".into();
    let mesh = dir.path().join("mesh.glb");
    fs::write(&mesh, b"original").unwrap();
    let mut model: serde_json::Value = serde_json::from_str(scene).unwrap();
    model["room"]["components"]["mesh"] = serde_json::json!({
        "path":{"kind":"path","value":{"Text":"mesh.glb"}},
        "static":{"kind":"bool","value":{"Bool":true}}
    });
    fs::write(&file, model.to_string()).unwrap();
    *args.last_mut().unwrap() = mesh.display().to_string();
    assert!(
        run(&args)
            .unwrap_err()
            .to_string()
            .contains("replace scene input")
    );
    assert_eq!(fs::read(&mesh).unwrap(), b"original");
    let bytes = fs::read(file.with_extension("probe")).unwrap();
    let probe = amper_render::ReflectionProbe::decode(&bytes).unwrap();
    assert_eq!(probe.bounds().center, Vec3::Y);
    assert_eq!(probe.bounds().half_extent, Vec3::new(3., 1.5, 3.));
    assert_eq!(probe.bounds().blend, 0.25);
    assert_eq!(probe.rgba16f().len(), 65520);
    assert_eq!(
        probe.rgba16f()[..2],
        half::f16::from_f32(0.05).to_le_bytes()
    );
}

#[test]
fn sharp_texels_sample_distinct_reproducible_indirect_paths() {
    // A white diffuse plane in front of the capture, half shielded from the sky.
    let plane = Face {
        p: Vec3::new(-4., -4., 1.),
        a: Vec3::X * 12.,
        b: Vec3::Y * 12.,
        n: Vec3::Z,
        uv: [Vec2::ZERO; 3],
        albedo: Vec3::ONE,
        emission: Vec3::ZERO,
    };
    let shield = Face {
        p: Vec3::new(0., -10., -1.),
        a: Vec3::X * 30.,
        b: Vec3::Y * 30.,
        n: Vec3::Z,
        albedo: Vec3::ZERO,
        ..plane
    };
    let mut world = World {
        faces: vec![plane, shield],
        sky: Vec3::ONE,
        bounces: 1,
        ..Default::default()
    };
    world.tree = Some(Node::build(&mut world.faces));
    let probe = amper_render::ProbeBox {
        center: Vec3::ZERO,
        half_extent: Vec3::ONE,
        blend: 0.,
        resolution: 8,
    };
    let bake = || {
        crate::bake_probes::capture(probe, true, |d, seed| world.trace(Vec3::ZERO, d, seed))
            .unwrap()
    };
    let bytes = bake();
    assert_eq!(bytes, bake());
    let cube = amper_render::ReflectionProbe::decode(&bytes).unwrap();
    // A single reused bounce direction would make each column constant.
    let red = |x, y| cube.rgba16f()[((4 * 64 + x + y * 8) * 8 + 1) as usize];
    assert!((0..8).any(|x| (1..8).any(|y| red(x, y) != red(x, 0))));
}

#[test]
fn round6_local_model_and_probe() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = amper_assets::write_zpak(
        &amper_render::primitives::cuboid(),
        1,
        &amper_assets::TexturePacking::default(),
    )
    .unwrap();
    fs::write(dir.path().join("box.zpak"), bytes).unwrap();
    let source=br#"{
        "a":{"transform":{"translation":[10,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},"components":{}},
        "a/item":{
            "local":true,
            "transform":{"translation":[2,0,0],"rotation":[0,0,0,1],"scale":[1,1,1]},
            "components":{
                "probes":{"spacing":{"kind":"m","value":{"Number":1}}},
                "mesh":{"static":{"kind":"bool","value":{"Bool":true}},"path":{"kind":"path","value":{"Text":"box.zpak"}}},
                "point":{"r":{"kind":"linear","value":{"Number":1}},"g":{"kind":"linear","value":{"Number":1}},"b":{"kind":"linear","value":{"Number":1}},"radius":{"kind":"m","value":{"Number":3}}}
            }
        }
    }"#;
    let scene = JsonScene::parse(dir.path().join("scene.json"), source).unwrap();
    let prepared = prepare(scene, true, 1, true, &dir.path().join("out")).unwrap();
    assert_eq!(prepared.world.lights[0].0.x, 12.);
    assert_eq!(prepared.layout.volumes[0].min.x, 11.5);
    assert!(!prepared.world.faces.is_empty());
    assert!(
        prepared
            .world
            .faces
            .iter()
            .all(|f| (f.p.x - 12.).abs() <= 1.)
    );
}
