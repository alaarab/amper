//! Load a skinned glTF and blend its idle and wave clips on a lit stage.
//! Pass `--procedural` to build the five-bone figure in Rust instead.
//! Run it with `cargo run -p amper_client --example skinned_character`.
//! Render one frame without opening a window with
//! `cargo run -p amper_client --example skinned_character -- --screenshot .scratch/skinned.png`.
//! Add `--at <seconds>` to choose the moment of the animation the frame is taken from.
//!
#![allow(clippy::disallowed_methods)] // presentation, not rules: f32 trig in an authored clip is fine

use amper_client::{
    DataPath, Error,
    anim::{Anim, GraphId, ParamId, RigConfig, RigId},
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    assets::{self, Bone, BoneTrack, Clip, Mesh, Model, Primitive, Skin, Track, Trs},
    glam::{Affine3A, Mat4, Quat, Vec3, camera::rh},
    render::{
        Lighting, Lod, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, PointLight,
        Preset, primitives,
    },
};
use std::{
    borrow::Cow,
    f32::consts::{FRAC_PI_4, PI, TAU},
};

// Models are named by ids the game picks. The high bit keeps this id out of the range the
// asset loader hands out.
const CHARACTER: ModelId = ModelId(0x8000_0000);
const GROUND: ModelId = ModelId(0x8000_0001);

// Bone and joint order. Palette slots are addressed by these indices from every vertex.
const HIPS: u32 = 0;
const SPINE: u32 = 1;
const HEAD: u32 = 2;
const ARM_L: u32 = 3;
const ARM_R: u32 = 4;

// Where the bones sit, in metres, in the character's model space. The model faces -Z, as
// glTF models do; the rig's root turns it to face the camera.
const HIPS_Y: f32 = 0.50;
const SPINE_Y: f32 = 1.00;
const HEAD_Y: f32 = 1.62;
const SHOULDER_Y: f32 = 1.48;
const SHOULDER_X: f32 = 0.32;
const ARM_RADIUS: f32 = 0.065;
const ARM_HALF_HEIGHT: f32 = 0.28;
// The arm capsule's top hemisphere is centred on the shoulder, so a rotation there keeps the
// shoulder ball in place and swings the rest of the arm.
const ARM_BASE_Y: f32 = SHOULDER_Y - (2.0 * ARM_HALF_HEIGHT + ARM_RADIUS);

// The wave clip is one 2-second cycle at 30 samples a second.
const CLIP_FPS: u16 = 30;
const CLIP_SECONDS: f32 = 2.0;

/// Capture the raised arm a quarter of the way through the second cycle.
#[cfg(not(target_arch = "wasm32"))]
const DEFAULT_CAPTURE_SECONDS: f64 = 2.5;

/// A tiny lit shader, the same one `lit_scene` uses: a sun with shadows, ambient sky light
/// and point lights. The skinning happens before the fragment shader runs, so this shader
/// does not need to know the mesh is skinned. The instance colour arrives in `payload_a`.
const LIT: &str = r#"
@fragment fn lit(v: Fragment) -> @location(0) vec4<f32> {
    let n = normalize(v.normal);
    let sun = frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0)
        * shadow_visibility(v.world);
    let light = sample_sh(n) + sun + point_illumination(v.world, n);
    // The robot stores a palette index in U. Stock shapes use the unit square.
    var color = v.payload_a.rgb;
    if v.uv.x > 1.5 { color = vec3(0.015, 0.035, 0.07); }
    if v.uv.x > 2.5 { color = vec3(0.95, 0.32, 0.045); }
    return vec4(color * light, 1.0);
}
"#;

fn imported() -> Result<Model, Error> {
    assets::import(include_bytes!("robot.glb"), None, |uri| {
        Err(format!("unexpected external resource {uri}").into())
    })
}

fn greeting(anim: &mut Anim) -> Result<GraphId, Error> {
    let path = DataPath::from_bytes("motion.json", &include_bytes!("motion.json")[..], 0);
    anim.load_graph(&path, &Default::default())
}

// Two seconds to raise the arm, two to wave and two to lower it.
fn wave_weight(seconds: f32) -> f32 {
    (1.5 - (seconds.rem_euclid(8.0) - 3.0).abs() * 0.5).clamp(0.0, 1.0)
}

