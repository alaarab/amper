#![cfg(target_os = "linux")]
//! Instances outside a view are left out of that view's passes, and only there.

use std::sync::Arc;

use amper_assets::{AssetEvent, Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    FrameGpu, GpuCx, InstanceFilter, Lighting, Look, MaterialModule, MaterialPass, MaterialPhase,
    ModelId, Preset, RenderSetup, Renderer, Scene, SceneOverlays, StaticWorldDesc, StaticWorldId,
    wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const SIDE: u32 = 256;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
/// Half the width of the square the camera sees, centred on the origin.
const VIEW: f32 = 0.8;
const GROUND: ModelId = ModelId(0xff20);
const SLAB: ModelId = ModelId(0xff21);

fn device() -> Result<(Device, Queue), Error> {
    let mut descriptor = InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = Backends::VULKAN;
    let instance = Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    Ok(block_on(adapter.request_device(&DeviceDescriptor {
        required_limits: Limits::downlevel_defaults(),
        ..Default::default()
    }))?)
}

/// A horizontal square centred on the model origin.
fn square(half: f32) -> Model {
    let vertices = [[-half, -half], [half, -half], [half, half], [-half, half]]
        .into_iter()
        .map(|[x, z]| Vertex {
            position: [x, 0.0, z],
            normal: [0, 32767],
            tangent: [32766, 0],
            uv: [0; 2],
            joints: [0; 4],
            weights: [255, 0, 0, 0],
        })
        .collect();
    Model {
        meshes: vec![Mesh {
            name: "square".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(-half, 0.0, -half),
                    max: Vec3::new(half, 0.0, half),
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

// Unlike the shared source, this material never reads the instance index.
const TINT_ONLY: &str = r"
    @fragment fn tint(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(v.payload_a.rgb, 0.5);
    }
";

const SOURCE: &str = r#"
    @fragment fn lit(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(vec3(shadow_visibility(v.world)), 1.0);
    }
    @fragment fn tint(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(v.payload_a.rgb, 0.5);
    }
    @fragment fn black(v: Fragment) -> @location(0) vec4<f32> {
        return vec4(0.0, 0.0, 0.0, 1.0);
    }
    @vertex fn two_metres_east(v: Vertex) -> Fragment {
        var out = world_vertex(v);
        out.world.x += 2.0;
        out.clip = frame.view_projection * vec4(out.world, 1.0);
        return out;
    }
    @vertex fn two_metres_east_per_index(
        v: Vertex, @builtin(instance_index) index: u32
    ) -> Fragment {
        var out = world_vertex(v);
        out.world.x += 2.0 * f32(index);
        out.clip = frame.view_projection * vec4(out.world, 1.0);
        return out;
    }
"#;

fn module(label: &str, passes: Vec<MaterialPass>) -> MaterialModule {
    MaterialModule {
        label: label.into(),
        source: SOURCE.into(),
        passes: passes
            .into_iter()
            .map(|pass| MaterialPass { cull: None, ..pass })
            .collect(),
        textures: vec![],
    }
}

/// White where the sun reaches the ground, dark in shadow.
fn ground() -> MaterialModule {
    module(
        "culling ground",
        vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("lit"),
        )],
    )
}

struct Frame {
    image: Vec<u8>,
    draws: usize,
    prep_ms: f64,
    /// State calls the recorders made, and how many of them reached wgpu.
    state_calls: (usize, usize),
    instance_bytes: usize,
    jobs: usize,
    static_resolved: usize,
    view_projection: Mat4,
}

impl Frame {
    /// Mean red value over the pixels whose ground position lies within `half` of `x` on both axes.
    fn brightness(&self, x: f32, half: f32) -> f32 {
        let inverse = self.view_projection.inverse();
        let (mut sum, mut count) = (0.0, 0);
        for py in 0..SIDE {
            for px in 0..SIDE {
                let world = inverse.project_point3(Vec3::new(
                    (px as f32 + 0.5) / SIDE as f32 * 2.0 - 1.0,
                    1.0 - (py as f32 + 0.5) / SIDE as f32 * 2.0,
                    0.5,
                ));
                if (world.x - x).abs() <= half && world.z.abs() <= half {
                    sum += f32::from(self.image[((py * SIDE + px) * 4) as usize]);
                    count += 1;
                }
            }
        }
        sum / count as f32
    }
}

/// One renderer and the frames it draws, each read back.
struct Stage {
    device: Device,
    queue: Queue,
    renderer: Renderer,
    assets: Assets,
    /// How far above the ground the camera stands.
    height: f32,
    perspective: bool,
}

impl Stage {
    fn new(setup: &RenderSetup) -> Result<Self, Error> {
        let (device, queue) = device()?;
        let renderer = Renderer::new(&GpuCx::new(&device, &queue), FORMAT, setup.preset, setup)?;
        Ok(Self {
            device,
            queue,
            renderer,
            assets: Assets::default(),
            height: 5.0,
            perspective: false,
        })
    }

    /// Draws the scene from straight above `centre`.
    fn shoot(&mut self, scene: &Scene, centre: Vec3) -> Result<Frame, Error> {
        self.shoot_pose(scene, centre, &PaletteArena::new(0, 0))
    }
    fn shoot_pose(
        &mut self,
        scene: &Scene,
        centre: Vec3,
        palettes: &PaletteArena,
    ) -> Result<Frame, Error> {
        let (device, queue) = (&self.device, &self.queue);
        let gpu = GpuCx::new(device, queue);
        let eye = centre + Vec3::new(0.0, self.height, 0.0);
        let view = rh::view::look_at_mat4(eye, centre, Vec3::Z);
        let (near, far) = (self.height - 0.8, self.height + 0.2);
        let projection = if self.perspective {
            #[allow(clippy::disallowed_methods, reason = "match the ground coverage")]
            let angle = 2.0 * (VIEW / self.height).atan();
            rh::proj::directx::perspective(angle, 1.0, near, far)
        } else {
            rh::proj::directx::orthographic(-VIEW, VIEW, -VIEW, VIEW, near, far)
        };
        let view_projection = projection * view;
        let size = Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        };
        let target = device.create_texture(&TextureDescriptor {
            label: Some("culling readback"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: FORMAT,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some("culling readback"),
            size: (SIDE * SIDE * 4).into(),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        self.renderer.encode(
            &gpu,
            &mut encoder,
            &target.create_view(&TextureViewDescriptor::default()),
            &FrameGpu {
                time: Default::default(),
                size: [SIDE; 2],
                scene,
                palettes,
                view_projection,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.0,
            },
            &self.assets,
            SceneOverlays::default(),
        )?;
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            TexelCopyBufferInfo {
                buffer: &buffer,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(SIDE * 4),
                    rows_per_image: Some(SIDE),
                },
            },
            size,
        );
        let submit = queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        slice.map_async(MapMode::Read, move |result| tx.send(result).unwrap());
        device.poll(PollType::Wait {
            submission_index: Some(submit),
            timeout: Some(std::time::Duration::from_secs(30)),
        })?;
        rx.recv_timeout(std::time::Duration::from_secs(30))??;
        let stats = self.renderer.frame_stats();
        Ok(Frame {
            image: slice.get_mapped_range()?.to_vec(),
            draws: stats.draws,
            prep_ms: stats.cpu_ms(amper_render::pipeline_stats::FrameStage::Prep),
            state_calls: (stats.state_calls, stats.state_calls_forwarded),
            instance_bytes: stats.uploads.instance_bytes,
            jobs: stats.jobs,
            static_resolved: stats.static_resolved,
            view_projection,
        })
    }

    /// A streamed model's geometry arrives, as the asset loader reports it.
    fn stream(&mut self, id: ModelId, revision: u64, model: Model) -> Result<(), Error> {
        self.renderer.asset_event(
            &GpuCx::new(&self.device, &self.queue),
            AssetEvent::GeometryReady {
                id,
                revision,
                model: Arc::new(model),
            },
        )
    }
}

/// The lighting and the ground model the scenes share: a low sun from the west, so a slab
/// 0.2 m up throws its shadow 2 m east.
fn setup() -> RenderSetup {
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.ssao = None;
    setup.set_lighting(&Lighting {
        sun_direction: Vec3::new(1.0, -0.1, 0.0).normalize(),
        ..Lighting::default()
    });
    setup.register_model(GROUND, square(4.0));
    setup.set_material_module(GROUND, ground());
    setup
}

/// Renders the ground, plus the slab at `slab` when given, from straight above the origin.
fn render(slab_module: &MaterialModule, slab: Option<Vec3>) -> Result<Frame, Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.3));
    setup.set_material_module(SLAB, slab_module.clone());
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    if let Some(at) = slab {
        scene.mesh(SLAB, Affine3A::from_translation(at), &Look::default());
    }
    Stage::new(&setup)?.shoot(&scene, Vec3::ZERO)
}

/// A black slab that casts a shadow.
fn caster() -> MaterialModule {
    module(
        "culling caster",
        vec![
            MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None),
            MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("black")),
        ],
    )
}

/// A slab in the instance's own colour, drawn only at full opacity.
fn tinted() -> MaterialModule {
    module(
        "culling tinted",
        vec![MaterialPass {
            instance_filter: Some(InstanceFilter::AtLeast {
                row: 0,
                component: 3,
                threshold: 1,
            }),
            ..MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("tint"))
        }],
    )
}

fn look(color: [f32; 3]) -> Look {
    Look {
        color,
        ..Look::default()
    }
}

fn at(x: f32, z: f32) -> Affine3A {
    Affine3A::from_translation(Vec3::new(x, 0.2, z))
}

/// The ground and `slabs`, as one static world.
fn world(slabs: impl IntoIterator<Item = (Affine3A, Look)>) -> StaticWorldDesc {
    let ground = (GROUND, Affine3A::IDENTITY, Look::default());
    StaticWorldDesc {
        meshes: std::iter::once(ground)
            .chain(slabs.into_iter().map(|(xf, look)| (SLAB, xf, look)))
            .collect(),
    }
}

