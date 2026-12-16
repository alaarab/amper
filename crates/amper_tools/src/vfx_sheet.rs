//! Visual effect sheets, overlap checks and benchmarks.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::BufReader,
    path::{Component, Path, PathBuf},
};

use amper_assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client::{
    DataPath, Error,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    capture::{CameraMatrices, Capture, FixedStep, Image},
    glam::{Affine3A, Mat4, Vec2, Vec3, Vec4},
    headless::{Gpu, Headless, HeadlessConfig},
    render::{FrameInputs, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId},
    vfx::{Anchor, LiveParams, Quad, RecipeId, Shape, SpawnParams, Telegraph, VfxHandle},
};
use amper_tools::golden::{self, Backend, GoldenGame, SceneManifest};
use serde::Deserialize;
use serde_json::{Value, json};

const AGES: [f64; 3] = [0.1, 0.3, 0.6];
const CELL: u32 = 320;
const GROUND: ModelId = ModelId(0x8000_0000);
const USAGE: &str = "amper vfx-sheet --recipes <bundle.json> --assets <root> --out <dir> [--backend lavapipe|gl|any] <recipe-id>...
       amper vfx-sheet --check-overlap <scene-dir> <out-dir> <backend>
       amper vfx-sheet --render-overlap <manifest> <output.png> <backend>
       amper vfx-sheet --bench <frames> <backend>";

/// Generate effect sheets, render or compare overlap scenes, or benchmark a frame count.
///
/// # Errors
///
/// Reports invalid arguments, rendering or output errors and failed overlap comparisons.
///
/// # Panics
///
/// Panics if a benchmark warm-up frame fails. Measured frame failures return errors.
pub fn run(args: &[String]) -> Result<(), Error> {
    match args {
        [mode, dir, output, gpu] if mode == "--check-overlap" => {
            let report = golden::run(&Overlap, Path::new(dir), Path::new(output), backend(gpu)?)?;
            if !report.passed() {
                return Err("VFX overlap golden regressed".into());
            }
            println!("{} VFX overlap golden(s) passed", report.scenes.len());
            Ok(())
        }
        [mode, manifest, output, gpu] if mode == "--render-overlap" => {
            golden::render_scene(&Overlap, Path::new(manifest), backend(gpu)?)?.save_png(output)
        }
        [mode, frames, gpu] if mode == "--bench" => bench(frames.parse()?, backend(gpu)?),
        _ => sheets(args),
    }
}

fn backend(name: &str) -> Result<Backend, Error> {
    match name {
        "lavapipe" => Ok(Backend::Lavapipe),
        "gl" => Ok(Backend::Gl),
        "any" => Ok(Backend::Any),
        _ => Err(format!("unknown VFX capture backend {name}").into()),
    }
}

fn gpu(backend: Backend) -> Gpu {
    match backend {
        Backend::Lavapipe => Gpu::Lavapipe,
        Backend::Gl => Gpu::Gl,
        Backend::Any => Gpu::Any,
    }
}

fn sheets(args: &[String]) -> Result<(), Error> {
    let mut path = None;
    let mut assets = None;
    let mut out = None;
    let mut selected = Backend::Lavapipe;
    let mut ids = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--recipes" => path = Some(args.next().ok_or(USAGE)?),
            "--assets" => assets = Some(args.next().ok_or(USAGE)?),
            "--out" => out = Some(args.next().ok_or(USAGE)?),
            "--backend" => selected = backend(args.next().ok_or(USAGE)?)?,
            "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            _ if !arg.starts_with('-') => ids.push(arg.as_str()),
            _ => return Err(USAGE.into()),
        }
    }
    let (Some(path), Some(assets), Some(out)) = (path, assets, out) else {
        return Err(USAGE.into());
    };
    if ids.is_empty() {
        return Err(USAGE.into());
    }
    let document: Value = DataPath::new(path).json()?;
    let entries = if let Some(bundle) = document.get("recipes") {
        bundle
            .as_array()
            .ok_or("invalid VFX recipe bundle")?
            .as_slice()
    } else if let Some(list) = document.as_array() {
        list.as_slice()
    } else {
        std::slice::from_ref(&document)
    };
    let recipes: BTreeMap<_, _> = entries
        .iter()
        .filter_map(|value| Some((value.get("recipe")?.as_str()?, value)))
        .collect();
    for id in &ids {
        if !recipes.contains_key(id) {
            return Err(format!("unknown VFX recipe {id}").into());
        }
    }
    fs::create_dir_all(out)?;
    let mut report = Vec::with_capacity(ids.len());
    for (index, id) in ids.into_iter().enumerate() {
        let recipe = recipes[id];
        let filename = format!("{:02}-{}.png", index + 1, safe_name(id));
        let output = Path::new(out).join(&filename);
        let missing = sheet(recipe, id, Path::new(assets), &output, selected)?;
        println!(
            "{}{}",
            output.display(),
            if missing.is_empty() {
                ""
            } else {
                " (missing assets)"
            }
        );
        report.push(json!({"recipe": id, "png": filename, "missing_assets": missing}));
    }
    fs::write(
        Path::new(out).join("sheets.json"),
        serde_json::to_vec_pretty(&json!({
            "backend": selected, "ages_seconds": AGES, "sheets": report
        }))?,
    )?;
    Ok(())
}

