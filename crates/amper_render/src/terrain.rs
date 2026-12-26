//! Register a height field once, then submit visible chunks each frame.
use crate::{
    Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset, RenderSetup, Scene,
    primitives,
};
use amper_assets::{
    Mip, Texture,
    terrain::{CHUNK, Terrain},
};
use glam::{Affine3A, Mat4, Vec3, Vec4};
use std::sync::Arc;

/// Surface lighting model used for terrain chunks.
#[derive(Clone, Copy, Debug)]
pub enum Shading {
    /// Use the stylized terrain material.
    Stylized,
    /// Shade the terrain with physically based lighting.
    Pbr,
}

struct Chunk {
    center: Vec3,
    half: Vec3,
    first: ModelId,
    cut: bool,
}

/// Registered height-field chunks with multiple mesh detail levels for distance-based drawing.
pub struct Landscape {
    chunks: Vec<Chunk>,
    range: f32,
    /// Mesh and shared texture payload, excluding driver and pipeline overhead.
    pub gpu_bytes: usize,
}

impl Landscape {
    /// Reserve three consecutive model IDs per chunk, starting at first.
    pub fn register(
        setup: &mut RenderSetup,
        terrain: &Terrain,
        first: ModelId,
        shading: Shading,
        webgl2: bool,
    ) -> Self {
        Self::register_region(
            setup,
            terrain,
            first,
            shading,
            webgl2,
            [0..usize::MAX, 0..usize::MAX],
        )
    }

    /// Build only the requested half-open X/Z chunk ranges, in world coordinates.
    pub fn register_region(
        setup: &mut RenderSetup,
        terrain: &Terrain,
        first: ModelId,
        shading: Shading,
        webgl2: bool,
        [xs, zs]: [std::ops::Range<usize>; 2],
    ) -> Self {
        let [w, d] = terrain.dimensions().map(|n| n - 1);
        let side = CHUNK as f32 * terrain.spacing();
        let preset = if webgl2 && terrain.layers().len() > 4 {
            setup.preset.fallback()
        } else {
            setup.preset
        };
        let range = side
            * match preset {
                Preset::High => 3.,
                Preset::Medium => 2.,
                Preset::Mobile => 1.,
            };
        let (module, maps) = material(terrain, setup.preset, shading, webgl2);
        let mut gpu_bytes = maps
            .iter()
            .flat_map(|m| &m.mips)
            .map(|m| m.bytes.len())
            .sum::<usize>();
        let mut chunks = Vec::new();
        let mut models = Vec::new();
        for row in zs.start..zs.end.min(d / CHUNK) {
            let z = row * CHUNK;
            for col in xs.start..xs.end.min(w / CHUNK) {
                let x = col * CHUNK;
                let id = ModelId(first.0 + 3 * chunks.len() as u32);
                let holes = (z..z + CHUNK)
                    .map(|j| (x..x + CHUNK).filter(|&i| terrain.hole(i, j)).count())
                    .sum::<usize>();
                if holes == CHUNK * CHUNK {
                    continue;
                }
                // Keep a full-detail rim around holes touching a chunk boundary.
                let cut = holes > 0
                    || (0..CHUNK).any(|i| {
                        terrain.hole(x.saturating_sub(1), z + i)
                            || terrain.hole(x + CHUNK, z + i)
                            || terrain.hole(x + i, z.saturating_sub(1))
                            || terrain.hole(x + i, z + CHUNK)
                    });
                let mut low = f32::INFINITY;
                let mut high = f32::NEG_INFINITY;
                for j in z..=z + CHUNK {
                    for i in x..=x + CHUNK {
                        let h = terrain.sample(i, j);
                        low = low.min(h);
                        high = high.max(h);
                    }
                }
                let bottom = low - terrain.spacing();
                let half = Vec3::new(side, high - bottom, side) * 0.5;
                chunks.push(Chunk {
                    first: id,
                    cut,
                    half,
                    center: Vec3::new(
                        x as f32 * terrain.spacing(),
                        bottom,
                        z as f32 * terrain.spacing(),
                    ) + half,
                });
                for level in 0..if cut { 1 } else { 3 } {
                    let (vertices, indices) = mesh(terrain, x, z, 1 << level, bottom);
                    gpu_bytes += std::mem::size_of_val(vertices.as_slice()) + indices.len() * 2;
                    models.push((ModelId(id.0 + level), primitives::model(vertices, indices)));
                }
            }
        }
        // Cut chunks leave gaps between IDs. Replace only the levels we built.
        if !models.is_empty() {
            amper_client_core::heap_scope!(Render);
            let keep = |id: ModelId| models.binary_search_by_key(&id.0, |(m, _)| m.0).is_err();
            setup.models.retain(|(id, _)| keep(*id));
            setup.static_models.retain(|model| keep(model.id));
            setup.emissive_models.retain(|id| keep(*id));
            setup.modules.retain(|entry| keep(entry.id));
            debug_assert!(module.textures.is_empty());
            let module = Arc::new(module);
            setup
                .modules
                .extend(models.iter().map(|(id, _)| crate::renderer::ModuleEntry {
                    id: *id,
                    module: Arc::clone(&module),
                    owned: Vec::new(),
                    shared: maps.clone(),
                }));
            setup.models.extend(models);
            setup.textures_changed();
        }
        Self {
            chunks,
            range,
            gpu_bytes,
        }
    }