fn scene_of(world: StaticWorldId) -> Scene {
    let mut scene = Scene::default();
    scene.set_world(world);
    scene
}

/// Slabs a hundred metres and more from the origin, outside the view and both cascades.
fn far_slabs(count: usize) -> impl Iterator<Item = (Affine3A, Look)> {
    (0..count).map(|i| (at(100.0 + i as f32, 100.0), Look::default()))
}

#[test]
fn a_draw_distance_culls_a_visible_slab_but_keeps_its_shadow_draw() -> Result<(), Error> {
    // The ground and a slab above its middle. It is within the view, but farther from the eye
    // (4.8 m) than a 4.3 m draw distance. The ground's bounding sphere reaches back inside.
    let slab = |at: Option<Vec3>, distance: Option<f32>| -> Result<Frame, Error> {
        let mut setup = setup();
        setup.register_model(SLAB, square(0.3));
        setup.set_material_module(SLAB, caster());
        setup.draw_distance = distance;
        let mut scene = Scene::default();
        scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        if let Some(at) = at {
            scene.mesh(SLAB, Affine3A::from_translation(at), &Look::default());
        }
        Stage::new(&setup)?.shoot(&scene, Vec3::ZERO)
    };
    let middle = Some(Vec3::new(0.0, 0.2, 0.0));
    let drawn = slab(middle, None)?;
    let culled = slab(middle, Some(4.3))?;
    let bare = slab(None, Some(4.3))?;

    assert!(
        drawn.brightness(0.0, 0.15) < 16.0,
        "without a draw distance the black slab covers the middle"
    );
    assert!(
        culled.brightness(0.0, 0.15) > 240.0,
        "past the draw distance the ground is drawn and the slab is not: {}",
        culled.brightness(0.0, 0.15)
    );
    assert_eq!(
        culled.image, bare.image,
        "the culled slab leaves no colour behind"
    );
    assert!(
        bare.draws < culled.draws && culled.draws < drawn.draws,
        "the slab keeps its shadow draws only: {} bare, {} culled, {} drawn",
        bare.draws,
        culled.draws,
        drawn.draws
    );
    Ok(())
}

#[test]
fn the_presets_draw_distance_leaves_an_orthographic_camera_alone() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    // The slab is farther from the eye than Mobile's 60 m. The ground's bounding sphere is not.
    let middle = |perspective, distance, group: bool| -> Result<f32, Error> {
        let mut setup = setup();
        setup.preset = Preset::Mobile;
        setup.draw_distance = distance;
        setup.register_model(SLAB, square(0.3));
        setup.set_material_module(SLAB, caster());
        let mut stage = Stage::new(&setup)?;
        stage.height = 64.0;
        stage.perspective = perspective;
        let mut scene = Scene::default();
        scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        if group {
            let placement = Placement::new(at(0.0, 0.0), [1.0; 4], [0.0; 4]);
            Arc::new(MultiMesh::new([placement], 1.0, 0.43, 0.0))
                .submit(&mut scene, SLAB, [0.0; 3], None);
        } else {
            scene.mesh(SLAB, at(0.0, 0.0), &Look::default());
        }
        Ok(stage.shoot(&scene, Vec3::ZERO)?.brightness(0.0, 0.15))
    };
    for group in [false, true] {
        let orthographic = middle(false, None, group)?;
        assert!(
            orthographic < 16.0,
            "an orthographic camera draws the slab, in a group {group}: {orthographic}"
        );
        let perspective = middle(true, None, group)?;
        assert!(
            perspective > 240.0,
            "a perspective camera stops at 60 m, in a group {group}: {perspective}"
        );
        let chosen = middle(false, Some(60.0), group)?;
        assert!(
            chosen > 240.0,
            "the game's own distance holds for every camera, in a group {group}: {chosen}"
        );
    }
    Ok(())
}

#[test]
fn a_secondary_room_alone_blocks_light_through_a_partition() -> Result<(), Error> {
    use amper_render::gi::{DebugView, Solid, Volume};
    let mut setup = setup();
    let mut material = ground();
    // Test a segment across the wall with the second grid's visibility data.
    material.source = r"
        @fragment fn lit(v: Fragment) -> @location(0) vec4f {
            let p = vec3f(-0.5, 0., 0.);
            let open = gi_visible(348u, p, vec3f(1., 0., 0.), vec3f(0., 1., 0.), 1u, p);
            let blocked = frame.gi[3].y == 0. && frame.gi[423].y > 0. && !open;
            return vec4f(vec3f(select(0., 1., blocked)), 1.);
        }
    "
    .into();
    setup.set_material_module(GROUND, material);
    let mut stage = Stage::new(&setup)?;
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.gi_volume = Some((
        Volume {
            spacing: 0.,
            ..Default::default()
        },
        DebugView::Off,
    ));
    scene.gi_secondary = Some(Volume::default());
    scene.gi_solids.push(Solid {
        center: Vec3::ZERO,
        half_extent: Vec3::new(0.01, 1., 1.),
        albedo: Vec3::ONE,
    });
    let blocked = stage.shoot(&scene, Vec3::ZERO)?.brightness(0., 0.15);
    assert!(
        blocked > 240.,
        "the partition blocks the segment: {blocked}"
    );
    scene.gi_solids[0].center.x = 2.;
    let open = stage.shoot(&scene, Vec3::ZERO)?.brightness(0., 0.15);
    assert!(
        open < 16.,
        "moving the partition clears the segment: {open}"
    );
    Ok(())
}

#[test]
fn new_generated_geometry_shows_at_once_when_the_upload_budget_is_spent() -> Result<(), Error> {
    let mut assets = Assets::default();
    let [other, page] = [assets.reserve_terrain()?, assets.reserve_terrain()?];
    let mut setup = setup();
    setup.set_material_module(other, caster());
    setup.set_material_module(page, caster());
    let mut stage = Stage::new(&setup)?;
    stage.assets = assets;
    stage.renderer.set_draw_upload_budget(Some(1));

    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.mesh(page, at(0.0, 0.0), &Look::default());
    stage.assets.publish_terrain(page, square(0.3));
    let first = stage.shoot(&scene, Vec3::ZERO)?;
    let centre = first.brightness(0.0, 0.15);
    assert!(centre < 16.0, "the page is drawn: {centre}");
    // The old page covers this strip on the sunward side. The smaller one leaves it lit.
    let edge = first.brightness(-0.25, 0.03);
    assert!(edge < 16.0, "the original page covers the strip: {edge}");

    // Another model comes first and spends the budget. The page has a new version.
    scene.clear();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.mesh(other, at(100.0, 100.0), &Look::default());
    scene.mesh(page, at(0.0, 0.0), &Look::default());
    stage.assets.publish_terrain(other, square(0.3));
    stage.assets.publish_terrain(page, square(0.2));
    let second = stage.shoot(&scene, Vec3::ZERO)?;
    let centre = second.brightness(0.0, 0.15);
    assert!(centre < 16.0, "the page does not vanish: {centre}");
    let edge = second.brightness(-0.25, 0.03);
    assert!(edge > 240.0, "the new page exposes the strip: {edge}");
    Ok(())
}

#[test]
fn registered_cells_use_padded_draw_distance_and_still_cast_shadows() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    let mut setup = setup();
    setup.draw_distance = Some(4.3);
    setup.register_model(SLAB, square(0.3));
    setup.set_material_module(SLAB, caster());
    let mut stage = Stage::new(&setup)?;
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    let bare = stage.shoot(&scene, Vec3::ZERO)?;
    let submit = |scene: &mut Scene, padding| {
        Arc::new(MultiMesh::new(
            [Placement::new(at(0., 0.), [1.; 4], [0.; 4])],
            1.,
            0.43,
            padding,
        ))
        .submit(scene, SLAB, [0.; 3], None);
    };
    submit(&mut scene, 0.);
    let far = stage.shoot(&scene, Vec3::ZERO)?;
    assert!(far.image == bare.image);
    assert!(far.draws > bare.draws, "the far cell still casts shadows");
    scene.clear();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    submit(&mut scene, 0.1);
    let touching = stage.shoot(&scene, Vec3::ZERO)?;
    assert!(touching.brightness(0., 0.15) < 16.);
    Ok(())
}

#[test]
fn alternating_windings_share_shadow_draws_per_cascade() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.3));
    let mut slab = caster();
    slab.passes[1].fragment = Some("tint");
    slab.source = TINT_ONLY.into();
    setup.set_material_module(SLAB, slab);
    // Off screen so every slab draw is a shadow draw.
    let place = at(-2., 0.);
    let mirror = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    // The mirrored copy splits the 32 plain ones into two runs of the
    // uploaded world, which costs one draw more and no upload.
    let slabs = (0..33).map(|i| {
        let transform = if i == 16 { place * mirror } else { place };
        (transform, Look::default())
    });
    let cached = scene_of(setup.build_static_world(&world(slabs)));
    let mut stage = Stage::new(&setup)?;
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    let bare = stage.shoot(&scene, Vec3::ZERO)?;
    let pair = |scene: &mut Scene| {
        scene.mesh(SLAB, place, &Look::default());
        scene.mesh(SLAB, place * mirror, &Look::default());
    };
    pair(&mut scene);
    let reference = stage.shoot(&scene, Vec3::ZERO)?;
    assert!(reference.brightness(0., 0.15) < 150.);
    for _ in 0..7 {
        pair(&mut scene);
    }
    let repeated = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!(repeated.jobs, 17);
    assert_eq!(repeated.draws, reference.draws);
    assert_eq!(repeated.image, reference.image);
    let kept = stage.shoot(&cached, Vec3::ZERO)?;
    assert_eq!(kept.jobs, 34);
    // One draw for each winding in every cascade that sees the slabs.
    let cascades = (reference.draws - bare.draws) / 2;
    assert!(cascades > 0);
    assert_eq!(kept.draws, reference.draws + cascades);
    assert_eq!(kept.image, reference.image);
    let again = stage.shoot(&cached, Vec3::ZERO)?;
    assert_eq!(again.instance_bytes, 0, "the shadows need no copies");

    // The same material also draws colour. A third run must still win a tie.
    let mut visible = Scene::default();
    let red = look([1., 0., 0.]);
    let blue = look([0., 0., 1.]);
    let place = at(0., 0.);
    visible.mesh(SLAB, place, &red);
    visible.mesh(SLAB, place * mirror, &blue);
    visible.mesh(SLAB, place, &red);
    assert!(stage.shoot(&visible, Vec3::ZERO)?.brightness(0., 0.15) > 200.);
    Ok(())
}