fn safe_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn sheet(
    recipe: &Value,
    id: &str,
    root: &Path,
    output: &Path,
    backend: Backend,
) -> Result<Vec<String>, Error> {
    let mut missing = Vec::new();
    let camera = camera();
    let mut capture = Capture::new(
        HeadlessConfig {
            gpu: gpu(backend),
            size: [CELL; 2],
            ..Default::default()
        },
        FixedStep::new(0, 0.0, 60, 60)?,
        Some(camera),
        false,
        |cx| {
            install_ground(cx);
            cx.render.frame_inputs.view = Some(camera.view);
            cx.vfx.load_recipes(&DataPath::from_bytes(
                "vfx-sheet.json",
                serde_json::to_vec(recipe)?,
                0,
            ))?;
            missing.extend(
                cx.vfx
                    .prepare_meshes(cx.render, GROUND.0 + 1, |name| {
                        let path = asset_path(root, name)?;
                        if path.try_exists()? {
                            Ok(Some(amper_assets::read_model(&DataPath::new(path), None)?))
                        } else {
                            Ok(None)
                        }
                    })?
                    .1,
            );
            let mut names = BTreeSet::new();
            if let Some(layers) = recipe["layers"].as_array() {
                for layer in layers {
                    for fields in layer.as_object().into_iter().flat_map(|obj| obj.values()) {
                        for item in [
                            &fields["atlas"],
                            &fields["low_res"]["atlas"],
                            &fields["texture"],
                        ] {
                            if let Some(name) = item.as_str() {
                                names.insert(name);
                            }
                        }
                    }
                }
            }
            for name in names {
                let path = asset_path(root, name)?;
                if path.try_exists()? {
                    let ([w, h], rgba) = rgba_png(&path)?;
                    cx.vfx.register_texture(name, [w, h], rgba)?;
                } else {
                    missing.push(name.into());
                }
            }
            let anchor = preview_anchor(recipe["anchor"].as_str().unwrap_or_default());
            let params = SpawnParams {
                color: Some([0.45, 0.67, 1.0]),
                accent: [[0.35, 0.54, 1.0], [1.0, 0.48, 0.2]],
                size: 1.2,
                seed: 17,
                ..Default::default()
            };
            Ok(Preview {
                recipe: cx.vfx.recipe(id).ok_or("VFX recipe failed to register")?,
                anchor,
                params,
                handle: None,
                camera,
            })
        },
    )?;
    for _ in AGES {
        capture.push_frame()?;
    }
    let mut image = Image {
        width: CELL * 3,
        height: CELL,
        rgba: vec![0; (CELL * CELL * 3 * 4) as usize],
    };
    let row = CELL as usize * 4;
    for column in 0..AGES.len() {
        let frame = capture
            .read_frame()?
            .ok_or("missing VFX contact-sheet frame")?;
        for (y, data) in frame.rgba.chunks_exact(row).enumerate() {
            let start = (y * 3 + column) * row;
            image.rgba[start..start + row].copy_from_slice(data);
        }
    }
    image.save_png(output)?;
    Ok(missing)
}

fn asset_path(root: &Path, asset: &str) -> Result<PathBuf, Error> {
    let name = Path::new(asset);
    if name
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("VFX asset must be relative to the asset root: {asset}").into());
    }
    Ok(root.join(name))
}

fn rgba_png(path: &Path) -> Result<([u32; 2], Vec<u8>), Error> {
    let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info()?;
    let mut decoded = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or("VFX atlas exceeds PNG decoder size")?
    ];
    let info = reader.next_frame(&mut decoded)?;
    let data = &decoded[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::Indexed => return Err("PNG palette was not expanded".into()),
    };
    Ok(([info.width, info.height], rgba))
}

