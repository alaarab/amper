//! `amper art gameview`: the packed `.zpak` drawn by the engine itself, the way a game loads
//! it: the engine's importer, renderer and animation runtime, headless (Metal on macOS, Lavapipe elsewhere by default).
//! A turntable of four sides, then each clip at the review's key frames, posed by the engine
//! (`RigMut::set_time`), one frame a tile, laid out as `OUT/gameview/gameview.png`.
//!
//! The stock emissive material draws the packed textures. The optional team preview
//! uses the same instance colour as a live scene.
// A tool, not rules code: plain float maths for the cameras.
#![allow(clippy::disallowed_methods)]

use amper_client::{
    DataPath, Error,
    anim::{GraphVars, RigConfig},
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    assets::{AlphaMode, Material, Model, read_zpak},
    capture::{Capture, FixedStep},
    core::RigId,
    glam::{Affine3A, Mat4, Vec3, camera::rh},
    headless::{Gpu, Headless, HeadlessConfig},
    render::{Lod, Look, ModelId, primitives},
};

use super::{
    Result, Unit,
    review::{key_frames, view_name},
    sheet::{self, Image},
};

const MODEL: ModelId = ModelId(1);
const GROUND: ModelId = ModelId(2);
const TURNTABLE: [u32; 4] = [0, 90, 180, 270];
const THREE_QUARTER: (f32, f32) = (35.0, 25.0);

pub(super) fn load(unit: &Unit, backend: &str) -> Result<(Model, Gpu, Look)> {
    unit.require(&unit.zpak(), "pack")?;
    let path = unit.zpak();
    let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let model = read_zpak(&bytes).map_err(|error| format!("{}: {error}", path.display()))?;
    if let Some(problem) = super::check::colour_problem(&model) {
        return Err(problem);
    }
    let mut look = Look::default();
    if let Some(rgb) = unit
        .config
        .export
        .bake
        .as_ref()
        .and_then(|b| b.preview_tint)
    {
        look.color = rgb;
    }
    let gpu = match backend {
        "lavapipe" => Gpu::Lavapipe,
        "gl" => Gpu::Gl,
        "any" => Gpu::Any,
        _ => {
            return Err(format!(
                "unknown backend {backend} (expected lavapipe, gl or any)"
            ));
        }
    };
    Ok((model, gpu, look))
}

/// Render the packed unit from four sides and at key poses into an engine preview sheet.
///
/// # Errors
///
/// Reports asset loading, backend, rendering and image output errors.
pub fn run(unit: &Unit, backend: &str, summary: &mut super::Summary) -> Result<()> {
    let (model, gpu, look) = load(unit, backend)?;
    let plan = Plan::new(unit, &model);
    let tile = unit.config.review.tile;
    // The sheet's size is checked before anything is rendered: every frame is held for it.
    let counts: Vec<_> = plan.rows.iter().map(|(_, shots)| shots.len()).collect();
    let layout = sheet::layout(tile, &counts, &[])?;
    let tiles = plan
        .shots()
        .map(|shot| {
            let (view, projection) = plan.camera(shot);
            (shot.clip, shot.seconds, view, projection)
        })
        .collect();
    let frames = render(
        model,
        gpu,
        [tile; 2],
        &plan.clips,
        tiles,
        Some(plan.radius()),
        look,
    )
    .map_err(|error| error.to_string())?;
    let out = unit.out.join("gameview").join("gameview.png");
    compose(unit, &plan, &layout, &frames, &out)?;
    summary.say(format_args!("{}", out.display()));
    summary.artifact("gameview", &out);
    Ok(())
}

/// The sheet's rows, the clips they pose and the model's bind-pose bounds.
struct Plan {
    /// The clips the pack has, in `art.json` order.
    clips: Vec<String>,
    rows: Vec<(String, Vec<Shot>)>,
    low: Vec3,
    high: Vec3,
}

/// One tile: the clip (an index into `Plan::clips`), the moment in it, and the camera angle.
struct Shot {
    clip: Option<usize>,
    seconds: f32,
    azimuth: f32,
    elevation: f32,
    caption: String,
}