#[test]
fn alternating_moving_slabs_share_one_velocity_draw() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.1));
    setup.set_material_module(SLAB, tinted());
    let mut stage = Stage::new(&setup)?;
    let mut shoot = |step: f32| -> Result<usize, Error> {
        let mut scene = Scene::default();
        scene.set_camera_effects(amper_render::CameraEffects {
            shutter_angle: 180.,
            ..Default::default()
        });
        for i in 0..8 {
            let sign = if i & 1 == 0 { 1. } else { -1. };
            let root = at(step, 0.) * Affine3A::from_scale(Vec3::new(sign, 1., 1.));
            scene.with_motion_id(i, |s| s.mesh(SLAB, root, &Look::default()));
        }
        assert_eq!(stage.shoot(&scene, Vec3::ZERO)?.jobs, 8);
        Ok(stage.renderer.frame_stats().instanced_draws)
    };
    // Every colour run is one slab. Only the second frame has motion.
    let first = shoot(0.)?;
    assert_eq!(shoot(0.1)?, first + 1);
    Ok(())
}

#[test]
fn an_off_screen_caster_keeps_its_shadow_and_loses_only_its_colour_draw() -> Result<(), Error> {
    let caster = caster();
    let empty = render(&caster, None)?;
    let on_screen = render(&caster, Some(Vec3::new(0.0, 0.2, 0.0)))?;
    // West of the view, between the sun and the ground the camera sees.
    let off_screen = render(&caster, Some(Vec3::new(-2.0, 0.2, 0.0)))?;
    let nowhere = render(&caster, Some(Vec3::new(0.0, 0.2, 60.0)))?;

    assert!(
        empty.brightness(0.0, 0.15) > 240.0,
        "the bare ground is lit: {}",
        empty.brightness(0.0, 0.15)
    );
    assert!(
        off_screen.brightness(0.0, 0.15) < 0.6 * empty.brightness(0.0, 0.15),
        "the off-screen slab still shadows the middle of the view: {} against {}",
        off_screen.brightness(0.0, 0.15),
        empty.brightness(0.0, 0.15)
    );
    assert!(
        empty.draws < off_screen.draws && off_screen.draws < on_screen.draws,
        "off screen the slab is drawn into the shadow map only: \
         {} without it, {} off screen, {} on screen",
        empty.draws,
        off_screen.draws,
        on_screen.draws
    );
    assert_eq!(
        (nowhere.draws, nowhere.instance_bytes),
        (empty.draws, empty.instance_bytes),
        "a slab outside the view and every cascade costs no draw and no instance upload"
    );
    assert_eq!(nowhere.image, empty.image);
    let (calls, forwarded) = on_screen.state_calls;
    assert!(
        forwarded < calls,
        "draws sharing state forward it once per pass: {forwarded} of {calls} calls"
    );
    Ok(())
}

/// Slabs of different models, each at its place along x.
fn slabs(vertex: &'static str, places: &[f32]) -> Result<Frame, Error> {
    let mut setup = setup();
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    for (i, &x) in places.iter().enumerate() {
        let id = ModelId(SLAB.0 + i as u32);
        setup.register_model(id, square(0.1));
        let pass = MaterialPass::new(MaterialPhase::Opaque, vertex, Some("black"));
        setup.set_material_module(id, module("culling slabs", vec![pass]));
        let at = Affine3A::from_translation(Vec3::new(x, 0.2, 0.0));
        scene.mesh(id, at, &Look::default());
    }
    Stage::new(&setup)?.shoot(&scene, Vec3::ZERO)
}

#[test]
fn draws_of_different_models_share_one_instance_binding() -> Result<(), Error> {
    let two = slabs("mesh_vertex", &[-0.5, 0.0])?;
    let three = slabs("mesh_vertex", &[-0.5, 0.0, 0.5])?;
    for x in [-0.5, 0.0, 0.5] {
        assert!(three.brightness(x, 0.05) < 1.0, "the slab at {x} is drawn");
    }
    assert_eq!(three.draws, two.draws + 1);
    // Its material, two vertex buffers and indices. The instances are bound already.
    assert_eq!(three.state_calls.1 - two.state_calls.1, 4);
    Ok(())
}

#[test]
fn a_shader_that_reads_the_instance_index_still_counts_from_zero() -> Result<(), Error> {
    let places = [-0.5, 0.0, 0.5];
    let plain = slabs("mesh_vertex", &places)?;
    let indexed = slabs("two_metres_east_per_index", &places)?;
    assert_eq!(indexed.image, plain.image);
    Ok(())
}

#[test]
fn a_custom_vertex_stage_is_skipped_only_within_the_slack_it_declares() -> Result<(), Error> {
    // The slab's bounds are 2 m west of the view; its vertex stage draws it in the middle.
    let west = Some(Vec3::new(-2.0, 0.2, 0.0));
    let pass = MaterialPass::new(MaterialPhase::Opaque, "two_metres_east", Some("black"));
    assert_eq!(pass.vertex_slack, f32::INFINITY);
    let middle = |slack| -> Result<f32, Error> {
        let pass = MaterialPass {
            vertex_slack: slack,
            ..pass.clone()
        };
        Ok(render(&module("culling shifted", vec![pass]), west)?.brightness(0.0, 0.15))
    };

    assert!(middle(f32::INFINITY)? < 16.0, "undeclared: always drawn");
    assert!(middle(2.0)? < 16.0, "the declared slack reaches the view");
    assert!(
        middle(0.5)? > 240.0,
        "a slack that stops short of the view leaves the slab out"
    );
    Ok(())
}

#[test]
fn world_meshes_no_view_can_see_are_never_built() -> Result<(), Error> {
    let seen = [at(-0.4, 0.0), at(0.3, 0.3), at(-2.0, 0.0)];
    let seen = || seen.into_iter().map(|xf| (xf, Look::default()));
    let mut setup = setup();
    setup.register_model(SLAB, square(0.1));
    setup.set_material_module(SLAB, caster());
    let crowded = setup.build_static_world(&world(seen().chain(far_slabs(500))));
    let bare = setup.build_static_world(&world(seen()));

    let mut stage = Stage::new(&setup)?;
    let first = stage.shoot(&scene_of(crowded), Vec3::ZERO)?;
    let again = stage.shoot(&scene_of(crowded), Vec3::ZERO)?;
    let reference = Stage::new(&setup)?.shoot(&scene_of(bare), Vec3::ZERO)?;

    assert_eq!(first.static_resolved, 504, "the ground and every slab");
    assert_eq!(again.static_resolved, 0, "the resolved world is kept");
    assert_eq!(first.jobs, 4, "the ground and the three slabs a view sees");
    let instance = reference.instance_bytes / 4;
    assert_eq!(
        first.instance_bytes,
        504 * instance,
        "the first frame uploads the whole world once"
    );
    assert_eq!(
        again.instance_bytes, 0,
        "later frames only cull the uploaded world"
    );
    for frame in [&first, &again] {
        assert_eq!(
            (frame.jobs, frame.draws),
            (reference.jobs, reference.draws),
            "the far slabs cost what a world without them costs"
        );
        assert!(frame.image == reference.image);
    }

    // A pass that does not say how far its vertex stage reaches is never skipped.
    let shifted = MaterialPass::new(MaterialPhase::Opaque, "two_metres_east", Some("black"));
    setup.set_material_module(SLAB, module("culling shifted", vec![shifted]));
    let undeclared = Stage::new(&setup)?.shoot(&scene_of(crowded), Vec3::ZERO)?;
    assert_eq!(undeclared.jobs, 504);
    Ok(())
}

#[test]
fn scattered_world_look_overrides_add_only_one_draw() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.025));
    setup.set_material_module(SLAB, tinted());
    let mut layout = StaticWorldDesc {
        meshes: (0..500)
            .map(|i| {
                let x = (i % 25) as f32 * 0.06 - 0.72;
                let z = (i / 25) as f32 * 0.06 - 0.57;
                (SLAB, at(x, z), Look::default())
            })
            .collect(),
    };
    let mut scene = scene_of(setup.build_static_world(&layout));
    let red = look([1., 0., 0.]);
    for i in (2..500).step_by(5) {
        scene.set_world_look(i, red);
        layout.meshes[i].2 = red;
    }
    // The same colours baked into the world need just one slab draw.
    let baked = scene_of(setup.build_static_world(&layout));
    let mut stage = Stage::new(&setup)?;
    let reference = stage.shoot(&baked, Vec3::ZERO)?;
    let overridden = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!(overridden.jobs, 500);
    assert_eq!(stage.renderer.frame_stats().instanced_draws, 2);
    assert_eq!(overridden.draws, reference.draws + 1);
    assert_eq!(overridden.image, reference.image);
    Ok(())
}