    /// Approximate diffuse colour from the same splat weights and tiled
    /// layer textures that the terrain shader uses.
    pub fn gi_albedo(field: &Terrain, x: usize, z: usize) -> Vec3 {
        let [w, d] = field.dimensions();
        let uv = glam::Vec2::new(x as f32, z as f32) * (field.spacing() / field.tile_metres());
        let mut sum = Vec3::ZERO;
        let mut total = 0.;
        for (i, layer) in field.layers().iter().enumerate() {
            let map = &field.splats()[i / 4].mips[0];
            let index = 4
                * ((z * map.height as usize / d) * map.width as usize + x * map.width as usize / w)
                + i % 4;
            let weight = f32::from(map.bytes[index]);
            if weight > 0. {
                sum += crate::gi::texel(layer, uv).truncate() * weight;
                total += weight;
            }
        }
        if total > 0. {
            sum / total
        } else {
            crate::gi::texel(&field.layers()[0], uv).truncate()
        }
    }
    /// Submit the full-resolution height field near a GI grid, including
    /// terrain outside the camera frustum. Match the mesh diagonal and holes.
    pub fn submit_gi(scene: &mut Scene, field: &Terrain, eye: Vec3) {
        let Some((volume, _)) = scene.gi_volume else {
            return;
        };
        let [width, depth] = field.dimensions();
        let spacing = field.spacing();
        let radius = crate::gi::grids(scene)
            .into_iter()
            .flatten()
            .map(|(v, _)| v.spacing)
            .fold(volume.spacing, f32::max)
            * 10.;
        // Stable submission bounds prevent a sub-cell camera move from
        // rebuilding the entire terrain layer.
        let snap = volume.spacing * 2.;
        let eye = (eye / snap).round() * snap;
        let radius = radius + snap;
        let range = |center: f32, n: usize| {
            ((center - radius) / spacing) as usize
                ..(((center + radius) / spacing).ceil() as usize).min(n - 1)
        };
        let point = |x: usize, z: usize| {
            Vec3::new(x as f32 * spacing, field.sample(x, z), z as f32 * spacing)
        };
        for z in range(eye.z, depth) {
            for x in range(eye.x, width) {
                if !field.hole(x, z) {
                    let a = point(x, z);
                    let b = point(x + 1, z);
                    let c = point(x, z + 1);
                    let d = point(x + 1, z + 1);
                    let rgb = Self::gi_albedo(field, x, z);
                    scene
                        .gi_terrain
                        .extend([([a, c, b], rgb), ([b, c, d], rgb)]);
                }
            }
        }
    }

    /// Use the same zero-to-one clip matrix and eye as FrameGpu.
    pub fn draw(&self, scene: &mut Scene, view_projection: Mat4, eye: Vec3) {
        self.draw_with_lod_counts(scene, view_projection, eye);
    }

    /// Draw and return visible chunk counts from finest to coarsest detail.
    pub fn draw_with_lod_counts(
        &self,
        scene: &mut Scene,
        view_projection: Mat4,
        eye: Vec3,
    ) -> [usize; 3] {
        let mut counts = [0; 3];
        let [x, y, z, w] = view_projection
            .transpose()
            .to_cols_array_2d()
            .map(Vec4::from_array);
        let planes = [w + x, w - x, w + y, w - y, z, w - z];
        for chunk in &self.chunks {
            if planes
                .iter()
                .any(|p| p.dot(chunk.center.extend(1.)) + p.truncate().abs().dot(chunk.half) < 0.)
            {
                continue;
            }
            let distance = ((eye - chunk.center).abs() - chunk.half)
                .max(Vec3::ZERO)
                .length();
            let level = u32::from(distance > self.range) + u32::from(distance > self.range * 2.);
            counts[level as usize] += 1;
            scene.mesh(
                ModelId(chunk.first.0 + if chunk.cut { 0 } else { level }),
                Affine3A::IDENTITY,
                &Look::default(),
            );
        }
        counts
    }
}