impl Plan {
    fn new(unit: &Unit, model: &Model) -> Self {
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        for primitive in model
            .meshes
            .iter()
            .filter(|mesh| mesh.lod == 0)
            .flat_map(|mesh| &mesh.primitives)
        {
            low = low.min(primitive.bounds.min);
            high = high.max(primitive.bounds.max);
        }
        if low.x > high.x {
            (low, high) = (Vec3::splat(-0.5), Vec3::splat(0.5));
        }
        let specs: Vec<_> = unit
            .config
            .clips
            .iter()
            .filter_map(|spec| Some((spec, model.clip(&spec.name)?)))
            .collect();
        let first = specs.first().map(|_| 0);
        let pose = specs.first().map_or("rest pose".to_owned(), |(spec, _)| {
            format!("{} frame 0", spec.name)
        });
        let mut rows = vec![(
            format!("engine turntable ({pose})"),
            TURNTABLE
                .iter()
                .map(|&azimuth| Shot {
                    clip: first,
                    seconds: 0.0,
                    azimuth: azimuth as f32,
                    elevation: 20.0,
                    caption: view_name(azimuth),
                })
                .collect(),
        )];
        for (index, (spec, clip)) in specs.iter().enumerate() {
            let fps = f32::from(clip.fps.max(1));
            let frames = clip.sample_count.saturating_sub(1);
            let shots = key_frames(frames, spec.looped, unit.config.review.poses)
                .into_iter()
                .map(|frame| Shot {
                    clip: Some(index),
                    // Every clip loops in the view's graph (a base layer may not end), and a
                    // loop wraps its end to 0, so a one-shot's last pose is taken a hair before.
                    seconds: (frame as f32 / fps).min(clip.duration * 0.9999),
                    azimuth: THREE_QUARTER.0,
                    elevation: THREE_QUARTER.1,
                    caption: format!("f{frame}"),
                })
                .collect();
            rows.push((
                format!("{}{}", spec.name, if spec.looped { " (loop)" } else { "" }),
                shots,
            ));
        }
        let clips = specs.iter().map(|(spec, _)| spec.name.clone()).collect();
        Self {
            clips,
            rows,
            low,
            high,
        }
    }

    fn shots(&self) -> impl Iterator<Item = &Shot> {
        self.rows.iter().flat_map(|(_, shots)| shots)
    }

    fn radius(&self) -> f32 {
        ((self.high - self.low).length() / 2.0).max(0.05)
    }

    /// An orthographic camera looking at the model's bind-pose bounds from `shot`'s angle,
    /// fitted to their corners with a quarter more room for motion. Azimuth 0 looks at the
    /// front (+Z); 90 at the model's left (+X).
    fn camera(&self, shot: &Shot) -> (Mat4, Mat4) {
        let (azimuth, elevation) = (shot.azimuth.to_radians(), shot.elevation.to_radians());
        let toward = Vec3::new(
            azimuth.sin() * elevation.cos(),
            elevation.sin(),
            azimuth.cos() * elevation.cos(),
        );
        let centre = (self.low + self.high) / 2.0;
        let distance = self.radius() * 4.0;
        let view = rh::view::look_at_mat4(centre + toward * distance, centre, Vec3::Y);
        let mut half: f32 = 0.0;
        for corner in 0..8 {
            let pick = |bit: u32, low: f32, high: f32| if corner & bit == 0 { low } else { high };
            let point = Vec3::new(
                pick(1, self.low.x, self.high.x),
                pick(2, self.low.y, self.high.y),
                pick(4, self.low.z, self.high.z),
            );
            let seen = view.transform_point3(point);
            half = half.max(seen.x.abs()).max(seen.y.abs());
        }
        // Posed limbs reach past the bind-pose bounds.
        let half = half * 1.25;
        // Far enough back for the ground's far corners.
        let projection =
            rh::proj::directx::orthographic(-half, half, -half, half, 0.01, distance * 3.0);
        (view, projection)
    }
}

struct View {
    look: Look,
    rigs: Vec<RigId>,
    tiles: Vec<Tile>,
    ground_radius: Option<f32>,
}