#[test]
fn a_kept_world_follows_the_camera_the_looks_and_the_world_in_use() -> Result<(), Error> {
    let red = look([1.0, 0.0, 0.0]);
    let hidden = Look {
        opacity: 0.0,
        ..red
    };
    let slabs = |look| {
        [(at(-0.4, 0.0), look), (at(3.0, 0.0), red)]
            .into_iter()
            .chain(far_slabs(50))
    };
    let mut setup = setup();
    setup.register_model(SLAB, square(0.1));
    setup.set_material_module(SLAB, tinted());
    let plain = setup.build_static_world(&world(slabs(red)));
    let overridden = setup.build_static_world(&world(slabs(hidden)));
    let east = Vec3::new(3.0, 0.0, 0.0);
    let fresh = |world, centre| -> Result<Frame, Error> {
        Stage::new(&setup)?.shoot(&scene_of(world), centre)
    };

    let mut stage = Stage::new(&setup)?;
    let first = stage.shoot(&scene_of(plain), Vec3::ZERO)?;
    assert!(first.static_resolved > 0);

    // The camera moves: the same kept jobs are tested against the new view.
    let moved = stage.shoot(&scene_of(plain), east)?;
    assert_eq!(moved.static_resolved, 0);
    assert!(moved.image != first.image);
    assert!(moved.image == fresh(plain, east)?.image);

    // A look override is applied to the kept job each frame, and gone the frame after.
    let mut scene = scene_of(plain);
    scene.set_world_look(1, hidden);
    let looked = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!(looked.static_resolved, 0);
    assert!(
        looked.draws < first.draws,
        "the filtered pass drops the slab"
    );
    assert!(looked.image == fresh(overridden, Vec3::ZERO)?.image);
    let restored = stage.shoot(&scene_of(plain), Vec3::ZERO)?;
    assert_eq!(restored.static_resolved, 0);
    assert!(restored.image == first.image);

    // Another world replaces the kept jobs, and so does coming back.
    let swapped = stage.shoot(&scene_of(overridden), Vec3::ZERO)?;
    assert!(swapped.static_resolved > 0);
    assert!(swapped.image == looked.image);
    let back = stage.shoot(&scene_of(plain), Vec3::ZERO)?;
    assert!(back.static_resolved > 0);
    assert!(back.image == first.image);
    Ok(())
}

#[test]
fn unrelated_geometry_and_morphs_keep_the_static_instance_buffer() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.1));
    let scene = scene_of(setup.build_static_world(&world(far_slabs(500))));
    let mut stage = Stage::new(&setup)?;
    assert_eq!(stage.shoot(&scene, Vec3::ZERO)?.static_resolved, 501);
    let other = ModelId(0xabcd);
    stage.stream(other, 1, square(0.2))?;
    let streamed = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!((streamed.static_resolved, streamed.instance_bytes), (0, 0));
    let pose = square(0.08);
    for id in [other, SLAB] {
        assert!(stage.renderer.set_morph_vertices(
            &stage.device,
            id,
            0,
            0,
            &pose.meshes[0].primitives[0].vertices
        ));
        let frame = stage.shoot(&scene, Vec3::ZERO)?;
        assert_eq!((frame.static_resolved, frame.instance_bytes), (0, 0));
    }
    Ok(())
}

#[test]
fn mip_and_pose_updates_need_no_new_static_uploads_or_pipelines() -> Result<(), Error> {
    let (device, queue) = device()?;
    // Exercise eager preparation and the on-demand policy used by browsers.
    for (preset, on_demand) in [(Preset::Mobile, false), (Preset::Medium, true)] {
        let mut setup = setup();
        setup.pipelines_on_demand(on_demand);
        let placements = [(at(0., 0.), Look::default())]
            .into_iter()
            .chain(far_slabs(1000));
        let scene = scene_of(setup.build_static_world(&world(placements)));
        let renderer = Renderer::new(&GpuCx::new(&device, &queue), FORMAT, preset, &setup)?;
        let mut stage = Stage {
            device: device.clone(),
            queue: queue.clone(),
            renderer,
            assets: Assets::default(),
            height: 5.0,
            perspective: false,
        };
        let mut model = square(0.3);
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(amper_assets::Material {
            base_color_texture: Some(amper_assets::TextureRef {
                texture: 0,
                uv_set: 0,
                wrap: [amper_assets::Wrap::Clamp; 2],
                min_filter: None,
                mag_filter: None,
            }),
            ..Default::default()
        });
        stage.stream(SLAB, 1, model)?;
        assert_eq!(stage.shoot(&scene, Vec3::ZERO)?.static_resolved, 1002);
        let counts = stage.renderer.pipeline_counts();
        let layout = amper_assets::TextureLayout {
            width: 4,
            height: 4,
            levels: 3,
            format: amper_assets::TextureFormat::Rgba8,
        };
        for level in (0..layout.levels).rev() {
            let side = layout.width >> level;
            stage.renderer.asset_event(
                &GpuCx::new(&device, &queue),
                AssetEvent::MipReady {
                    id: SLAB,
                    revision: 1,
                    texture: 0,
                    level,
                    layout,
                    lease: None,
                    mip: amper_assets::Mip {
                        width: side,
                        height: side,
                        bytes: vec![255; (side * side * 4) as usize],
                    },
                },
            )?;
            let pose = square(0.1 + 0.04 * level as f32);
            assert!(stage.renderer.set_morph_vertices(
                &device,
                SLAB,
                0,
                0,
                &pose.meshes[0].primitives[0].vertices,
            ));
            let frame = stage.shoot(&scene, Vec3::ZERO)?;
            assert_eq!(
                (frame.static_resolved, frame.instance_bytes),
                (0, 0),
                "{preset:?} mip {level}"
            );
            assert_eq!(
                stage.renderer.pipeline_counts(),
                counts,
                "{preset:?} mip {level}"
            );
        }
    }
    Ok(())
}

#[test]
fn a_kept_world_is_resolved_again_when_a_model_arrives_or_is_replaced() -> Result<(), Error> {
    let mut setup = setup();
    setup.set_material_module(SLAB, caster());
    let slabs = [at(0.0, 0.0), at(0.4, 0.4)].map(|xf| (xf, Look::default()));
    let world = setup.build_static_world(&world(slabs.into_iter().chain(far_slabs(50))));
    let scene = scene_of(world);
    // What a renderer that only ever saw this revision of the slab draws.
    let fresh = |revision, half| -> Result<Frame, Error> {
        let mut stage = Stage::new(&setup)?;
        stage.stream(SLAB, revision, square(half))?;
        stage.shoot(&scene, Vec3::ZERO)
    };

    let mut stage = Stage::new(&setup)?;
    let missing = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!(
        (missing.static_resolved, missing.jobs),
        (1, 1),
        "the ground"
    );

    stage.stream(SLAB, 1, square(0.1))?;
    let small = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!((small.static_resolved, small.jobs), (53, 3));
    assert!(small.image != missing.image);
    assert!(small.image == fresh(1, 0.1)?.image);
    assert_eq!(stage.shoot(&scene, Vec3::ZERO)?.static_resolved, 0);

    // The replacement is three times the size.
    stage.stream(SLAB, 2, square(0.3))?;
    let large = stage.shoot(&scene, Vec3::ZERO)?;
    assert_eq!((large.static_resolved, large.jobs), (53, 3));
    assert!(large.image != small.image);
    assert!(large.image == fresh(2, 0.3)?.image);
    Ok(())
}

#[test]
fn world_and_frame_instances_blend_in_the_order_they_were_submitted() -> Result<(), Error> {
    let blended = MaterialPass {
        blend: Some(BlendState::ALPHA_BLENDING),
        ..MaterialPass::new(MaterialPhase::Transparent, "mesh_vertex", Some("tint"))
    };
    let mut setup = setup();
    setup.register_model(SLAB, square(0.3));
    setup.set_material_module(SLAB, module("culling blended", vec![blended]));
    let [red, green, blue] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(look);
    // Three slabs in one place: equal depth, so only submission order decides the blend.
    let here = at(0.0, 0.0);
    let ground_only = setup.build_static_world(&world([]));
    let with_slabs = setup.build_static_world(&world([(here, green), (here, blue)]));
    let shoot = |world, looks: &[Look]| -> Result<Frame, Error> {
        let mut scene = scene_of(world);
        for look in looks {
            scene.mesh(SLAB, here, look);
        }
        Stage::new(&setup)?.shoot(&scene, Vec3::ZERO)
    };

    let mixed = shoot(with_slabs, &[red])?;
    let submitted = shoot(ground_only, &[red, green, blue])?;
    let reversed = shoot(ground_only, &[blue, green, red])?;
    assert!(submitted.image != reversed.image, "the order shows");
    assert!(mixed.image == submitted.image);
    assert_eq!(mixed.draws, submitted.draws);
    Ok(())
}

/// The same passes with no declared slack, so nothing is ever left out of any view.
fn unculled(module: &MaterialModule) -> MaterialModule {
    let mut module = module.clone();
    for pass in &mut module.passes {
        pass.vertex_slack = f32::INFINITY;
    }
    module
}

/// Draws one world of slabs with `module`, culled and unculled, then the culled frame again.
fn culled_and_not(
    module: MaterialModule,
    slabs: impl IntoIterator<Item = (Affine3A, Look)>,
) -> Result<[Frame; 3], Error> {
    let mut setup = setup();
    setup.register_model(SLAB, square(0.1));
    let world = setup.build_static_world(&world(slabs));
    setup.set_material_module(SLAB, unculled(&module));
    let all = Stage::new(&setup)?.shoot(&scene_of(world), Vec3::ZERO)?;
    setup.set_material_module(SLAB, module);
    let mut stage = Stage::new(&setup)?;
    let culled = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    let again = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    Ok([culled, all, again])
}