fn main() {
    #[allow(unused_mut)]
    let mut procedural = false;
    // Natively, `--screenshot <file.png>` renders one frame on a GPU and exits. It shares the
    // same game setup as the window, so what it saves is what the window shows.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut args = std::env::args_os().skip(1);
        let mut output = None;
        let mut at = DEFAULT_CAPTURE_SECONDS;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--procedural") => procedural = true,
                Some("--screenshot") => output = args.next().map(std::path::PathBuf::from),
                Some("--at") => {
                    at = args
                        .next()
                        .and_then(|value| value.to_str()?.parse().ok())
                        .unwrap_or_else(|| usage());
                }
                _ => usage(),
            }
        }
        if let Some(path) = output {
            if let Err(error) = save_screenshot(&path, at, procedural) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    app::run(config(), move |cx| SkinnedCharacter::new(cx, procedural));
}

#[cfg(not(target_arch = "wasm32"))]
fn usage() -> ! {
    eprintln!("usage: skinned_character [--procedural] [--screenshot <file.png> [--at <seconds>]]");
    std::process::exit(2);
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper Skinned Character",
        settings_key: "amper-skinned-character",
        ..AppConfig::default()
    }
}

struct SkinnedCharacter {
    rig: RigId,
    weight: Option<ParamId>,
    /// When set, each frame poses the rig at this clip time. The screenshot mode uses it.
    pose_at: Option<f32>,
}

impl SkinnedCharacter {
    fn new(cx: &mut InitCx<'_>, procedural: bool) -> Result<Self, Error> {
        let (model, graph, weight) = if procedural {
            (character(), cx.anim.single_clip_graph("wave"), None)
        } else {
            let graph = greeting(cx.anim)?;
            let weight = cx.anim.param(graph, "wave_weight");
            (imported()?, graph, Some(weight))
        };

        // One call registers the model with both the animation runtime (skeleton and clips)
        // and the renderer (meshes), so the published joint palette and the mesh that samples
        // it always share the id.
        cx.register_skinned_model(CHARACTER, model)?;
        cx.render.set_material_module(CHARACTER, material(true));
        cx.render.register_model(GROUND, primitives::plane());
        cx.render.set_material_module(GROUND, material(false));

        // The rig owns one character's pose. `add_rig` binds it to the graph and the model.
        let rig = cx.anim.add_rig(CHARACTER, graph, &RigConfig::default());
        if let Some(error) = cx.anim.binding_error(CHARACTER, graph) {
            return Err(error.into());
        }
        // The rig root is where the character stands in the world. The model faces -Z, so a
        // half turn points it at the camera.
        cx.anim.rig(rig).set_root(Affine3A::from_rotation_y(PI));

        // High keeps 4x MSAA and the larger shadow atlas; a GL adapter falls back to Medium.
        cx.render.preset = Preset::High;
        cx.render.set_clear_color([0.03, 0.05, 0.08, 1.0]);
        // A sun up and behind the camera's shoulder, and a cool sky fill in the shadows.
        cx.render.set_lighting(&Lighting {
            sun_direction: Vec3::new(0.45, -1.0, -0.35).normalize(),
            sun_color: [1.0, 0.95, 0.88],
            sun_intensity: 0.85,
            ambient: [0.18, 0.20, 0.25],
        });
        Ok(Self {
            rig,
            weight,
            pose_at: None,
        })
    }
}

impl Game for SkinnedCharacter {
    // The clip runs on the engine's clock; there is no game state to advance.
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if let Some(param) = self.weight {
            let seconds = self.pose_at.unwrap_or(cx.time.now as f32);
            cx.anim.rig(self.rig).set_param(param, wave_weight(seconds));
        }
        // The screenshot mode pins the pose; the window lets the clip run on the engine clock.
        if let Some(seconds) = self.pose_at {
            cx.anim.rig(self.rig).set_time(seconds);
        }

