//! A small lit 3D scene: a ground plane, three procedural shapes in different colours, a sun,
//! a warm point light, and a camera that slowly orbits the scene.
//!
//! Run it with `cargo run -p amper_client --example lit_scene`.
//! Render one frame without opening a window with
//! `cargo run -p amper_client --example lit_scene -- --screenshot .scratch/lit_scene.png`.

use amper_client::{
    Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::{Affine3A, Quat, Vec3, camera::rh},
    render::{
        Lighting, MaterialModule, MaterialPass, MaterialPhase, ModelId, PointLight, Preset,
        primitives,
    },
};
use std::{borrow::Cow, f32::consts::FRAC_PI_4};

// Models are named by ids the game picks; these four are the shapes drawn each frame.
const GROUND: ModelId = ModelId(1);
const CUBE: ModelId = ModelId(2);
const SPHERE: ModelId = ModelId(3);
const CAPSULE: ModelId = ModelId(4);

/// A tiny lit shader. The engine supplies `Fragment`, the frame uniforms and helpers such as
/// `sample_sh` (ambient), `point_illumination` and `shadow_visibility`; a material only says
/// how a surface turns them into a colour. The stock `primitives::lit_material` shades the same
/// way but does not read the shadow map, so this one is used where a cast shadow is wanted.
const LIT: &str = r#"
@fragment fn lit(v: Fragment) -> @location(0) vec4<f32> {
    let n = normalize(v.normal);
    // The sun has a shadow map. Darken its contribution where something
    // stands between this point and the sun. The point light below requests no shadow.
    let sun = frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0)
        * shadow_visibility(v.world);
    let light = sample_sh(n) + sun + point_illumination(v.world, n);
    // payload_a is the instance's `Look::color`, in linear light.
    return vec4(v.payload_a.rgb * light, 1.0);
}
"#;

/// A material for one kind of model. `casts_shadow` adds the depth-only pass that writes the
/// shape into the sun's shadow map; the ground leaves it out so it only receives shadows.
fn material(casts_shadow: bool) -> MaterialModule {
    let mut passes = Vec::with_capacity(2);
    if casts_shadow {
        passes.push(MaterialPass::new(
            MaterialPhase::Shadow,
            "shadow_vertex",
            None,
        ));
    }
    passes.push(MaterialPass::new(
        MaterialPhase::Opaque,
        "mesh_vertex",
        Some("lit"),
    ));
    MaterialModule {
        label: "lit scene".into(),
        source: Cow::Borrowed(LIT),
        passes,
        textures: Vec::new(),
    }
}

fn main() {
    // Natively, `--screenshot <file.png>` renders one frame on a GPU and exits. It shares the
    // same game setup as the window, so what it saves is what the window shows.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() == Some(std::ffi::OsStr::new("--screenshot")) {
            let path = args.next().unwrap_or_else(|| {
                eprintln!("usage: lit_scene --screenshot <file.png>");
                std::process::exit(2);
            });
            if let Err(error) = screenshot(std::path::Path::new(&path)) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    app::run(config(), LitScene::new);
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper Lit Scene",
        settings_key: "amper-lit-scene",
        ..AppConfig::default()
    }
}

struct LitScene;

impl LitScene {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        // Procedural geometry: a unit square on the ground, a box, a sphere and a capsule,
        // all standing on y = 0 so a placement is just a position and a scale.
        cx.render.register_model(GROUND, primitives::plane());
        cx.render.register_model(CUBE, primitives::cuboid());
        cx.render.register_model(SPHERE, primitives::sphere(32, 16));
        cx.render
            .register_model(CAPSULE, primitives::capsule(0.34, 0.5, 24, 8));

        // One material instance per model id; the ground does not cast.
        cx.render.set_material_module(GROUND, material(false));
        for model in [CUBE, SPHERE, CAPSULE] {
            cx.render.set_material_module(model, material(true));
        }

        // High keeps 4x MSAA and the larger shadow atlas; a GL adapter falls back to Medium.
        cx.render.preset = Preset::High;
        cx.render.set_clear_color([0.03, 0.05, 0.08, 1.0]);
        // The sun: `sun_direction` is where its light travels, so this sun sits up and to the
        // left. The ambient term is the sky light that fills the shadows.
        cx.render.set_lighting(&Lighting {
            sun_direction: Vec3::new(0.45, -1.0, -0.35).normalize(),
            sun_color: [1.0, 0.95, 0.88],
            sun_intensity: 0.85,
            ambient: [0.18, 0.20, 0.25],
        });
        Ok(Self)
    }
}

impl Game for LitScene {
    // No simulation state to advance; the camera uses the frame time directly.
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        // The scene is rebuilt every frame: submit the shapes, the light, then the camera.
        let ground = Affine3A::from_scale_rotation_translation(
            Vec3::splat(30.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        cx.scene.mesh(
            GROUND,
            ground,
            &look([0.24, 0.27, 0.30]), // neutral grey-blue floor
        );

        for (model, position, scale, colour) in [
            (CUBE, Vec3::new(-2.4, 0.0, -0.4), 1.5, [0.90, 0.32, 0.22]),
            (SPHERE, Vec3::new(0.2, 0.0, 1.2), 1.3, [0.20, 0.62, 0.58]),
            (CAPSULE, Vec3::new(2.4, 0.0, -1.0), 1.0, [0.88, 0.68, 0.24]),
        ] {
            let transform = Affine3A::from_scale_rotation_translation(
                Vec3::splat(scale),
                Quat::IDENTITY,
                position,
            );
            cx.scene.mesh(model, transform, &look(colour));
        }

        // A warm point light floating beside the sphere. It is submitted every frame like the
        // shapes; the renderer keeps the brightest ones within its per-frame budget.
        cx.scene.light(PointLight {
            position: Vec3::new(2.6, 2.2, 1.6),
            color: [1.0, 0.45, 0.18],
            intensity: 6.0,
            radius: 8.0,
        });

        // Orbit: turn the camera's home position around the world Y axis. `now` is in seconds,
        // so this is one lap every ~42 seconds.
        let eye = Quat::from_rotation_y(cx.time.now as f32 * 0.15) * Vec3::new(0.0, 4.6, 9.5);
        let target = Vec3::new(0.0, 0.9, 0.0);
        let aspect = cx.size[0] as f32 / cx.size[1] as f32;
        cx.camera.set_matrices(
            rh::view::look_at_mat4(eye, target, Vec3::Y),
            rh::proj::directx::perspective(FRAC_PI_4, aspect, 0.1, 100.0),
        );
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

/// The instance colour a shape is drawn with. The default `Look` is opaque white; only the
/// colour changes here.
fn look(color: [f32; 3]) -> amper_client::render::Look {
    amper_client::render::Look {
        color,
        ..Default::default()
    }
}

/// Renders a few frames headlessly on a real GPU and saves the last one as a PNG. Used by
/// `--screenshot`; closing the window is the normal way to quit the interactive example.
#[cfg(not(target_arch = "wasm32"))]
fn screenshot(path: &std::path::Path) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    let mut client = Headless::new(
        HeadlessConfig {
            app: config(),
            gpu: Gpu::Any,
            size: [960, 540],
            ..HeadlessConfig::default()
        },
        LitScene::new,
    )?;
    // A couple of frames let the renderer finish its warmup before the captured one.
    client.step(4);
    client.try_screenshot()?.save_png(path)?;
    println!("wrote {}", path.display());
    Ok(())
}
