//! Serial CLI captures of the same tiny opaque scene in every debug view.
#![cfg(not(target_arch = "wasm32"))]

use amper_client::{
    Error,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    assets::{Bounds, Indices, Mesh, Model, Primitive, Vertex},
    glam::{Affine3A, Mat4, Vec3, Vec4},
    render::{
        Cascade, DebugView, DirectionalLight, LightingFrame, Look, MaterialModule, MaterialPass,
        MaterialPhase, ModelId, ShadowFrame,
    },
};
use amper_tools::golden::{self, GoldenGame, SceneManifest};
use std::{
    env, fs,
    io::BufReader,
    path::{Path, PathBuf},
    process::Command,
};

const RECEIVER: ModelId = ModelId(0);
const CASTER: ModelId = ModelId(1);
const STOCK: ModelId = ModelId(2);

const FIXTURE: &str = r"
// A game module may name a helper after a builtin; the debug view text appended to it must still compile.
fn saturate(x: f32) -> f32 { return clamp(x, 0.0, 1.0); }

fn fixture_terms(v: Fragment, front: bool) -> DebugTerms {
    let albedo = vec3(v.uv * 0.65 + 0.1, 0.32);
    let n = normalize(select(-v.normal, v.normal, front));
    let shadow = shadow_visibility(v.world);
    let ao = 0.25 + 0.5 * v.uv.y;
    let diffuse = albedo * frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0) * shadow;
    let specular = vec3(0.55, 0.09, 0.035) * pow(v.uv.x, 2.0) * shadow;
    let ambient = albedo * sample_sh(n) * ao;
    let emission = vec3(0.04, 0.35, 1.5) * smoothstep(0.35, 0.7, v.uv.y);
    return DebugTerms(albedo, n, shadow, diffuse, specular, ambient, emission, ao);
}

@fragment fn forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let terms = fixture_terms(v, front);
    return vec4(terms.direct_diffuse + terms.direct_specular + terms.ambient + terms.emission, 1.0);
}

@fragment fn caster(v: Fragment) {
    if v.uv.x + v.uv.y > 1.25 { discard; }
}
";

struct Fixture;

impl GoldenGame for Fixture {
    type Game = Self;

    fn load(&self, _: &SceneManifest, _: &Path, cx: &mut InitCx<'_>) -> Result<Self, Error> {
        cx.render.frame_inputs.lighting = Some(LightingFrame {
            sun: DirectionalLight {
                direction: Vec3::Z,
                color: Vec3::new(1.8, 1.2, 0.6),
            },
            sh: std::array::from_fn(|i| {
                if i == 0 {
                    Vec3::new(0.2, 0.65, 0.45)
                } else {
                    Vec3::ZERO
                }
            }),
            ..Default::default()
        });
        cx.render.frame_inputs.shadows = Some(ShadowFrame {
            cascades: [
                Cascade {
                    clip: Mat4::IDENTITY,
                    sphere: Vec4::new(0.0, 0.0, 0.0, 4.0),
                    texel_size: 0.0,
                },
                Cascade {
                    clip: Mat4::from_translation(Vec3::new(0.45, -0.15, 0.24)),
                    sphere: Vec4::new(0.0, 0.0, 0.0, 8.0),
                    texel_size: 0.0,
                },
                // Unused: a cascade without a split sphere ends the list.
                Cascade::default(),
                Cascade::default(),
            ],
        });
        cx.render
            .set_captured_shadows([0.8, 0.0, 0.0, 0.0], 64, None);
        cx.render.shadow_raster_bias = Some((0, 0.0));
        cx.render
            .register_model(RECEIVER, quad([-0.86, -0.77], [0.83, 0.82], 0.72));
        cx.render
            .register_model(CASTER, quad([-0.67, -0.47], [0.11, 0.50], 0.22));
        cx.render
            .register_model(STOCK, quad([0.35, -0.62], [0.64, -0.28], 0.48));
        let mut receiver = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("forward"));
        receiver.debug_terms = Some("fixture_terms");
        for (model, label, pass) in [
            (RECEIVER, "term fixture", receiver),
            (
                CASTER,
                "cutout caster fixture",
                MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", Some("caster")),
            ),
        ] {
            cx.render.set_material_module(
                model,
                MaterialModule {
                    label: label.into(),
                    source: FIXTURE.into(),
                    passes: vec![pass],
                    textures: vec![],
                },
            );
        }
        Ok(Self)
    }
}