fn camera() -> CameraMatrices {
    let eye = Vec3::new(3.3, 5.2, 6.4);
    let back = (eye - Vec3::Y * 0.3).normalize();
    let right = Vec3::Y.cross(back).normalize();
    let up = back.cross(right);
    let row = |axis: Vec3| axis.extend(-axis.dot(eye));
    let depth = 1.0 / (0.1 - 30.0);
    CameraMatrices {
        view: Mat4::from_rows(row(right), row(up), row(back), Vec4::W),
        projection: Mat4::from_cols(
            Vec4::X / 2.4,
            Vec4::Y / 2.4,
            Vec4::Z * depth,
            Vec4::new(0.0, 0.0, 0.1 * depth, 1.0),
        ),
    }
}

fn preview_anchor(anchor: &str) -> Anchor {
    match anchor {
        "area" => Anchor::Area {
            center: Vec3::ZERO,
            radius: 1.3,
        },
        "segment" => Anchor::Segment {
            from: Vec3::new(-1.4, 0.45, 0.3),
            to: Vec3::new(1.4, 0.45, -0.3),
        },
        "velocity" => Anchor::Velocity {
            pos: Vec3::Y * 0.65,
            vel: Vec3::X,
        },
        "socket" | "socket_upright" | "above_rig" | "event" => Anchor::Point(Vec3::Y * 0.7),
        _ => Anchor::Ground(Vec2::ZERO),
    }
}

struct Preview {
    recipe: RecipeId,
    anchor: Anchor,
    params: SpawnParams,
    handle: Option<VfxHandle>,
    camera: CameraMatrices,
}

impl Game for Preview {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        cx.camera.set_view_projection(self.camera.view_projection());
        if let Some(handle) = self.handle.take() {
            cx.vfx.stop(handle);
        }
        if let Some(&age) = AGES.get(cx.time.index as usize) {
            let handle = cx
                .vfx
                .spawn_at_age(self.recipe, self.anchor, &self.params, age as f32);
            cx.vfx.keep(
                handle,
                self.anchor,
                &LiveParams {
                    size: self.params.size,
                    color: self.params.color,
                    progress: age as f32,
                },
            );
            self.handle = Some(handle);
        }
        cx.scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    }
    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

fn install_ground(cx: &mut InitCx<'_>) {
    let vertex = |x, z| Vertex {
        position: [x, 0.0, z],
        normal: [0, 32767],
        tangent: [32767, 0],
        uv: [0; 2],
        joints: [0; 4],
        weights: [0; 4],
    };
    cx.render.register_model(
        GROUND,
        Model {
            meshes: vec![Mesh {
                name: "VFX preview ground".into(),
                lod: 0,
                transform: Mat4::IDENTITY,
                skinned: false,
                primitives: vec![Primitive {
                    material: None,
                    bounds: Bounds {
                        min: Vec3::new(-12.0, 0.0, -12.0),
                        max: Vec3::new(12.0, 0.0, 12.0),
                    },
                    vertices: vec![
                        vertex(-12.0, 12.0),
                        vertex(12.0, 12.0),
                        vertex(-12.0, -12.0),
                        vertex(12.0, -12.0),
                    ],
                    indices: Indices::U16(vec![0, 1, 2, 2, 1, 3]),
                    uv_scale: [1.0; 2],
                    uv_offset: [0.0; 2],
                    uv1: None,
                    colors: Vec::new(),
                }],
            }],
            ..Default::default()
        },
    );
    cx.render.set_material_module(
        GROUND,
        MaterialModule {
            label: "VFX neutral ground".into(),
            source: r"
@fragment fn neutral(v: Fragment) -> @location(0) vec4<f32> {
    let grid = min(fract(v.world.x + 0.5), fract(v.world.z + 0.5));
    let base = vec3(0.075, 0.082, 0.095) + 0.022 * (1.0 - smoothstep(0.0, 0.035, grid));
    return vec4(base * (1.0 + point_illumination(v.world, v.normal)), 1.0);
}
"
            .into(),
            passes: vec![MaterialPass::new(
                MaterialPhase::Opaque,
                "mesh_vertex",
                Some("neutral"),
            )],
            textures: Vec::new(),
        },
    );
}

struct Overlap;

#[derive(Deserialize)]
struct OverlapJournal {
    signature: String,
    warning: String,
}

struct OverlapGame {
    signature: RecipeId,
    warning: RecipeId,
    seed: u32,
}

impl GoldenGame for Overlap {
    type Game = OverlapGame;

    fn load(
        &self,
        scene: &SceneManifest,
        journal: &Path,
        cx: &mut InitCx<'_>,
    ) -> Result<Self::Game, Error> {
        let fixture: OverlapJournal = DataPath::new(journal).json()?;
        let root = journal.parent().ok_or("VFX journal has no directory")?;
        cx.vfx
            .load_recipes(&DataPath::new(root.join("recipes.json")))?;
        install_ground(cx);
        cx.vfx
            .prepare_meshes(cx.render, GROUND.0 + 1, |_| Ok(None))?;
        Ok(OverlapGame {
            signature: cx
                .vfx
                .recipe(&fixture.signature)
                .ok_or("missing signature recipe")?,
            warning: cx
                .vfx
                .recipe(&fixture.warning)
                .ok_or("missing warning recipe")?,
            seed: scene.seed as u32,
        })
    }
}

