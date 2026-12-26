# Your first scene

`lit_scene` is the smallest example that draws a real 3D scene. It builds every model in code, writes a short
WGSL material, submits a ground plane, three shapes, a point light and a camera each frame, and can save one frame
to a PNG without opening a window. This chapter walks through the file in the order it runs. The source is
`crates/amper_client/examples/lit_scene/main.rs`.

## The entry point

The program starts with the same shell call as every other game:

```rust,ignore
fn main() {
    // Natively, `--screenshot <file.png>` renders one frame on a GPU and exits.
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
```

`app::run` takes an `AppConfig` and a constructor. The constructor runs once, after the window and GPU exist, and
returns the game value or an error. The `--screenshot` branch is an ordinary command-line option: it calls the
same constructor through the headless runtime and exits before the window loop starts. That is why the saved image
matches what the window would show.

## Models

Models are named by `ModelId`, a small copyable value the game chooses. The example uses four constants:

```rust,ignore
const GROUND: ModelId = ModelId(1);
const CUBE: ModelId = ModelId(2);
const SPHERE: ModelId = ModelId(3);
const CAPSULE: ModelId = ModelId(4);
```

The ids matter because the renderer stores registered models and materials by id. A scene submits an id plus a
transform and an instance look; it does not submit vertex data. The geometry comes from
`amper_render::primitives`, which builds unit-sized solids around the Y axis:

```rust,ignore
cx.render.register_model(GROUND, primitives::plane());
cx.render.register_model(CUBE, primitives::cuboid());
cx.render.register_model(SPHERE, primitives::sphere(32, 16));
cx.render
    .register_model(CAPSULE, primitives::capsule(0.34, 0.5, 24, 8));
```

The box and sphere are one unit across. The capsule takes its own dimensions.
The solids stand on `y = 0`, so the translation places the base. To place a
sphere by its centre, subtract half its scaled diameter from the centre Y. No asset file,
importer or GPU upload is visible at this level.

## A material

The example writes its own fragment shader in WGSL. The engine supplies the vertex stage, the frame uniforms and
helpers; the material decides how a surface turns light into a colour:

```rust,ignore
const LIT: &str = r#"
@fragment fn lit(v: Fragment) -> @location(0) vec4<f32> {
    let n = normalize(v.normal);
    let sun = frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0)
        * shadow_visibility(v.world);
    let light = sample_sh(n) + sun + point_illumination(v.world, n);
    return vec4(v.payload_a.rgb * light, 1.0);
}
"#;
```

`payload_a` is the instance's `Look::color` colour. `sample_sh` reads the ambient sky term, `point_illumination`
adds the frame's point lights, and `shadow_visibility` samples the sun's shadow map. The comment in the source notes
that the stock `primitives::lit_material` shades the same way but does not read the shadow map, which is why this
example writes its own.

Colour fragments return display-referred RGB. The post chain does not convert linear RGB to sRGB. If your material
uses linear albedo and lighting, return `vec4(linear_to_display(albedo * light), 1.0)`. The engine supplies
`linear_to_display` in the shared WGSL code.

A `MaterialModule` pairs that source with the passes that use it:

```rust,ignore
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
```

The shadow pass writes depth only. The opaque pass uses the engine's `mesh_vertex` entry point and the example's
`lit` fragment entry point. The ground calls `material(false)` so it receives shadows without casting one; the three
solids call `material(true)`. For stock lit primitives, use `primitives::lit_material_shadowed` on models that
should cast shadows. Stock lit primitives still need a custom fragment to receive them.

For coloured shapes without shadows you can skip WGSL. After registering
the model, call `cx.render.set_material_module(CUBE, primitives::lit_material([1.0; 3]))`.
The argument sets the flash colour. Pass the ordinary colour per instance
in `Look::color`. See [the local games](local-games.md) for examples.

On backends that support a nonzero first instance, draws using `mesh_vertex` or `shadow_vertex` can share one
instance buffer binding. A custom vertex entry point that reads `instance_index` still counts from zero per draw.

## Setup

The constructor registers geometry, assigns materials, picks a quality preset and sets the lighting:

```rust,ignore
cx.render.set_material_module(GROUND, material(false));
for model in [CUBE, SPHERE, CAPSULE] {
    cx.render.set_material_module(model, material(true));
}

cx.render.preset = Preset::High;
cx.render.set_clear_color([0.03, 0.05, 0.08, 1.0]);
let lighting = Lighting {
    sun_color: [1.0, 0.95, 0.88],
    sun_intensity: 0.85,
    ambient: [0.18, 0.20, 0.25],
    ..Lighting::default()
}
.sun_toward(Vec3::new(-0.45, 1.0, 0.35));
cx.render.set_lighting(&lighting);
```

`sun_toward` takes a direction pointing toward the sun, which sits up and to the left here. The stored
`sun_direction` points along the light’s travel. `ambient` is the sky
light that fills the shadows. `Preset::High` asks for 4x MSAA and the larger shadow atlas; a GL adapter falls back
to Medium.

## The frame

The example implements three hooks. `simulate` stays empty because nothing advances on a fixed tick:

```rust,ignore
fn simulate(&mut self, _: &mut SimCx<'_>) {}
```

`present` rebuilds the scene every frame. First the ground, scaled by 30 and left at the origin:

```rust,ignore
let ground = Affine3A::from_scale_rotation_translation(
    Vec3::splat(30.0),
    Quat::IDENTITY,
    Vec3::ZERO,
);
cx.scene
    .mesh(GROUND, ground, &look([0.24, 0.27, 0.30]));
```

Then the three shapes. The array holds model id, position, scale and colour, and each entry becomes one `mesh` call:

```rust,ignore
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
```

`look` returns a `Look` with only the colour set; every other field keeps its default:

```rust,ignore
fn look(color: [f32; 3]) -> amper_client::render::Look {
    amper_client::render::Look {
        color,
        ..Default::default()
    }
}
```

A point light is submitted the same way, with a position, a colour, an intensity and a radius:

```rust,ignore
cx.scene.light(PointLight {
    position: Vec3::new(2.6, 2.2, 1.6),
    color: [1.0, 0.45, 0.18],
    intensity: 6.0,
    radius: 8.0,
});
```

A scene can submit any number of lights. Each view draws as many as its preset allows: 32 on High, 8 on Medium and 4 on
Mobile. It picks the lights that are bright, large and well inside the picture, so submit every lamp of a level and
leave the choice to the renderer. When it has to leave some out, the last few it draws fade, so lamps do not jump on
and off as the camera moves.

## The camera

The camera is not a node in the scene. The example computes its matrices every frame from the frame time:

```rust,ignore
let eye = Quat::from_rotation_y(cx.time.now as f32 * 0.15) * Vec3::new(0.0, 4.6, 9.5);
let target = Vec3::new(0.0, 0.9, 0.0);
let aspect = cx.size[0] as f32 / cx.size[1] as f32;
cx.camera.set_matrices(
    rh::view::look_at_mat4(eye, target, Vec3::Y),
    rh::proj::directx::perspective(FRAC_PI_4, aspect, 0.1, 100.0),
);
```

`cx.time.now` is the presentation clock in seconds, so the camera makes one lap roughly every 42 seconds. `aspect`
comes from the current window size, which is why the projection is rebuilt on resize. The example uses a
right-handed view matrix and the DirectX-style clip-space depth range that `amper_render` expects. A game that
keeps its own camera can compute different matrices and call the same function.

With `set_view_projection`, the renderer derives the view from one matrix. An orthographic matrix
cannot tell how far the eye is from the near plane. Without a view or eye override, the renderer
assumes the eye is at the world origin if it projects to the centre of the picture between the
clipping planes. Otherwise it uses the centre of the near plane. Use `set_matrices` or supply
`FrameInputs::eye` to place the eye exactly for shadows and depth of field.