#[test]
fn a_world_batch_the_views_see_differently_is_uploaded_once() -> Result<(), Error> {
    // West of the view, where only the shadow pass draws it; in the view; out of every view.
    let slabs = [at(-2.0, 0.0), at(0.3, 0.3), at(-0.3, -0.3)].map(|xf| (xf, Look::default()));
    let [culled, all, again] = culled_and_not(caster(), slabs.into_iter().chain(far_slabs(20)))?;
    let instance = all.instance_bytes / 24;
    assert_eq!(
        all.instance_bytes,
        24 * instance,
        "the world's ground and 23 slabs upload once"
    );
    assert_eq!(
        culled.instance_bytes,
        24 * instance,
        "culling changes what is drawn, not the world's one upload"
    );
    assert_eq!(
        again.instance_bytes, 0,
        "a frame that reuses the resolved world uploads no instance data"
    );
    assert_eq!(culled.jobs, 4);
    assert_eq!(culled.draws, all.draws);
    assert!(culled.image == all.image);
    assert!(again.image == culled.image);
    Ok(())
}

#[test]
fn a_view_that_splits_what_the_ordered_passes_draw_keeps_its_own_copy() -> Result<(), Error> {
    let casts = MaterialPass {
        instance_filter: Some(InstanceFilter::AtLeast {
            row: 0,
            component: 3,
            threshold: 1,
        }),
        ..MaterialPass::new(MaterialPhase::Shadow, "shadow_vertex", None)
    };
    let colour = MaterialPass::new(MaterialPhase::Opaque, "mesh_vertex", Some("black"));
    let ghost = Look {
        opacity: 0.0,
        ..Look::default()
    };
    let slabs = [
        (at(-2.0, 0.0), Look::default()),
        (at(0.3, 0.3), ghost),
        (at(-0.3, -0.3), Look::default()),
    ];
    let [culled, all, again] = culled_and_not(
        module("culling ghost", vec![casts, colour]),
        slabs.into_iter().chain(far_slabs(20)),
    )?;
    // The unculled frame uploads the world's 24 primitives once and copies the 22 casters
    // the ghost splits out of each cascade's shadow selector.
    let instance = all.instance_bytes / (24 + 2 * 22);
    assert_eq!(all.instance_bytes, (24 + 2 * 22) * instance);
    assert_eq!(culled.instance_bytes, (24 + 2 * 2) * instance);
    assert_eq!(
        again.instance_bytes,
        2 * 2 * instance,
        "the split caster run is copied each frame; the world itself is not"
    );
    assert!(culled.image == all.image);
    assert!(again.image == culled.image);
    Ok(())
}

#[test]
fn a_still_world_with_gaps_uploads_nothing_after_its_first_frame() -> Result<(), Error> {
    let ghost = Look {
        opacity: 0.0,
        ..Look::default()
    };
    let place = |i: usize| at(-0.7 + 0.15 * (i % 10) as f32, -0.7 + 0.15 * (i / 10) as f32);
    // A grid in view with two gaps, submitted in turns with slabs no view sees.
    let grid = (0..100).map(|i| {
        let shade = look([i as f32 / 100.0, 0.5, 0.2]);
        (place(i), if i == 33 || i == 66 { ghost } else { shade })
    });
    let mut slabs: Vec<_> = grid
        .zip(far_slabs(100))
        .flat_map(|(near, far)| [near, far])
        .collect();
    // Another slab in the place of the first: the later one shows, wherever the world keeps it.
    slabs.push((place(0), look([0.0, 0.0, 1.0])));

    let mut material = tinted();
    material.source = TINT_ONLY.into();
    let mut setup = setup();
    setup.register_model(SLAB, square(0.05));
    setup.set_material_module(SLAB, material);
    let world = setup.build_static_world(&world(slabs.iter().copied()));
    let mut stage = Stage::new(&setup)?;
    let first = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    let again = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    assert!(first.instance_bytes > 0, "the world is uploaded once");
    assert_eq!(again.static_resolved, 0, "the resolved world is kept");
    assert_eq!(again.instance_bytes, 0, "the gaps are drawn around");

    let mut submitted = Scene::default();
    submitted.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    for (xf, look) in &slabs {
        submitted.mesh(SLAB, *xf, look);
    }
    let submitted = Stage::new(&setup)?.shoot(&submitted, Vec3::ZERO)?;
    assert!(submitted.instance_bytes > 0);
    assert_eq!(
        again.draws,
        submitted.draws + 2,
        "each of the two gaps splits the draw"
    );
    assert!(first.image == submitted.image);
    assert!(again.image == submitted.image);
    Ok(())
}

#[test]
fn a_static_world_draws_gaps_in_each_winding_run_from_the_first_upload() -> Result<(), Error> {
    let mut setup = setup();
    let mut slab = square(0.005);
    slab.meshes[0].primitives[0].indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
    setup.register_model(SLAB, slab);
    let mut material = tinted();
    material.passes[0].cull = Some(Face::Back);
    material.source = TINT_ONLY.into();
    setup.set_material_module(SLAB, material);

    // Two rows of 36 with a mirrored one between them, and one filtered slab in each. The outer
    // two lie together in the upload, so the three gaps leave five runs.
    // Submit the coincident pair first. The mirrored copy must win the tie
    // even though it is uploaded with the last slabs submitted.
    let mut plain = Scene::default();
    let mut meshes = Vec::new();
    let mirror = Affine3A::from_scale(Vec3::new(-1., 1., 1.));
    for i in [35, 36]
        .into_iter()
        .chain((0..108).rev().filter(|&i| i != 35 && i != 36))
    {
        let slot = if i == 36 { 35 } else { i };
        let place = at((slot as f32 - 54.) * 0.014, 0.);
        let mirrored = (36..72).contains(&i);
        let mut shade = look(if mirrored { [0., 0., 1.] } else { [1., 0., 0.] });
        if i % 36 == 17 {
            shade.opacity = 0.;
        }
        plain.mesh(SLAB, place, &shade);
        meshes.push((SLAB, if mirrored { place * mirror } else { place }, shade));
    }
    let scene = scene_of(setup.build_static_world(&StaticWorldDesc { meshes }));
    let mut stage = Stage::new(&setup)?;
    let reference = stage.shoot(&plain, Vec3::ZERO)?;
    let first = stage.shoot(&scene, Vec3::ZERO)?;
    assert!(first.instance_bytes > 0);
    assert!(stage.renderer.frame_stats().pipelines > 0);
    let again = stage.shoot(&scene, Vec3::ZERO)?;
    let stats = stage.renderer.frame_stats();
    assert_eq!(
        (again.static_resolved, again.instance_bytes, stats.pipelines),
        (0, 0, 0)
    );
    assert_eq!(stats.instanced_draws, 5);
    assert_eq!(again.draws, reference.draws + 4);
    assert!(first.image == reference.image);
    assert!(again.image == reference.image);
    Ok(())
}

#[test]
fn one_mirrored_slab_does_not_upload_a_still_world_again() -> Result<(), Error> {
    let mut slab = caster();
    slab.passes[1].fragment = Some("tint");
    slab.source = TINT_ONLY.into();
    let mut setup = setup();
    setup.register_model(SLAB, square(0.003));
    setup.set_material_module(SLAB, slab);
    // A row along the sun, so every view takes neighbours. All of them cast.
    let slabs: Vec<_> = (0..200)
        .map(|i| {
            let place = at((i as f32 - 100.0) * 0.007, 0.0);
            let side = if i == 100 { -1.0 } else { 1.0 };
            let mirror = Affine3A::from_scale(Vec3::new(side, 1.0, 1.0));
            (place * mirror, look([i as f32 / 200.0, 0.5, 0.2]))
        })
        .collect();
    let world = setup.build_static_world(&world(slabs.iter().copied()));
    let mut stage = Stage::new(&setup)?;
    let first = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    assert!(first.instance_bytes > 0, "the world is uploaded once");
    let again = stage.shoot(&scene_of(world), Vec3::ZERO)?;
    assert_eq!((again.static_resolved, again.instance_bytes), (0, 0));

    let mut submitted = Scene::default();
    submitted.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    for (place, look) in &slabs {
        submitted.mesh(SLAB, *place, look);
    }
    let submitted = stage.shoot(&submitted, Vec3::ZERO)?;
    assert!(first.image == submitted.image);
    assert!(again.image == submitted.image);
    Ok(())
}

/// Slabs in a grid that do not touch, each in a colour of its own, with the given ones flipped.
fn flipped_slabs(
    count: usize,
    flip: impl Fn(usize) -> bool,
) -> impl Iterator<Item = (Affine3A, Look)> {
    (0..count).map(move |i| {
        let place = at(
            -0.7 + 0.055 * (i % 25) as f32,
            -0.7 + 0.055 * (i / 25) as f32,
        );
        let side = if flip(i) { -1.0 } else { 1.0 };
        let shade = look([i as f32 / count as f32, 0.5, 0.2]);
        (
            place * Affine3A::from_scale(Vec3::new(side, 1.0, 1.0)),
            shade,
        )
    })
}

/// One-sided slabs that cast shadows, of a material whose passes all settle by depth.
fn sorted_slabs() -> RenderSetup {
    let mut setup = setup();
    let mut slab = square(0.02);
    slab.meshes[0].primitives[0].indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
    setup.register_model(SLAB, slab);
    let mut material = caster();
    material.passes[1].fragment = Some("tint");
    material.passes[1].cull = Some(Face::Back);
    material.source = TINT_ONLY.into();
    setup.set_material_module(SLAB, material);
    setup
}

/// The ground and `slabs`, each submitted by itself.
fn one_by_one(slabs: &[(Affine3A, Look)]) -> Scene {
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    for (place, look) in slabs {
        scene.mesh(SLAB, *place, look);
    }
    scene
}