fn mesh(
    t: &Terrain,
    x: usize,
    z: usize,
    step: usize,
    bottom: f32,
) -> (Vec<amper_assets::Vertex>, Vec<u16>) {
    let [w, d] = t.dimensions().map(|n| n - 1);
    let n = (CHUNK / step) as u16;
    let row = n + 1;
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let s = t.spacing();
    for j in 0..=n {
        for i in 0..=n {
            let a = x + i as usize * step;
            let b = z + j as usize * step;
            let normal = Vec3::new(
                t.sample(a.saturating_sub(1), b) - t.sample((a + 1).min(w), b),
                2. * s,
                t.sample(a, b.saturating_sub(1)) - t.sample(a, (b + 1).min(d)),
            );
            vertices.push(primitives::vertex(
                Vec3::new(a as f32 * s, t.sample(a, b), b as f32 * s),
                normal,
            ));
            if i < n && j < n && !t.hole(a, b) {
                let k = j * row + i;
                indices.extend([k, k + row, k + 1, k + 1, k + row, k + row + 1]);
            }
        }
    }
    // Each edge descends below all its samples, including those skipped at coarse LOD.
    for (start, delta) in [
        (0, 1),
        (n, row),
        (row * row - 1, u16::MAX),
        (n * row, 0u16.wrapping_sub(row)),
    ] {
        let mut top = start;
        for i in 0..=n {
            let mut v = vertices[top as usize];
            v.position[1] = bottom;
            let base = vertices.len() as u16;
            vertices.push(v);
            if i < n {
                let next = top.wrapping_add(delta);
                let cell = |a: u16, b: u16| usize::from(a.min(b).min(n - 1)) * step;
                if !t.hole(
                    x + cell(top % row, next % row),
                    z + cell(top / row, next / row),
                ) {
                    indices.extend([top, next, base, next, base + 1, base]);
                }
                top = next;
            }
        }
    }
    (vertices, indices)
}

// One repeating texel around each tile keeps bilinear footprints inside its cell.
fn atlas(layers: &[Texture]) -> Texture {
    let tile = &layers[0].mips[0];
    let (w, h) = (tile.width + 2, tile.height + 2);
    let cols = (layers.len() as u32).min(4);
    let width = cols * w;
    let height = (layers.len() as u32).div_ceil(cols) * h;
    let mut bytes = vec![0; (width * height * 4) as usize];
    for (i, layer) in layers.iter().enumerate() {
        let i = i as u32;
        for y in 0..h {
            for x in 0..w {
                let src = (((y + h - 3) % (h - 2) * (w - 2) + (x + w - 3) % (w - 2)) * 4) as usize;
                let dst = (((i / cols * h + y) * width + i % cols * w + x) * 4) as usize;
                bytes[dst..dst + 4].copy_from_slice(&layer.mips[0].bytes[src..src + 4]);
            }
        }
    }
    Texture {
        name: "terrain atlas".into(),
        mips: vec![Mip {
            width,
            height,
            bytes,
        }],
        ..layers[0].clone()
    }
}

// Keep two weight bindings even with eight RGBA maps.
fn packed_weights(maps: &[Texture]) -> Texture {
    let mut out = maps[0].clone();
    out.mips.truncate(1);
    let level = &mut out.mips[0];
    let (w, h) = (level.width as usize, level.height as usize);
    level.width *= 2;
    level.height *= 2;
    level.bytes = vec![0; 16 * w * h];
    for (i, map) in maps.iter().enumerate() {
        for y in 0..h {
            let dst = ((i / 2 * h + y) * 2 * w + i % 2 * w) * 4;
            let src = y * w * 4;
            level.bytes[dst..dst + w * 4].copy_from_slice(&map.mips[0].bytes[src..src + w * 4]);
        }
    }
    out
}