impl Game for OverlapGame {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        cx.scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        let params = SpawnParams {
            seed: self.seed,
            ..Default::default()
        };
        cx.vfx.spawn_at_age(
            self.signature,
            Anchor::Point(Vec3::new(0.0, 0.06, 0.0)),
            &params,
            0.1,
        );
        cx.vfx.spawn_at_age(
            self.warning,
            Anchor::Ground(Vec2::new(0.75, 0.0)),
            &params,
            0.1,
        );
        cx.vfx.quad(Quad {
            origin: Vec3::new(0.0, 0.085, 0.0),
            right: Vec3::X * 1.7,
            up: Vec3::NEG_Z * 0.36,
            tint: [1.0, 0.08, 0.18, 1.0],
            shape: [6.0, 1.0, 0.0, 1.0],
            ..Quad::default()
        });
        cx.vfx.telegraph(&Telegraph {
            shape: Shape::Ring {
                radius: 0.73,
                width: 0.11,
            },
            origin: Vec2::new(-0.63, 0.0),
            direction: Vec2::NEG_Y,
            fill: 0.64,
            outline: 0.044,
            color: [0.05, 0.8, 0.92],
            opacity: 1.0,
        });
    }
    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

const BENCH_RECIPE: &[u8] = br##"{
    "recipe":"bench","anchor":"event","clock":"world","life":3600,"priority":"major",
    "layers":[
        {"quad":{"shape":"glow","size":0.32,"color":"#60BFFF"}},
        {"emitter":{"count":5,"life":[0.4,0.8],"size":0.12,"shape":"sparks","color":"#DD6F32"}}
    ]
}"##;

struct Bench {
    recipe: RecipeId,
    effects: usize,
    camera: CameraMatrices,
}

impl Game for Bench {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        cx.camera.set_view_projection(self.camera.view_projection());
        cx.scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        if cx.time.index == 0 {
            for i in 0..self.effects {
                let at = Vec3::new(
                    (i % 20) as f32 * 0.22 - 2.0,
                    0.25,
                    (i / 20) as f32 * 0.38 - 1.65,
                );
                let params = SpawnParams {
                    seed: i as u32,
                    ..Default::default()
                };
                cx.vfx.spawn(self.recipe, Anchor::Point(at), &params);
            }
        }
    }
    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

fn bench(frames: u32, backend: Backend) -> Result<(), Error> {
    if !(1..=10_000).contains(&frames) {
        return Err("VFX benchmark expects 1–10000 measured frames".into());
    }
    for effects in [0, 200] {
        let mut client = Headless::new(
            HeadlessConfig {
                gpu: gpu(backend),
                size: [640, 360],
                trace_capacity: (frames + 48) as usize,
                ..Default::default()
            },
            |cx| {
                let camera = camera();
                cx.render.frame_inputs = FrameInputs {
                    view: Some(camera.view),
                    ..Default::default()
                };
                cx.render.profile_passes = true;
                install_ground(cx);
                cx.vfx
                    .load_recipes(&DataPath::from_bytes("vfx-bench.json", BENCH_RECIPE, 0))?;
                Ok(Bench {
                    recipe: cx.vfx.recipe("bench").ok_or("missing benchmark recipe")?,
                    effects,
                    camera,
                })
            },
        )?;
        client.step(48);
        let mut transparent = Vec::with_capacity(frames as usize);
        for _ in 0..frames {
            client.try_step()?;
            if let Some((_, gpu_ms)) = client
                .render_timings()?
                .into_iter()
                .find(|(name, _)| *name == "Transparent/resolve")
            {
                transparent.push(gpu_ms);
            }
        }
        let stats = client
            .pipeline_stats()
            .ok_or("VFX benchmark requires a renderer")?;
        let rows = &client.traces().rows()[48..];
        let trace = |index: usize| median(rows.iter().map(|r| r.phase_ms[index]).collect());
        println!(
            "{effects} effects, {frames} frames, {} draws, CPU VFX/audio/UI {:.3} ms, CPU encode/submit {:.3} ms, transparent GPU {:?} ms, {stats}",
            rows[0].draws,
            trace(6),
            trace(7),
            (!transparent.is_empty()).then(|| median(transparent))
        );
    }
    Ok(())
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_unstable_by(f64::total_cmp);
    values[values.len() / 2]
}