impl Game for View {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        // One frame a tile; a pose set here is the one this frame draws.
        let index = cx.time.index as usize;
        let Some(&(clip, seconds, view, projection)) = self.tiles.get(index).or(self.tiles.last())
        else {
            return;
        };
        cx.camera.set_matrices(view, projection);
        if let Some(radius) = self.ground_radius {
            // A thin slab whose top is the ground plane.
            let ground = Affine3A::from_scale_rotation_translation(
                Vec3::new(radius * 8.0, 0.01, radius * 8.0),
                Default::default(),
                Vec3::NEG_Y * 0.01,
            );
            cx.scene.mesh(GROUND, ground, &Look::default());
        }
        match clip.and_then(|clip| self.rigs.get(clip)) {
            Some(&rig) => {
                cx.anim.rig(rig).set_time(seconds);
                cx.scene.skinned(MODEL, Lod::Lod0, rig, &self.look);
            }
            None => cx.scene.mesh(MODEL, Affine3A::IDENTITY, &self.look),
        }
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

/// A box in a dark neutral grey, flattened into the ground slab.
fn ground() -> Model {
    let mut model = primitives::cuboid();
    model.materials = vec![Material {
        shading: Default::default(),
        name: "gameview ground".into(),
        base_color: [0.05, 0.052, 0.058, 1.0],
        metallic: 0.0,
        roughness: 1.0,
        emissive: [0.0; 3],
        emissive_strength: 0.0,
        alpha: AlphaMode::Opaque,
        double_sided: false,
        base_color_texture: None,
        metallic_roughness_texture: None,
        normal_texture: None,
        lobes: Default::default(),
        normal_scale: 1.0,
        occlusion_texture: None,
        occlusion_strength: 1.0,
        emissive_texture: None,
    }];
    for primitive in model
        .meshes
        .iter_mut()
        .flat_map(|mesh| &mut mesh.primitives)
    {
        primitive.material = Some(0);
    }
    model
}

type Tile = (Option<usize>, f32, Mat4, Mat4);

pub(super) fn render(
    model: Model,
    gpu: Gpu,
    size: [u32; 2],
    clips: &[String],
    tiles: Vec<Tile>,
    ground_radius: Option<f32>,
    look: Look,
) -> std::result::Result<Vec<Image>, Error> {
    #[cfg(unix)]
    let _slot = amper_tools::capture::acquire("art gameview/portrait")?;
    let count = tiles.len();
    let skinned = model.skin.is_some();
    let config = HeadlessConfig {
        gpu,
        size,
        ..Default::default()
    };
    let make = |cx: &mut InitCx<'_>| -> std::result::Result<View, Error> {
        if ground_radius.is_some() {
            cx.render.set_clear_color([0.09, 0.095, 0.105, 1.0]);
            cx.render.register_model(GROUND, ground());
        } else {
            cx.render.set_clear_color([0.; 4]);
            cx.render.set_capture_class(MODEL, [255; 3]);
        }
        let mut rigs = Vec::new();
        if skinned {
            cx.register_skinned_model(MODEL, model)?;
            for (index, name) in clips.iter().enumerate() {
                let graph = serde_json::json!({
                    "graph": format!("gameview-{index}"),
                    "layers": [{"name": "base", "timeline": "world", "initial": "clip",
                                "states": {"clip": {"clip": name, "loop": true}}}],
                });
                let graph = cx.anim.load_graph(
                    &DataPath::from_bytes(
                        format!("gameview-{index}.graph.json"),
                        serde_json::to_vec(&graph)?,
                        0,
                    ),
                    &GraphVars::default(),
                )?;
                let rig = cx.anim.add_rig(MODEL, graph, &RigConfig::default());
                if rig == RigId(u32::MAX) {
                    let reason = cx
                        .anim
                        .binding_error(MODEL, graph)
                        .unwrap_or("the rig pool is full");
                    return Err(format!(
                        "clip {name}: the animation runtime refused a rig for it: {reason}"
                    )
                    .into());
                }
                rigs.push(rig);
            }
        } else {
            cx.render.register_model(MODEL, model);
        }
        cx.render.set_emissive_material(MODEL);
        cx.render.prewarm_models(if ground_radius.is_some() {
            &[MODEL, GROUND]
        } else {
            &[MODEL]
        });
        Ok(View {
            look,
            rigs,
            tiles,
            ground_radius,
        })
    };
    if ground_radius.is_none() {
        // The final colour pass is opaque. Read model coverage from the same
        // frame's class mask so dark materials retain their alpha too.
        let mut client = Headless::new(config, make)?;
        let mut frames = Vec::new();
        for _ in 0..count {
            client.try_step()?;
            let mut frame = client.try_screenshot()?;
            let mask = client.screenshot_mask()?.ok_or("missing portrait mask")?;
            if [mask.width, mask.height] != size {
                return Err("portrait mask size mismatch".into());
            }
            for (pixel, class) in frame
                .rgba
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(mask.rgba.as_chunks::<4>().0)
            {
                pixel[3] = class[0];
            }
            frames.push(Image {
                width: frame.width,
                height: frame.height,
                rgba: frame.rgba,
            });
        }
        return Ok(frames);
    }
    let mut capture = Capture::new(config, FixedStep::new(0, 0.0, 60, 60)?, None, false, make)?;
    let mut frames = Vec::new();
    for _ in 0..count {
        frames.extend(capture.push_frame()?);
    }
    while let Some(frame) = capture.read_frame()? {
        frames.push(frame);
    }
    Ok(frames
        .into_iter()
        .map(|frame| Image {
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        })
        .collect())
}

fn compose(
    unit: &Unit,
    plan: &Plan,
    layout: &sheet::Layout,
    frames: &[Image],
    out: &std::path::Path,
) -> Result<()> {
    let mut canvas = Image::new(layout.width, layout.height, sheet::BACKGROUND)?;
    canvas.label(
        layout.title,
        &format!("{}: the pack through the engine renderer", unit.name()),
        sheet::ACCENT,
    );
    let mut frames = frames.iter();
    for ((label, shots), place) in plan.rows.iter().zip(&layout.rows) {
        canvas.label(place.label, label, sheet::TEXT);
        for (shot, rect) in shots.iter().zip(&place.tiles) {
            let frame = frames
                .next()
                .ok_or("the renderer returned too few frames")?;
            canvas.draw(frame, *rect);
            canvas.caption(*rect, &shot.caption);
        }
    }
    canvas.write_png(out)
}