#[test]
fn five_hundred_alternating_props_of_a_world_take_two_draws_in_each_view() -> Result<(), Error> {
    let mut setup = sorted_slabs();
    let mut slabs: Vec<_> = flipped_slabs(500, |i| i % 2 == 1).collect();
    // Copies in one place still take turns: the last one shows, whichever side it has.
    let (place, _) = slabs[100];
    let mirror = Affine3A::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    slabs.push((place * mirror, look([1.0, 0.0, 0.0])));
    slabs.push((place, look([0.0, 0.0, 1.0])));
    let tied = setup.build_static_world(&world(slabs.iter().copied()));
    let alternating = setup.build_static_world(&world(slabs[..500].iter().copied()));
    let ordinary = setup.build_static_world(&world(flipped_slabs(500, |_| false)));
    let bare = setup.build_static_world(&world([]));
    let mut stage = Stage::new(&setup)?;
    let mut kept = |world| -> Result<Frame, Error> {
        stage.shoot(&scene_of(world), Vec3::ZERO)?;
        stage.shoot(&scene_of(world), Vec3::ZERO)
    };
    let bare = kept(bare)?;
    let ordinary = kept(ordinary)?;
    let alternating = kept(alternating)?;
    let tied = kept(tied)?;
    // One draw for the colour and one for each shadow view that sees the slabs.
    let once = ordinary.draws - bare.draws;
    assert!((2..=5).contains(&once), "{once}");
    assert_eq!(alternating.draws, bare.draws + 2 * once);
    assert_eq!(alternating.instance_bytes, 0);
    // The ordinary copy that lies on the mirrored one comes after it, in a third draw.
    assert_eq!(tied.draws, bare.draws + 3 * once);

    let submitted = stage.shoot(&one_by_one(&slabs[..500]), Vec3::ZERO)?;
    assert!(alternating.image == submitted.image);
    let submitted = stage.shoot(&one_by_one(&slabs), Vec3::ZERO)?;
    assert!(tied.image == submitted.image);
    assert!(tied.image != alternating.image);
    Ok(())
}

#[test]
fn a_group_with_random_flips_takes_two_draws_in_each_view() -> Result<(), Error> {
    use amper_render::multimesh::{MultiMesh, Placement};
    // The bits of a fixed number, over and over: no order that a sort could profit from.
    let flip = |i: usize| (0x9e37_79b9_7f4a_7c15_u64 >> (i % 61)) & 1 == 1;
    let group = |slabs: &[(Affine3A, Look)]| {
        let mut scene = Scene::default();
        scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
        let placements = slabs.iter().map(|(place, look)| {
            let [tint, custom] = look.payload();
            Placement::new(*place, tint, custom)
        });
        let mesh = Arc::new(MultiMesh::new(placements, 1000.0, 0.03, 0.0));
        mesh.submit(&mut scene, SLAB, [0.0; 3], None);
        scene
    };
    // Away from the origin, where cells meet, so that one cell holds them all.
    let centre = Vec3::new(5.0, 0.0, 5.0);
    let moved =
        |(place, look): (Affine3A, Look)| (Affine3A::from_translation(centre) * place, look);
    let mut ground = sorted_slabs();
    ground.register_model(GROUND, square(40.0));
    let mut stage = Stage::new(&ground)?;
    let mut bare = Scene::default();
    bare.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    let bare = stage.shoot(&bare, centre)?;

    let ordinary: Vec<_> = flipped_slabs(500, |_| false).map(moved).collect();
    let ordinary = stage.shoot(&group(&ordinary), centre)?;
    let mut slabs: Vec<_> = flipped_slabs(500, flip).map(moved).collect();
    let flipped = stage.shoot(&group(&slabs), centre)?;
    let once = ordinary.draws - bare.draws;
    assert!((2..=5).contains(&once), "{once}");
    assert_eq!(flipped.draws, bare.draws + 2 * once);
    let submitted = stage.shoot(&one_by_one(&slabs), centre)?;
    assert!(flipped.image == submitted.image);

    // Two copies in the place of an ordinary one: the last shows, and it is not mirrored.
    let ordinary = (0..500).find(|&i| !flip(i)).unwrap();
    let place = slabs[ordinary].0;
    let mirror = Affine3A::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    slabs.push((place * mirror, look([1.0, 0.0, 0.0])));
    slabs.push((place, look([0.0, 0.0, 1.0])));
    let tied = stage.shoot(&group(&slabs), centre)?;
    assert_eq!(tied.draws, bare.draws + 3 * once);
    let submitted = stage.shoot(&one_by_one(&slabs), centre)?;
    assert!(tied.image == submitted.image);
    assert!(tied.image != flipped.image);
    Ok(())
}

#[test]
fn overflowing_shadow_diameter_does_not_consume_an_instance() {
    let mut scene = Scene::default();
    scene.ground_shadow(ModelId(1), Vec3::ZERO, f32::MAX, 1.);
    assert_eq!(scene.instance_count(), 0);
}

#[test]
fn outline_skips_instances_excluded_from_the_opaque_pass() {
    let material = tinted().with_screen_outline(2., [0.; 3]);
    let outline = material
        .passes
        .iter()
        .find(|pass| pass.phase == MaterialPhase::Outline)
        .unwrap();
    assert_eq!(outline.instance_filter, material.passes[0].instance_filter);
}

#[test]
fn outline_covers_each_distinct_opaque_filter_once() {
    let mut material = tinted();
    let mut second = material.passes[0].clone();
    material.passes.push(second.clone());
    second.instance_filter = Some(InstanceFilter::LessThan {
        row: 0,
        component: 3,
        threshold: 1,
    });
    material.passes.push(second);
    let filters = |module: MaterialModule| {
        module
            .with_screen_outline(2., [0.; 3])
            .passes
            .into_iter()
            .filter(|pass| pass.phase == MaterialPhase::Outline)
            .map(|pass| pass.instance_filter)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        filters(material.clone()),
        [
            material.passes[0].instance_filter,
            material.passes[2].instance_filter
        ]
    );
    material.passes[0].instance_filter = None;
    assert_eq!(filters(material), [None]);
}

#[test]
fn doorway_occlusion_matches_unculled_frames() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(GROUND, square(0.4));
    setup.register_model(SLAB, square(0.035));
    setup.set_material_module(SLAB, caster());
    let mut stage = Stage::new(&setup)?;
    let mut saved = 0;
    let (mut before, mut after) = (0., 0.);
    for step in -10..=10 {
        let mut scene = Scene::default();
        let mut walls = amper_assets::occlusion::Occluders::default();
        for x in [-0.52, 0.52] {
            let pos = Vec3::new(x, 0.5, 0.);
            scene.mesh(GROUND, Affine3A::from_translation(pos), &Look::default());
            walls.quad(Mat4::from_scale_rotation_translation(
                Vec3::splat(0.8),
                glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                pos,
            ));
        }
        let x = step as f32 * 0.05;
        scene.mesh(SLAB, at(x, 0.), &Look::default());
        let camera = Vec3::X * x * 0.5;
        let reference = stage.shoot(&scene, camera)?;
        scene.occluders = walls;
        let frame = stage.shoot(&scene, camera)?;
        assert!(frame.image == reference.image, "popping at {step}");
        assert!(frame.instance_bytes <= reference.instance_bytes);
        before += reference.prep_ms;
        after += frame.prep_ms;
        saved += reference.draws - frame.draws;
    }
    eprintln!(
        "21 doorway pairs, prep {before:.3} ms unculled, {after:.3} ms culled, saved {saved} draws"
    );
    assert!(saved >= 8);
    Ok(())
}

#[test]
fn conservative_depth_and_static_bake() {
    use amper_assets::occlusion::Occluders;
    use amper_render::occlusion::DepthBuffer;
    let mut depth = DepthBuffer::default();
    let mut mesh = Occluders::default();
    let mut model = square(0.5);
    model.meshes[0].skinned = true;
    let t =
        Mat4::from_translation(Vec3::Z * 0.4) * Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2);
    mesh.bake(&model, t);
    assert!(mesh.faces().is_empty());
    model.meshes[0].skinned = false;
    mesh.bake(&model, t);
    assert_eq!(mesh.faces().len(), 2);
    depth.rasterize(&mesh, Mat4::IDENTITY, Preset::High);
    assert!(depth.hidden(Vec3::new(0.25, 0., 0.7), 0.02));
    mesh.clear();
    mesh.cuboid(Mat4::from_translation(Vec3::Z * 0.5) * Mat4::from_scale(Vec3::splat(0.6)));
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        depth.rasterize(&mesh, Mat4::IDENTITY, preset);
        assert!(depth.hidden(Vec3::Z * 0.7, 0.03));
        for p in [
            Vec3::Z * 0.2,
            Vec3::NAN,
            Vec3::ZERO,
            Vec3::new(0.3, 0., 0.7),
            Vec3::Z,
        ] {
            assert!(!depth.hidden(p, 0.03));
        }
        let (w, h, data) = depth.debug_view();
        assert_eq!(data.len(), w * h);
        assert!(data.len() <= 160 * 90);
        assert!(data[w * (h / 2) + w / 2] > 0);
    }
    mesh.clear();
    depth.rasterize(&mesh, Mat4::IDENTITY, Preset::High);
    assert!(!depth.hidden(Vec3::Z * 0.7, 0.03));
}

#[test]
fn authored_proxy_tracks_runtime_visibility() {
    use amper_assets::occlusion::Occluders;
    let bytes=br#"{"room/wall":{"transform":{"translation":[1,2,3],"rotation":[0,0,0,1],"scale":[1,2,1]},"components":{"OccluderQuad":{"enabled":{"value":{"Bool":true}},"size":{"value":{"Vec3":[1,1,1]}},"offset":{"value":{"Vec3":[0,0.5,0]}}}}}}"#;
    let mesh = Occluders::from_scene_json(bytes, |_| true).unwrap();
    assert_eq!(mesh.faces()[0].vertices()[0], Vec3::new(0.5, 2., 3.));
    assert!(
        Occluders::from_scene_json(bytes, |_| false)
            .unwrap()
            .faces()
            .is_empty()
    );
}