        // The ground receives the character's shadow.
        let ground = Affine3A::from_scale_rotation_translation(
            Vec3::splat(30.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        cx.scene.mesh(GROUND, ground, &look([0.24, 0.27, 0.30]));

        // A skinned instance is submitted with the rig whose palette skins it. The rig's root
        // already places it in the world, so the instance transform is the identity.
        cx.scene
            .skinned(CHARACTER, Lod::Lod0, self.rig, &look([0.42, 0.58, 0.82]));

        // A warm point light on the camera side separates the figure from the background.
        cx.scene.light(PointLight {
            position: Vec3::new(-2.2, 2.4, 1.8),
            color: [1.0, 0.62, 0.30],
            intensity: 7.0,
            radius: 9.0,
        });

        // A fixed three-quarter camera frames the figure; the wave arm is on this side.
        let aspect = cx.size[0] as f32 / cx.size[1] as f32;
        cx.camera.set_matrices(
            rh::view::look_at_mat4(
                Vec3::new(-2.3, 1.55, 3.1),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::Y,
            ),
            rh::proj::directx::perspective(FRAC_PI_4, aspect, 0.1, 100.0),
        );
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

/// The instance colour a shape is drawn with.
fn look(color: [f32; 3]) -> Look {
    Look {
        color,
        ..Default::default()
    }
}

/// A material for one kind of model. `casts_shadow` adds the depth-only pass that writes the
/// shape into the sun's shadow map; the ground leaves it out so it only receives shadows.
/// The vertex shader is the engine's `mesh_vertex`, which applies the skin palette before the
/// fragment shader runs.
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
        label: "skinned character".into(),
        source: Cow::Borrowed(LIT),
        passes,
        textures: Vec::new(),
    }
}

/// Builds the whole character: five skinned parts, a five-bone skeleton and one looping clip.
fn character() -> Model {
    // Each part is a stock procedural shape, placed in model space and bound to one bone.
    // A real character would share weights across a joint; rigid parts keep this readable
    // and still exercise the whole skinning path.
    let parts = [
        (primitives::capsule(0.28, 0.24, 24, 6), HIPS, Vec3::ZERO),
        (
            primitives::capsule(0.27, 0.16, 24, 6),
            SPINE,
            Vec3::Y * 0.86,
        ),
        // A head of radius 0.16, resting on the head bone's origin.
        (
            primitives::sphere_radius(0.16, 24, 12),
            HEAD,
            Vec3::Y * HEAD_Y,
        ),
        (
            primitives::capsule(ARM_RADIUS, ARM_HALF_HEIGHT, 16, 4),
            ARM_L,
            Vec3::new(SHOULDER_X, ARM_BASE_Y, 0.0),
        ),
        (
            primitives::capsule(ARM_RADIUS, ARM_HALF_HEIGHT, 16, 4),
            ARM_R,
            Vec3::new(-SHOULDER_X, ARM_BASE_Y, 0.0),
        ),
    ];
    let primitives = parts
        .into_iter()
        .map(|(shape, joint, offset)| skinned_part(shape, joint as u8, offset))
        .collect();

    // The skeleton, in parent-before-child order. Only the local rest translation differs
    // from identity; the bind pose is this arrangement.
    let rest = |y: f32| Vec3::new(0.0, y, 0.0);
    let bone = |name: &str, parent: Option<u32>, translation: Vec3| Bone {
        name: name.into(),
        parent,
        rest: Trs {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    };
    let bones = vec![
        bone("hips", None, rest(HIPS_Y)),
        bone("spine", Some(HIPS), rest(SPINE_Y - HIPS_Y)),
        bone("head", Some(SPINE), rest(HEAD_Y - SPINE_Y)),
        bone(
            "arm_l",
            Some(SPINE),
            Vec3::new(SHOULDER_X, SHOULDER_Y - SPINE_Y, 0.0),
        ),
        bone(
            "arm_r",
            Some(SPINE),
            Vec3::new(-SHOULDER_X, SHOULDER_Y - SPINE_Y, 0.0),
        ),
    ];
    // Palette order matches the bones here. Derive each inverse bind from the bone's bind
    // pose in model space, walked up the parent chain.
    let joints = Skin::inverse_binds_from_bones(&bones);

    Model {
        meshes: vec![Mesh {
            name: "character".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: true,
            primitives,
        }],
        skin: Some(Skin {
            bones,
            joints,
            sockets: Vec::new(),
        }),
        clips: vec![wave_clip()],
        ..Model::default()
    }
}

/// Turns a stock procedural shape into one skinned primitive: moves its vertices into model
/// space and gives every vertex the one joint that moves it, at full weight.
fn skinned_part(shape: Model, joint: u8, offset: Vec3) -> Primitive {
    let mut mesh = shape
        .meshes
        .into_iter()
        .next()
        .expect("a procedural shape has one mesh");
    let mut primitive = mesh
        .primitives
        .pop()
        .expect("a procedural shape has one primitive");
    for vertex in &mut primitive.vertices {
        vertex.position = (Vec3::from_array(vertex.position) + offset).to_array();
        vertex.joints = [joint, 0, 0, 0];
        vertex.weights = [255, 0, 0, 0];
    }
    primitive.bounds.min += offset;
    primitive.bounds.max += offset;
    primitive
}

/// The wave's phase in radians at clip time `t`.
fn cycle(t: f32) -> f32 {
    TAU * t / CLIP_SECONDS
}

/// One looping wave: the left arm is raised and swings, the spine sways and the head tips.
/// Every value is a sine of the same cycle, so the last sample equals the first and the clip
/// loops without a seam. Rotations are local to each bone's parent.
fn wave_clip() -> Clip {
    let samples = (CLIP_SECONDS * f32::from(CLIP_FPS)) as u32 + 1;
    let track = |bone: u32, rotation: fn(f32) -> Quat| BoneTrack {
        bone,
        translation: None,
        rotation: Some(Track::Samples(
            (0..samples)
                .map(|sample| rotation(sample as f32 / f32::from(CLIP_FPS)))
                .collect(),
        )),
    };
    Clip {
        name: "wave".into(),
        fps: CLIP_FPS,
        duration: CLIP_SECONDS,
        sample_count: samples,
        tracks: vec![
            // About 103 degrees out from hanging down, swinging 26 degrees either side.
            track(ARM_L, |t| {
                Quat::from_rotation_z(1.8 + 0.45 * cycle(t).sin())
            }),
            // The other arm hangs and sways a little, so the body is not stiff.
            track(ARM_R, |t| {
                Quat::from_rotation_z(-0.12 + 0.08 * cycle(t).sin())
            }),
            track(SPINE, |t| Quat::from_rotation_z(0.06 * cycle(t).sin())),
            track(HEAD, |t| {
                Quat::from_rotation_z(-0.08 * cycle(t).sin())
                    * Quat::from_rotation_x(0.06 * cycle(t).cos())
            }),
        ],
    }
}

/// Renders a few frames headlessly on a real GPU and saves the last one as a PNG. Each frame
/// asks the rig to pose at `at`, so `--at` picks the exact moment regardless of the frame clock.
#[cfg(not(target_arch = "wasm32"))]
fn save_screenshot(path: &std::path::Path, at: f64, procedural: bool) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    // Four frames also let the renderer finish its warmup before the captured one.
    let mut client = Headless::new(
        HeadlessConfig {
            app: config(),
            gpu: Gpu::Any,
            size: [960, 540],
            ..HeadlessConfig::default()
        },
        move |cx| {
            let mut game = SkinnedCharacter::new(cx, procedural)?;
            game.pose_at = Some(at as f32);
            Ok(game)
        },
    )?;
    client.step(4);
    client.try_screenshot()?.save_png(path)?;
    println!("wrote {} at {at:.2}s", path.display());
    Ok(())
}

#[test]
fn greeting_binds_both_imported_clips() -> Result<(), Error> {
    let model = imported()?;
    assert!(model.skin.is_some() && model.meshes.iter().any(|mesh| mesh.skinned));
    let mut anim = Anim::default();
    anim.register_model(CHARACTER, &model)?;
    let graph = greeting(&mut anim)?;
    anim.validate_graph(CHARACTER, graph)?;
    let clips = anim.blend_clips(CHARACTER, graph, "base", "greet").unwrap();
    assert_eq!(clips.len(), 2);
    for name in ["idle", "wave"] {
        assert!(clips.contains(&anim.clip(CHARACTER, name).unwrap()));
    }
    Ok(())
}

#[test]
fn greeting_cycles_through_both_endpoints() {
    assert_eq!(
        [0., 1., 2., 4., 5., 6., 8.].map(wave_weight),
        [0., 0.5, 1., 1., 0.5, 0., 0.]
    );
}