impl Game for Fixture {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, cx: &mut PresentCx<'_>) {
        for model in [RECEIVER, CASTER, STOCK] {
            cx.scene.mesh(model, Affine3A::IDENTITY, &Look::default());
        }
    }

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}

fn quad([left, bottom]: [f32; 2], [right, top]: [f32; 2], z: f32) -> Model {
    let vertices = [
        ([left, bottom, z], [0, 0]),
        ([right, bottom, z], [u16::MAX, 0]),
        ([right, top, z], [u16::MAX; 2]),
        ([left, top, z], [0, u16::MAX]),
    ]
    .into_iter()
    .map(|(position, uv)| Vertex {
        position,
        normal: [8192, -4096],
        tangent: [32766, 0],
        uv,
        joints: [0; 4],
        weights: [255, 0, 0, 0],
    })
    .collect();
    Model {
        meshes: vec![Mesh {
            name: "debug quad".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(left, bottom, z),
                    max: Vec3::new(right, top, z),
                },
                vertices,
                indices: Indices::U16(vec![0, 1, 2, 0, 2, 3]),
                uv_scale: [1.0; 2],
                uv_offset: [0.0; 2],
                uv1: None,
                colors: vec![],
            }],
        }],
        ..Default::default()
    }
}

fn main() -> Result<(), Error> {
    let mut args = env::args_os().skip(1);
    if args.next().is_some_and(|arg| arg == "golden-render") {
        return golden::render_command(&Fixture, args);
    }

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/debug-views");
    let backend = env::var("AMPER_GOLDEN_GPU").unwrap_or_else(|_| "lavapipe".into());
    let artifacts = env::var_os("AMPER_GOLDEN_ARTIFACTS")
        .map(PathBuf::from)
        .unwrap_or_else(|| fixture.join("../../../.scratch/golden"));
    let out = artifacts.join(format!("debug-views-{backend}-{}", std::process::id()));
    let exe = env::current_exe()?;
    for view in [
        DebugView::Albedo,
        DebugView::WorldNormal,
        DebugView::ShadowFactor,
        DebugView::DirectDiffuse,
        DebugView::DirectSpecular,
        DebugView::Ambient,
        DebugView::Emission,
        DebugView::Ao,
        DebugView::ShadowMap0,
        DebugView::ShadowMap1,
    ] {
        let status = Command::new(env!("CARGO_BIN_EXE_amper"))
            .arg("golden")
            .arg(&fixture)
            .arg("--game")
            .arg(&exe)
            .args(["--backend", &backend, "--view", view.name(), "--out"])
            .arg(&out)
            .status()?;
        assert!(status.success(), "{} capture failed", view.name());
        let name = format!("terms-{}.png", view.name());
        let actual = pixels(&out.join(&name))?;
        let expected = pixels(&fixture.join(name))?;
        if backend == "lavapipe" {
            let first = actual
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected.as_chunks::<4>().0)
                .position(|(actual, expected)| actual != expected);
            assert_eq!(
                first,
                None,
                "{} changed (first mismatched pixel index)",
                view.name()
            );
        } else {
            // Medium uses a smaller scene target and a different resolve path.
            assert!(
                actual.as_chunks::<4>().0.iter().any(|p| p[..3] != [0; 3]),
                "{} is empty",
                view.name()
            );
        }
    }
    fs::remove_dir_all(out)?;
    Ok(())
}

fn pixels(path: &Path) -> Result<Vec<u8>, Error> {
    let mut reader = png::Decoder::new(BufReader::new(fs::File::open(path)?)).read_info()?;
    let mut bytes = vec![0; reader.output_buffer_size().ok_or("PNG too large")?];
    let info = reader.next_frame(&mut bytes)?;
    assert_eq!([info.width, info.height], [32, 32]);
    assert_eq!(info.color_type, png::ColorType::Rgba);
    bytes.truncate(info.buffer_size());
    Ok(bytes)
}