fn material(
    t: &Terrain,
    preset: Preset,
    shading: Shading,
    webgl2: bool,
) -> (MaterialModule, Vec<Arc<Texture>>) {
    let low = webgl2 || preset == Preset::Mobile;
    let count = t.layers().len().min(if low { 4 } else { 32 });
    let mut maps = vec![
        Arc::new(atlas(&t.layers()[..count])),
        Arc::new(if low {
            t.mobile_splat().clone()
        } else if count > 8 {
            packed_weights(&t.splats()[..4.min(t.splats().len())])
        } else {
            t.splats()[0].clone()
        }),
    ];
    let second = if count > 8 && count <= 16 {
        ""
    } else if count > 4 {
        maps.push(Arc::new(if count > 16 {
            packed_weights(&t.splats()[4..])
        } else {
            t.splats()[1].clone()
        }));
        "@group(1) @binding(8) var splat_b: texture_2d<f32>;"
    } else {
        ""
    };
    let [w, d] = t.dimensions().map(|n| (n - 1) as f32 * t.spacing());
    let tile = &t.layers()[0].mips[0];
    let mut source = format!(
        "{second}
    const FIELD = vec2<f32>({w:?},{d:?});
    const TILE = vec2<f32>({:?},{:?});
    const PERIOD = {:?};
    const COUNT = {count}u;
    const TRIPLANAR = {};
    const PBR_TERRAIN = {};
    ",
        tile.width as f32,
        tile.height as f32,
        t.tile_metres(),
        !low,
        matches!(shading, Shading::Pbr)
    );
    let detail = !low && matches!(shading, Shading::Pbr) && !t.detail().is_empty();
    if detail {
        let binding = 6 + maps.len();
        maps.push(Arc::new(atlas(t.detail())));
        source.push_str(&format!(
            "@group(1) @binding({binding}) var terrain_detail: texture_2d<f32>;\n"
        ));
        source.push_str("var<private> terrain_roughness: f32 = 1.0;\n");
        source.push_str(&crate::geometry::DEFAULT_MATERIAL_WGSL.replace(
            "let rough = saturate(surface.params.w * mr.g);",
            "let rough = terrain_roughness;",
        ));
    } else {
        source.push_str(crate::geometry::DEFAULT_MATERIAL_WGSL);
    }
    // Terrain has no material occlusion or emission maps. Fold their white
    // defaults into the shader so both shadow maps and four terrain maps
    // fit the WebGPU minimum of sixteen fragment textures.
    source = source
        .replace(
            "textureSample(occlusion_map, ao_sampler, material_uv(v, 8u)).r",
            "1.0",
        )
        .replace(
            "textureSample(glow_map, glow_sampler, material_uv(v, 16u)).rgb",
            "vec3(1.0)",
        );
    let with_detail = |code: &'static str| if detail { code } else { "" };
    let weights = if count > 8 {
        let mut calls = Vec::new();
        for i in 0..count.div_ceil(4) {
            let tex = if i < 4 { "splat_a" } else { "splat_b" };
            calls.push(format!(
                "terrain_weights({tex}, (clamp(uv, edge, 1.0-edge) + vec2<f32>({}.0,{}.0))*0.5)",
                i % 2,
                i % 4 / 2
            ));
        }
        format!(
            "let edge = 1.0 / vec2<f32>(textureDimensions(splat_a)); let weights = array({});",
            calls.join(",")
        )
    } else {
        let second = if count > 4 {
            "terrain_weights(splat_b, uv)"
        } else {
            "vec4(0.0)"
        };
        format!("let weights = array(terrain_weights(splat_a, uv), {second});")
    };
    let (periods, layer, base) = if (0..count).any(|i| t.period(i) != t.tile_metres()) {
        let periods = (0..count)
            .map(|i| format!("{:?}", t.period(i)))
            .collect::<Vec<_>>()
            .join(",");
        (
            format!("let periods = array({periods});"),
            "let p = v.world / periods[i]; ",
            "v.world.xz / periods[0]",
        )
    } else {
        ("let p = v.world / PERIOD;".to_owned(), "", "p.xz")
    };
    source.push_str(
        &include_str!("../shaders/terrain.wgsl")
            .replace("WEIGHT_SETUP", &weights)
            .replace("SAMPLE_COUNT", if count > 8 { "32" } else { "8" })
            .replace("PERIOD_SETUP", &periods)
            .replace("LAYER_SETUP", layer)
            .replace("BASE_UV", base)
            .replace("DETAIL_ARRAY",with_detail("var details: array<vec4<f32>, 32>; "))
            .replace("DETAIL_SAMPLE",with_detail(include_str!("../shaders/terrain_detail.wgsl")))
            .replace("DETAIL_SUM",with_detail("var surface_sum = vec4(0.0); "))
            .replace("DETAIL_ADD",with_detail("surface_sum += details[i] * amount; "))
            .replace("DETAIL_APPLY",with_detail("var shaded = v; if sum.a > 0.0 { shaded.normal = normalize(n + surface_sum.xyz / sum.a); terrain_roughness = clamp(surface_sum.w / sum.a, 0.04, 1.0); } "))
            .replace("SURFACE_VERTEX",if detail{"shaded"}else{"v"}),
    );
    (
        MaterialModule {
            label: "terrain".into(),
            source: source.into(),
            passes: vec![
                MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None),
                MaterialPass::new(
                    MaterialPhase::Opaque,
                    "mesh_vertex",
                    Some("terrain_fragment"),
                ),
            ],
            textures: vec![],
        },
        maps,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::terrain::Manifest;
    use naga::{back::glsl, valid};

    fn field() -> Terrain {
        layers(8)
    }
    fn layers(count: usize) -> Terrain {
        Manifest {
            heightmap: "height".into(),
            spacing: 1.,
            elevation: [0., 255.],
            splats: vec!["s".into(); count.div_ceil(4)],
            layers: vec!["tile".into(); count],
            tile_metres: 1.,
            periods: vec![2.],
            strokes: vec![],
            detail: if count > 8 {
                vec!["detail".into(); count]
            } else {
                vec![]
            },
        }
        .load(|name| {
            let mut bytes = vec![];
            let gray = name == "height";
            let mut encoder = png::Encoder::new(&mut bytes, 65, 33);
            encoder.set_color(if gray {
                png::ColorType::Grayscale
            } else {
                png::ColorType::Rgba
            });
            let mut data = vec![0; 65 * 33 * if gray { 1 } else { 4 }];
            data[65 + 32] = 255;
            encoder.write_header()?.write_image_data(&data)?;
            Ok(bytes)
        })
        .unwrap()
    }

    #[test]
    fn field_levels_share_one_shader_allocation() {
        let mut setup = RenderSetup::default();
        let terrain = field();
        Landscape::register(&mut setup, &terrain, ModelId(10), Shading::Pbr, false);
        assert_eq!(setup.modules.len(), 6);
        let source = setup.modules[0].module.source.as_ptr();
        for entry in &setup.modules {
            assert_eq!(entry.module.source.as_ptr(), source);
        }
        // Editing one level should add exactly one private module.
        let before = setup.presentation_copy_bytes();
        let private = Arc::make_mut(&mut setup.modules[0].module);
        let extra = std::mem::size_of_val(private) + private.cpu_bytes();
        assert_eq!(setup.presentation_copy_bytes(), before + extra);
    }

    #[test]
    fn strokes_cross_chunks_and_cut_matching_collision_and_triangles() {
        use amper_assets::terrain::{Stroke, Tool};
        let mut t = field();
        let mut b = Stroke {
            tool: Tool::Raise,
            radius: 2.,
            strength: 1.,
            falloff: 1.,
            points: vec![],
        };
        t.dab(&b, [32, 16]).unwrap();
        assert_eq!(t.sample(31, 16), 0.5);
        assert_eq!(t.sample(33, 16), 0.5);
        b.tool = Tool::Smooth;
        t.dab(&b, [32, 16]).unwrap();
        assert_eq!(t.sample(32, 16), 0.5);
        b.tool = Tool::Paint(6);
        t.dab(&b, [32, 16]).unwrap();
        assert_eq!(t.splats()[1].mips[0].bytes[(65 * 16 + 32) * 4 + 2], 255);
        let before = mesh(&t, 32, 0, 1, -1.).1.len();
        b.tool = Tool::Cut;
        t.dab(&b, [32, 16]).unwrap();
        assert_eq!(t.height_at(32.5, 16.5), None);
        assert!(!t.walkable_cells([1, 0], 1.).unwrap()[16 * 32]);
        assert!(mesh(&t, 32, 0, 1, -1.).1.len() < before);
        b.tool = Tool::Fill;
        t.dab(&b, [32, 16]).unwrap();
        assert!(t.height_at(32.5, 16.5).is_some());
        assert_eq!(mesh(&t, 32, 0, 1, -1.).1.len(), before);
    }

    #[test]
    fn splat_quadrants_and_fallback_preserve_channel_order() {
        use amper_assets::terrain::{Stroke, StrokeUndo, Tool};
        let mut t = layers(32);
        let mut b = Stroke {
            tool: Tool::Paint(2),
            radius: 2.,
            falloff: 1.,
            strength: 1.,
            points: vec![],
        };
        t.dab(&b, [32, 16]).unwrap();
        let mut changes = StrokeUndo::default();
        for i in 16..32 {
            b.tool = Tool::Paint(i);
            t.dab_with_undo(&b, [32, 16], Some(&mut changes)).unwrap();
            let packed = packed_weights(&t.splats()[4..]);
            let x = 32 + 65 * (i / 4 % 2);
            let z = 16 + 33 * (i / 8 % 2);
            assert_eq!(packed.mips[0].bytes[4 * (z * 130 + x) + i % 4], 255);
            assert_eq!(t.mobile_splat().mips[0].bytes[(65 * 16 + 32) * 4 + 2], 255);
        }
        assert!(changes.restore(&mut t));
        assert_eq!(t.splats()[0].mips[0].bytes[(65 * 16 + 32) * 4 + 2], 255);
        assert_eq!(t.splats()[7].mips[0].bytes[(65 * 16 + 32) * 4 + 3], 0);
        b.tool = Tool::Cut;
        b.radius = 1.;
        t.dab(&b, [64, 32]).unwrap();
        assert_eq!(t.height_at(64., 32.), None);
    }

    #[test]
    fn full_palette_validates() {
        for count in [9, 16, 17, 32] {
            let t = layers(count);
            let (module, maps) = material(&t, Preset::High, Shading::Pbr, false);
            assert!(maps.len() <= 4);
            let source = module.wgsl_source(Preset::High, false);
            let shader = naga::front::wgsl::parse_str(&source)
                .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
            valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
                .validate(&shader)
                .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        }
    }
    #[test]
    fn skirts_cover_a_peak_skipped_by_the_neighbor() {
        let t = field();
        for (x, step) in [(0, 1), (32, 4)] {
            let (vertices, indices) = mesh(&t, x, 0, step, -1.);
            let side = CHUNK / step + 1;
            assert_eq!(vertices.len(), side * side + 4 * side);
            assert!(vertices[side * side..].iter().all(|v| v.position[1] == -1.));
            assert!(indices.iter().all(|&i| usize::from(i) < vertices.len()));
            assert_eq!(indices.len(), 6 * ((side - 1).pow(2) + 4 * (side - 1)));
            assert_eq!(vertices.iter().any(|v| v.position[1] == 255.), step == 1);
        }
    }

    #[test]
    fn terrain_shaders_validate_and_translate() {
        let t = field();
        for gl in [false, true] {
            for shading in [Shading::Stylized, Shading::Pbr] {
                let preset = if gl { Preset::Medium } else { Preset::High };
                let (module, maps) = material(&t, preset, shading, gl);
                module.validate_texture_budget(4, 16).unwrap();
                assert_eq!(maps.len(), if gl { 2 } else { 3 });
                let source = module.wgsl_source(preset, gl);
                let shader = naga::front::wgsl::parse_str(&source)
                    .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
                let info = valid::Validator::new(
                    valid::ValidationFlags::all(),
                    valid::Capabilities::empty(),
                )
                .validate(&shader)
                .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
                if gl {
                    let options = glsl::Options {
                        version: glsl::Version::new_gles(300),
                        ..Default::default()
                    };
                    let pipeline = glsl::PipelineOptions {
                        shader_stage: naga::ShaderStage::Fragment,
                        entry_point: "terrain_fragment".into(),
                        multiview: None,
                    };
                    assert!(
                        shader.global_variables.iter().all(|(_, var)| !matches!(
                            var.space,
                            naga::AddressSpace::Storage { .. }
                        ))
                    );
                    let mut output = String::new();
                    glsl::Writer::new(
                        &mut output,
                        &shader,
                        &info,
                        &options,
                        &pipeline,
                        Default::default(),
                    )
                    .and_then(|mut w| w.write())
                    .unwrap();
                    assert!(output.contains("sampler2DArray"));
                }
            }
        }
    }
}

pub mod stream;