`ui` stays empty because the scene has no interface. The [UI chapter](ui.md#binding-values) shows how to update a HUD.

## One frame without a window

The `--screenshot` path uses the same `LitScene` constructor through a headless client:

```rust,ignore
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
client.step(4);
client.try_screenshot()?.save_png(path)?;
```

Headless clients start with `pipelines_warm()` true. The four steps advance
the scene to the frame chosen for this example. `try_screenshot` reads the
last frame without advancing it. The default `Gpu::None` cannot capture
pixels. Use `Gpu::Any` on a native machine with a hardware or software adapter.
`step` panics on frame errors. Use `try_step()?` in a loop to propagate them.

## What to try

Change the lighting colour and the ground scale, add a second point light, or replace a primitive with a model
loaded from a `.glb` file. Model loading belongs to the asset chapter; the scene API stays the same once a
`ModelId` is registered. When the shapes stop being enough, read [The frame](the-frame.md) to see where animation,
UI, audio and input fit into the same loop.

## Camera motion

Call `camera.enable_shake(Shake::default())` once and `camera.kick(0.6)` on impact.
Trauma adds up to one. Shake never rotates the view and fades within 150 ms
of real time. [Video options](video-options.md) limit translation to 0.0036
view units at Full, half at Low and none at Off. Use `set_matrices` so picking and drawing share the
shaken view. Combined matrices and capture overrides stay exact.

For follow, seed the target with `set_target`. Each frame use the point returned
by `camera.follow(position, velocity, Follow { radius: 1.0, ahead: 0.2, rate: 8.0 }, dt)`
as the view focus. For strategy controls add `Camera::edge_scroll(cursor, size, 24.0, 8.0, dt)`
to the focus along the ground's right and down axes. Pass the result of
`Camera::smooth_zoom(distance, desired_distance, 10.0, dt)` back as distance
next frame. All deltas are seconds.

## Give one part a brushed metal finish

A glTF model can mix lighting styles. For example, export a lantern with a
material named `Housing` on its shell and a painted label on a separate
material. After loading the model, select the shell before registering it.

```rust
use amper_assets::{Model, Shading};
use amper_render::{Lighting, ModelId, RenderSetup};

fn lantern(setup: &mut RenderSetup, id: ModelId, mut model: Model) {
    let shell = model.materials.iter_mut()
        .find(|m| m.name == "Housing")
        .expect("the lantern needs a Housing material");
    shell.shading = Shading::Pbr;
    shell.base_color = [0.85, 0.55, 0.24, 1.0];
    shell.metallic = 1.0;
    shell.roughness = 0.38;
    setup.set_lighting(&Lighting {
        ambient: [0.35, 0.40, 0.50],
        sun_intensity: 2.0,
        ..Lighting::default()
    });
    setup.register_model(id, model);
}
```

The label keeps the default `Shading::Stylized`. Increase the shell's
roughness to 0.8 to broaden the highlight. The sky supplies indirect light
through the frame's spherical harmonics. With the simple lighting above,
the sky is a uniform blue-grey. Set the sun intensity to zero to see it alone.

The importer retains the glTF factors and maps. Base colour and emissive
textures decode from sRGB. Linear green and blue multiply roughness and
metallic respectively. Occlusion uses red and affects only indirect light.
A tangent-space normal uses `normal_scale`. Emission uses the emissive
factor times strength and works automatically in PBR. Keep factors at one
where a texture should supply the entire value. Each map can use UV0 or UV1.
Both sets support tiling with repeat wrapping. For baked lightmaps, keep
UV1 inside the unit square.
Bake texture offsets, rotation and scale into those coordinates before export.
The importer ignores `KHR_texture_transform` and names affected materials in `Model::warnings`.

Set shading before packing to preserve the choice on disk. Older packs and
fresh imports default to stylized shading. Both modes use the stock passes
and pipeline keys. Installing a custom material module replaces stock shading.

When upgrading a Rust material literal, add `shading: Shading::Stylized`
to keep its appearance. New literals can use `..Material::default()` for
the standard glTF factors and empty texture slots.

### Reflect a room in the shell

For a local reflection, load a baked APR1 cubemap before creating the
renderer. This example uses the first of four optional probe slots.

```rust
use amper_render::{ReflectionProbe, RenderSetup};

fn room(setup: &mut RenderSetup, bytes: &[u8]) -> Result<(), String> {
    setup.pbr_probes[0] = Some(ReflectionProbe::decode(bytes)?);
    Ok(())
}
```

The probe file stores the capture point, box extents and edge blend distance.
Inside the box, the shell reflects the room. Increasing roughness selects
blurrier cubemap mips. Overlapping boxes share the reflection, and uncovered
areas use the sky. The frame still supplies diffuse light. Leave these slots
empty for sky-only lighting.

If you extend the stock shader, a 16-texture WebGL2 device has room for
two extra textures on opaque passes or one on transparent passes. Count
from binding 6. The renderer checks the limit before building the pipeline.