#[test]
fn through_wall_pass_survives_occlusion() -> Result<(), Error> {
    for override_depth in [false, true] {
        let mut setup = setup();
        setup.register_model(SLAB, square(0.03));
        let mut material = tinted();
        if override_depth {
            material.source = r#"
            struct DepthResult {
                @location(0) color: vec4<f32>,
                @builtin(frag_depth) depth: f32,
            }
            @fragment fn tint(v: Fragment) -> DepthResult {
                return DepthResult(vec4(v.payload_a.rgb, 1.0), 0.01);
            }
        "#
            .into();
        } else {
            material.passes[0].depth_compare = CompareFunction::Always;
        }
        setup.set_material_module(SLAB, material);
        let mut stage = Stage::new(&setup)?;
        let mut scene = Scene::default();
        scene.mesh(SLAB, at(0., 0.), &Look::default());
        let reference = stage.shoot(&scene, Vec3::ZERO)?;
        scene
            .occluders
            .cuboid(Mat4::from_scale_rotation_translation(
                Vec3::new(1., 0.1, 1.),
                glam::Quat::IDENTITY,
                Vec3::Y * 0.6,
            ));
        let frame = stage.shoot(&scene, Vec3::ZERO)?;
        assert_eq!(frame.draws, reference.draws);
        assert!(reference.draws > 0 && frame.image == reference.image);
    }
    Ok(())
}

#[test]
fn dense_room_occlusion_cost() -> Result<(), Error> {
    let mut setup = setup();
    setup.register_model(GROUND, square(0.76));
    setup.register_model(SLAB, square(0.012));
    setup.set_material_module(SLAB, tinted());
    let mut stage = Stage::new(&setup)?;
    for count in [4096, 20_000] {
        let mut scene = Scene::default();
        scene.mesh(
            GROUND,
            Affine3A::from_translation(Vec3::Y * 0.6),
            &Look::default(),
        );
        for i in 0..count {
            scene.mesh(
                SLAB,
                at(
                    (i % 64) as f32 * 0.02 - 0.63,
                    (i / 64 % 64) as f32 * 0.02 - 0.63,
                ),
                &Look::default(),
            );
        }
        let mut times = [Vec::new(), Vec::new()];
        let mut bytes = [0; 2];
        for _ in 0..5 {
            scene.occluders.clear();
            let reference = stage.shoot(&scene, Vec3::ZERO)?;
            scene.occluders.quad(Mat4::from_scale_rotation_translation(
                Vec3::splat(1.52),
                glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
                Vec3::Y * 0.6,
            ));
            let frame = stage.shoot(&scene, Vec3::ZERO)?;
            assert!(reference.image == frame.image);
            assert!(frame.jobs < reference.jobs);
            bytes = [reference.instance_bytes, frame.instance_bytes];
            times[0].push(reference.prep_ms);
            times[1].push(frame.prep_ms);
        }
        let median = times.map(|mut values| {
            values.sort_by(f64::total_cmp);
            values[2]
        });
        eprintln!(
            "{count} props median preparation ms {median:?}, instance bytes {bytes:?} [unculled, culled]"
        );
        assert!(bytes[1] < bytes[0]);
    }
    Ok(())
}

#[test]
fn bake_filters_materials_lods_and_placements() {
    use amper_assets::{AlphaMode, Material};
    let mut model = square(0.4);
    model.meshes[0].primitives[0].material = Some(0);
    model.materials.push(Material::default());
    let desc = world([
        (at(0., 0.), Look::default()),
        (
            at(1., 0.),
            Look {
                opacity: 0.5,
                ..Look::default()
            },
        ),
    ]);
    let bake = |model: &Model| desc.bake_occluders(|i, _| (i > 0).then_some(model));
    assert_eq!(bake(&model).faces().len(), 2);
    for alpha in [AlphaMode::Mask(0.5), AlphaMode::Blend] {
        model.materials[0].alpha = alpha;
        assert!(bake(&model).faces().is_empty());
    }
    model.materials[0].alpha = AlphaMode::Opaque;
    model.meshes[0].lod = 1;
    assert!(bake(&model).faces().is_empty());
}

#[test]
fn perspective_doorway_never_rejects_a_visible_sample() {
    use amper_render::occlusion::DepthBuffer;
    let mut walls = amper_assets::occlusion::Occluders::default();
    for x in [-1.1, 1.1] {
        walls.quad(
            Mat4::from_translation(Vec3::new(x, 0., -2.)) * Mat4::from_scale(Vec3::splat(2.)),
        );
    }
    let mut depth = DepthBuffer::default();
    let camera = rh::proj::directx::perspective(0.8, 1., 0.02, 5000.);
    depth.rasterize(&walls, camera, Preset::High);
    assert!(depth.hidden(Vec3::new(1., 0., -4.), 0.3));
    assert!(!depth.hidden(Vec3::new(1., 0., -4.), 0.95));
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        let mut hidden = 0;
        for i in -50..=50 {
            let eye = i as f32 * 0.02;
            let clip = rh::proj::directx::perspective(1., 1., 0.1, 50.)
                * Mat4::from_translation(Vec3::X * -eye);
            depth.rasterize(&walls, clip, preset);
            // At z=-2 the ray to the centre is halfway from the eye to the prop.
            if depth.hidden(Vec3::Z * -4., 0.05) {
                assert!(eye.abs() * 0.5 > 0.1);
                hidden += 1;
            }
            assert!(!depth.hidden(Vec3::new(eye, 0., -0.1), 0.1));
        }
        assert!(hidden > 20);
    }
}

#[test]
fn lod_debug_draws_different_index_ranges_for_two_instances() -> Result<(), Error> {
    let mut setup = setup();
    let mut slab = square(0.24);
    // Stock materials cull the underside. Face the camera above the square.
    slab.meshes[0].primitives[0].indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
    slab.lods.insert(
        (0, 0),
        vec![amper_assets::MeshLod {
            error: 0.008,
            indices: vec![0, 2, 1],
        }],
    );
    setup.register_model(SLAB, slab);
    let mut scene = Scene::default();
    scene.set_debug_view(amper_render::DebugView::Lod);
    let meshes = [(-0.36, 1.), (0.36, 0.5)].map(|(x, scale)| {
        (
            SLAB,
            Affine3A::from_scale_rotation_translation(
                Vec3::splat(scale),
                glam::Quat::IDENTITY,
                Vec3::X * x,
            ),
            Look::default(),
        )
    });
    for (id, xf, look) in &meshes {
        scene.mesh(*id, *xf, look);
    }
    let mut cached = scene_of(setup.build_static_world(&StaticWorldDesc {
        meshes: meshes.to_vec(),
    }));
    cached.set_debug_view(amper_render::DebugView::Lod);
    let mut stage = Stage::new(&setup)?;
    let frame = stage.shoot(&scene, Vec3::ZERO)?;
    assert!(stage.shoot(&cached, Vec3::ZERO)?.image == frame.image);
    cached.set_debug_view(amper_render::DebugView::Off);
    let warm = stage.shoot(&cached, Vec3::ZERO)?;
    assert_eq!(warm.instance_bytes, 0);
    assert_eq!(warm.static_resolved, 0);
    let prep = stage
        .renderer
        .frame_stats()
        .cpu_ms(amper_render::pipeline_stats::FrameStage::Prep);
    assert!(prep.is_finite());
    if let Ok(path) = std::env::var("AMPER_LOD_CAPTURE") {
        eprintln!(
            "Warm static LOD prep {prep:.4} ms, {} instance bytes uploaded",
            warm.instance_bytes
        );
        let mut png = png::Encoder::new(std::fs::File::create(path)?, SIDE, SIDE);
        png.set_color(png::ColorType::Rgba);
        png.write_header()?.write_image_data(&frame.image)?;
    }
    let pixels = || frame.image.as_chunks::<4>().0.iter();
    let green = pixels()
        .filter(|p| p[1] > p[2] && p[1] > p[0] && p[1] > 150)
        .count();
    let blue = pixels()
        .filter(|p| p[2] > p[1] && p[2] > p[0] && p[2] > 200)
        .count();
    assert!(
        green > 5000 && (620..850).contains(&blue),
        "{green} green and {blue} blue"
    );
    Ok(())
}

/// Between the two thresholds a draw keeps the level it had, so that level must be its own.
#[test]
fn a_still_object_keeps_its_detail_when_another_joins_or_leaves() -> Result<(), Error> {
    let mut setup = setup();
    let mut slab = square(0.24);
    slab.meshes[0].primitives[0].indices = Indices::U16(vec![0, 2, 1, 0, 3, 2]);
    // The coarse level draws half of the square.
    let error = 0.008;
    slab.lods.insert(
        (0, 0),
        vec![amper_assets::MeshLod {
            error,
            indices: vec![0, 2, 1],
        }],
    );
    setup.register_model(SLAB, slab);
    // The view gives 160 pixels per unit, so this scale puts the coarse error at `pixels`.
    let scale = |pixels: f32| pixels / (160. * error);
    let (far, still) = ((0.36, scale(0.7)), (0.36, scale(0.9)));
    let another = (-0.36, scale(1.2));
    let scene = |slabs: &[(f32, f32)]| {
        let mut scene = Scene::default();
        scene.set_debug_view(amper_render::DebugView::Lod);
        for &(x, scale) in slabs {
            scene.mesh(
                SLAB,
                Affine3A::from_scale_rotation_translation(
                    Vec3::splat(scale),
                    glam::Quat::IDENTITY,
                    Vec3::X * x,
                ),
                &Look::default(),
            );
        }
        scene
    };
    // The debug view paints the coarse level blue and the full one green.
    let coarse = |frame: &Frame| {
        frame
            .image
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[2] > p[1] && p[2] > p[0] && p[2] > 200)
            .count()
    };
    // The same named draw crosses into the band while reversing its winding.
    let mut stage = Stage::new(&setup)?;
    for (pixels, sign) in [(0.7, 1.), (0.9, -1.)] {
        let mut scene = Scene::default();
        scene.set_debug_view(amper_render::DebugView::Lod);
        let xf = Affine3A::from_scale(Vec3::new(sign, 1., 1.) * scale(pixels));
        scene.with_motion_id(7, |s| s.mesh(SLAB, xf, &Look::default()));
        let blue = coarse(&stage.shoot(&scene, Vec3::ZERO)?);
        assert!(
            blue > 500,
            "X sign {sign} at {pixels} pixels: {blue} coarse pixels"
        );
    }
    for (name, frames) in [
        ("joins", [&[far][..], &[still][..], &[another, still][..]]),
        (
            "leaves",
            [&[another, far][..], &[another, still][..], &[still][..]],
        ),
    ] {
        let mut stage = Stage::new(&setup)?;
        let mut last = [0; 3];
        for (count, slabs) in last.iter_mut().zip(frames) {
            *count = coarse(&stage.shoot(&scene(slabs), Vec3::ZERO)?);
        }
        assert!(last[1] > 1000, "the object starts coarse: {last:?}");
        assert_eq!(
            last[2], last[1],
            "a still object changes its detail when another {name}"
        );
    }
    Ok(())
}

#[test]
fn imported_grid_keeps_its_border_across_zoom_levels() -> Result<(), Error> {
    // Undulating height field with a square silhouette from overhead.
    let wave = [1., 0.7, 0., -0.7, -1., -0.7, 0., 0.7];
    let mut bytes = Vec::new();
    for j in 0..=16 {
        for i in 0..=16 {
            let x = i as f32 / 16. - 0.5;
            let z = j as f32 / 16. - 0.5;
            bytes.extend_from_slice(bytemuck::bytes_of(&[x, 0.1 * wave[i % 8] * wave[j % 8], z]));
        }
    }
    let offset = bytes.len();
    for j in 0..16u16 {
        for i in 0..16 {
            let a = j * 17 + i;
            bytes.extend_from_slice(bytemuck::bytes_of(&[
                a,
                a + 17,
                a + 1,
                a + 1,
                a + 17,
                a + 18,
            ]));
        }
    }
    let gltf = serde_json::json!({
        "asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],
        "buffers":[{"uri":"waves.bin","byteLength":bytes.len()}],
        "bufferViews":[{"buffer":0,"byteLength":offset},{"buffer":0,"byteOffset":offset,"byteLength":bytes.len()-offset}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":289,"type":"VEC3","min":[-0.5,-0.1,-0.5],"max":[0.5,0.1,0.5]},
        {"bufferView":1,"componentType":5123,"count":1536,"type":"SCALAR"}]
    });
    let model = amper_assets::import(gltf.to_string().as_bytes(), None, |_| Ok(bytes.clone()))?;
    let error = model.lods[&(0, 0)][0].error;
    let mut setup = setup();
    setup.register_model(SLAB, model);
    let mut stage = Stage::new(&setup)?;
    // A fixed orthographic view gives 160 pixels per unit. Cross the
    // coarsening and refining thresholds, hovering in the band in between.
    for (pixels, full) in [
        (1.05, true),
        (0.9, true),
        (0.75, false),
        (0.9, false),
        (1.05, true),
    ] {
        let scale = pixels / (160. * error);
        let mut scene = Scene::default();
        scene.set_debug_view(amper_render::DebugView::Lod);
        scene.mesh(
            SLAB,
            Affine3A::from_scale(Vec3::splat(scale)),
            &Look::default(),
        );
        let frame = stage.shoot(&scene, Vec3::ZERO)?;
        let center = &frame.image[((SIDE + 1) * SIDE * 2) as usize..];
        assert_eq!(center[1] > center[0] && center[1] > center[2], full);
        let filled = frame
            .image
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[..3] != [0, 0, 0])
            .count() as f32;
        let side = ((160. * scale + 0.5) as u32).min(SIDE) as f32;
        assert!(
            (filled.sqrt() - side).abs() < 2.,
            "{filled} pixels, expected a side of {side}"
        );
    }
    Ok(())
}

#[test]
fn occlusion_modes_apply_to_world_and_submitted_meshes() -> Result<(), Error> {
    use amper_render::OcclusionMode;
    let mut setup = setup();
    setup.register_model(SLAB, square(0.012));
    setup.set_material_module(SLAB, tinted());
    let world = setup.build_static_world(&world([(at(0., 0.), Look::default())]));
    let mut stage = Stage::new(&setup)?;
    for baked in [false, true] {
        let mut scene = Scene::default();
        if baked {
            scene.set_world(world);
            scene.set_world_occlusion(0, OcclusionMode::OccluderOnly);
        } else {
            scene.mesh(SLAB, at(0., 0.), &Look::default());
        }
        scene.occluders.quad(Mat4::from_scale_rotation_translation(
            Vec3::splat(1.52),
            glam::Quat::from_rotation_x(std::f32::consts::FRAC_PI_2),
            Vec3::Y * 0.6,
        ));
        let hidden = stage.shoot(&scene, Vec3::ZERO)?.jobs;
        for mode in [OcclusionMode::Ignore, OcclusionMode::OccluderOnly] {
            if baked {
                scene.set_world_occlusion(1, mode)
            } else {
                scene.set_last_occlusion(mode)
            }
            let jobs = stage.shoot(&scene, Vec3::ZERO)?.jobs;
            if mode == OcclusionMode::Ignore {
                assert!(jobs > hidden)
            } else {
                assert_eq!(jobs, 0)
            }
        }
    }
    Ok(())
}

#[test]
fn regression_sheared_edges() -> Result<(), Error> {
    let stretch = Affine3A::from_scale(Vec3::new(2., 1., 1.))
        * Affine3A::from_rotation_y(std::f32::consts::FRAC_PI_4);
    let [culled, all, _] = culled_and_not(
        tinted(),
        (0..4).map(|i| {
            (
                Affine3A::from_rotation_y(i as f32 * std::f32::consts::FRAC_PI_2)
                    * at(VIEW + 0.24, 0.)
                    * stretch,
                look([0., 1., 0.]),
            )
        }),
    )?;
    assert!(all.image.as_chunks::<4>().0.iter().any(|p| p[1] > p[0]));
    assert!(culled.image == all.image);
    Ok(())
}

#[test]
fn regression_graph_mask_shadow() -> Result<(), Error> {
    use amper_render::shader_graph::{Graph, Node, Op};
    let graph = Graph {
        version: 1,
        nodes: [(1, Node::new(Op::Pbr, [0; 2]))].into(),
    };
    let mut scene = Scene::default();
    scene.mesh(GROUND, Affine3A::IDENTITY, &Look::default());
    scene.mesh(SLAB, at(-2., 0.), &Look::default());
    for alpha in [0., 1.] {
        let mut model = square(0.3);
        // See the masked face from the front and the solid face from the back.
        if alpha == 0. {
            model.meshes[0].primitives[0].indices = Indices::U16(vec![2, 1, 0, 3, 2, 0]);
        }
        model.meshes[0].primitives[0].material = Some(0);
        model.materials.push(amper_assets::Material {
            alpha: amper_assets::AlphaMode::Mask(0.5),
            double_sided: true,
            base_color: [1., 1., 1., alpha],
            ..Default::default()
        });
        let mut setup = setup();
        setup.register_model(SLAB, model);
        setup.set_material_module(SLAB, graph.material()?);
        let frame = Stage::new(&setup)?.shoot(&scene, Vec3::ZERO)?;
        let light = frame.brightness(0., 0.15);
        assert!(
            if alpha == 0. {
                light > 240.
            } else {
                light < 150.
            },
            "alpha {alpha} light {light}"
        );
    }
    Ok(())
}

#[test]
fn regression_sheared_joint() -> Result<(), Error> {
    let mut setup = setup();
    // Two small patches keep the combined bind bound close to the diagonal.
    let mut model = square(0.01);
    let mesh = &mut model.meshes[0];
    mesh.primitives.push(mesh.primitives[0].clone());
    for (primitive, d) in mesh.primitives.iter_mut().zip([-0.1, 0.1]) {
        let offset = Vec3::new(d, 0., d);
        primitive.bounds.min += offset;
        primitive.bounds.max += offset;
        for v in &mut primitive.vertices {
            v.position = (Vec3::from_array(v.position) + offset).to_array();
        }
    }
    model.meshes[0].skinned = true;
    setup.register_model(SLAB, model);
    let rig = amper_client_core::RigId(1);
    let mut palettes = PaletteArena::new(1, 1);
    palettes.begin_frame();
    palettes.rig_mut(rig).unwrap()[0] = Mat4::from_scale(Vec3::new(2., 1., 1.))
        * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_4);
    let mut scene = Scene::default();
    let color = look([0., 1., 0.]);
    scene.skinned_at(
        SLAB,
        amper_render::Lod::Lod0,
        rig,
        at(VIEW + 0.27, 0.),
        &color,
        color.payload(),
    );
    setup.set_material_module(SLAB, unculled(&tinted()));
    let all = Stage::new(&setup)?.shoot_pose(&scene, Vec3::ZERO, &palettes)?;
    setup.set_material_module(SLAB, tinted());
    let culled = Stage::new(&setup)?.shoot_pose(&scene, Vec3::ZERO, &palettes)?;
    assert!(all.image.as_chunks::<4>().0.iter().any(|p| p[1] > p[0]));
    assert!(culled.image == all.image);
    Ok(())
}
