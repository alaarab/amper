#![cfg(target_os = "linux")]

use amper_assets::{Assets, Bounds, Indices, Mesh, Model, Primitive, Vertex};
use amper_client_core::{Error, PaletteArena};
use amper_render::{
    GpuCx, Look, MaterialModule, MaterialPass, MaterialPhase, ModelId, Preset, RenderSetup,
    Renderer, Scene, TargetFrame, TargetView, Warmup, pipeline_stats::PipelineCollector, wgpu::*,
};
use glam::{Affine3A, Mat4, Vec3, camera::rh};
use pollster::block_on;

const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;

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

fn plane() -> Model {
    let vertices = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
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
            name: "preview plane".into(),
            lod: 0,
            transform: Mat4::IDENTITY,
            skinned: false,
            primitives: vec![Primitive {
                material: None,
                bounds: Bounds {
                    min: Vec3::new(-1.0, 0.0, -1.0),
                    max: Vec3::new(1.0, 0.0, 1.0),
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

fn unit_module() -> MaterialModule {
    MaterialModule {
        label: "preview unit".into(),
        source: r#"
            @fragment fn unit(v: Fragment) -> @location(0) vec4<f32> {
                return vec4(v.normal * 0.5 + 0.5, 1.0);
            }
        "#
        .into(),
        passes: vec![MaterialPass::new(
            MaterialPhase::Opaque,
            "mesh_vertex",
            Some("unit"),
        )],
        textures: vec![],
    }
}

/// Material and post pipelines the first preview-target encode creates.
fn first_preview_pipelines(prewarm: bool) -> Result<[usize; 2], Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (unit, prop) = (ModelId(0xff40), ModelId(0xff41));
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.register_model(unit, plane());
    setup.set_material_module(unit, unit_module());
    // The prop keeps the built-in material.
    setup.register_model(prop, plane());
    if prewarm {
        setup.prewarm(&[]);
    }
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut scene = Scene::default();
    scene.mesh(unit, Affine3A::IDENTITY, &Look::default());
    scene.mesh(prop, Affine3A::from_translation(Vec3::X), &Look::default());

    let before = renderer.pipeline_counts();
    let mut target = renderer.create_target(&gpu, [96, 128])?;
    let eye = Vec3::new(0.0, 5.0, 0.0);
    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let draws = renderer.encode_target(
        &gpu,
        &mut encoder,
        &mut target,
        &TargetFrame {
            view: TargetView {
                view: rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z),
                projection: rh::proj::directx::orthographic(-2.0, 2.0, -2.0, 2.0, 4.0, 6.0),
                eye,
                clear: Color::TRANSPARENT,
                lighting: None,
            },
            time: Default::default(),
            scene: &scene,
            palettes: &PaletteArena::new(0, 0),
        },
        &Assets::default(),
    )?;
    queue.submit([encoder.finish()]);
    assert_eq!(draws, 3, "both models and the target post should draw");
    let after = renderer.pipeline_counts();
    Ok([after.materials - before.materials, after.post - before.post])
}

#[test]
fn warm_renderer_compiles_nothing_for_the_first_preview_target() -> Result<(), Error> {
    // Shader validation already built the unit target variant. The cold preview
    // reuses it and builds only the stock prop variant and target post.
    let [materials, post] = first_preview_pipelines(false)?;
    assert_eq!(
        [materials, post],
        [1, 1],
        "cold first preview: material and post pipelines"
    );
    assert_eq!(
        first_preview_pipelines(true)?,
        [0, 0],
        "a warmed renderer still compiled pipelines at the first preview"
    );
    Ok(())
}

/// Material pipelines a prewarmed renderer had after its constructor, the pipelines it has
/// once its warm-up is complete, and how many `prepare_step` steps of one program that took.
fn warmed_pipelines(
    preset: Preset,
    warmup: Warmup,
    material: MaterialModule,
) -> Result<(usize, amper_render::pipeline_stats::PipelineCounts, usize), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (unit, prop) = (ModelId(0xff40), ModelId(0xff41));
    let mut setup = RenderSetup::default();
    setup.preset = preset;
    setup.register_model(unit, plane());
    setup.set_material_module(unit, material);
    setup.register_model(prop, plane());
    setup.prewarm(&[]);
    let collector = PipelineCollector::default();
    let mut renderer =
        Renderer::new_with_warmup(&gpu, FORMAT, preset, &setup, None, collector, warmup)?;
    let constructed = renderer.pipeline_counts().materials;
    // The browser's order: create every program's pipelines in steps, then draw them all once.
    let mut batches = 0;
    while let Some(step) = renderer.prepare_step(&gpu, 1) {
        batches += 1;
        if step.done == step.total {
            break;
        }
    }
    assert!(renderer.warm_step(&gpu, usize::MAX)?.is_none());
    assert!(
        renderer.pipeline_warmup().is_some(),
        "warm-up did not finish"
    );
    Ok((constructed, renderer.pipeline_counts(), batches))
}

#[test]
fn batched_warmup_creates_the_same_pipelines_as_the_eager_one() -> Result<(), Error> {
    // Batched validation keeps debug WGSL out of the initial module error scope
    // so a bad hook is diagnosed on the debug shader during variant preparation.
    // Eager validation shares the unit shader with its opaque debug passes.
    // The stock prop uses the same modules in both orders.
    let material = unit_module();
    let separate_debug_modules = material
        .passes
        .iter()
        .filter(|pass| pass.phase == MaterialPhase::Opaque && pass.fragment.is_some())
        .count();
    for preset in [Preset::Medium, Preset::High] {
        let (_, mut eager, eager_batches) =
            warmed_pipelines(preset, Warmup::Now, material.clone())?;
        let (constructed, batched, batches) =
            warmed_pipelines(preset, Warmup::Batched, material.clone())?;
        assert_eq!(
            eager_batches, 0,
            "{preset:?}: the eager renderer warms in its constructor"
        );
        assert_eq!(
            constructed, 0,
            "{preset:?}: the batched constructor created material pipelines"
        );
        assert!(
            batches > 1,
            "{preset:?}: one program per batch took {batches} batches"
        );
        eager.shader_modules += separate_debug_modules;
        assert_eq!(
            batched, eager,
            "{preset:?}: batched and eager pipeline sets differ"
        );
    }
    Ok(())
}

#[test]
fn warm_up_progress_counts_every_program_once() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let unit = ModelId(0xff40);
    let mut setup = RenderSetup::default();
    setup.preset = Preset::Medium;
    setup.register_model(unit, plane());
    setup.set_material_module(unit, unit_module());
    setup.prewarm(&[]);
    let batched = || {
        let collector = PipelineCollector::default();
        Renderer::new_with_warmup(
            &gpu,
            FORMAT,
            Preset::Medium,
            &setup,
            None,
            collector,
            Warmup::Batched,
        )
    };

    let mut whole = batched()?;
    let total = whole.warmup_waiting();
    assert!(total > 1);
    let step = whole.prepare_step(&gpu, usize::MAX).expect("a warm-up");
    assert_eq!((step.done, step.total), (total, total));
    assert_eq!(whole.warmup_waiting(), total, "nothing is drawn yet");

    let mut stepped = batched()?;
    let mut done = 0;
    while done < total {
        let step = stepped.prepare_step(&gpu, 3).expect("a warm-up");
        assert_eq!((step.done, step.total), ((done + 3).min(total), total));
        done = step.done;
    }
    assert_eq!(stepped.pipeline_counts(), whole.pipeline_counts());

    let mut waiting = total;
    while stepped.submit_warm_step(&gpu, 4)? {
        waiting = waiting.saturating_sub(4);
        assert_eq!(stepped.warmup_waiting(), waiting);
        device.poll(PollType::wait_indefinitely())?;
    }
    assert_eq!(waiting, 0);
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn native_renderer_stays_send_and_sync() {
    fn shared<T: Send + Sync>() {}
    shared::<amper_render::Renderer>();
}

#[test]
fn stylised_warmup_binds_the_full_material_on_every_preset() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    for preset in [Preset::High, Preset::Medium, Preset::Mobile] {
        for (warmup, ink_pixels) in [(Warmup::Now, 0.), (Warmup::Batched, 2.)] {
            let mut setup = RenderSetup::default();
            let mut assets = Assets::default();
            let id = assets.reserve_terrain()?;
            setup.set_stylised(
                id,
                amper_render::Stylised {
                    ink_pixels,
                    ..Default::default()
                },
            );
            setup.prewarm(&[]);
            let mut renderer = Renderer::new_with_warmup(
                &gpu,
                FORMAT,
                preset,
                &setup,
                None,
                PipelineCollector::default(),
                warmup,
            )?;
            while renderer.warm_step(&gpu, 3)?.is_some() {}
            assert!(
                renderer
                    .pipeline_warmup()
                    .is_some_and(|(draws, _)| draws > 0)
            );
            // The second publication warms the replacement while the first is still resident.
            for revision in 1..=2 {
                assets.publish_terrain(id, plane());
                renderer.asset_event(&gpu, amper_assets::AssetEvent::Ready { id, revision })?;
                assert!(renderer.prepare_model(&gpu, &assets, id)?);
            }
        }
    }
    Ok(())
}

#[test]
fn a_rejected_material_reports_its_label_once() -> Result<(), Error> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Errors(AtomicUsize);
    const LABEL: &str = "broken preview fabric";
    impl log::Log for Errors {
        fn enabled(&self, meta: &log::Metadata<'_>) -> bool {
            meta.level() == log::Level::Error
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) && record.args().to_string().contains(LABEL) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        fn flush(&self) {}
    }

    static ERRORS: Errors = Errors(AtomicUsize::new(0));
    log::set_logger(&ERRORS).unwrap();
    log::set_max_level(log::LevelFilter::Error);
    let mut material = unit_module();
    material.label = LABEL.into();
    material.source = "invalid WGSL".into();
    // A graph builds several programs from the same source.
    material.passes[0].debug_terms = Some("graph_debug_terms");
    for warmup in [Warmup::Now, Warmup::Batched] {
        warmed_pipelines(Preset::Medium, warmup, material.clone())?;
        assert_eq!(ERRORS.0.swap(0, Ordering::Relaxed), 1);
    }
    Ok(())
}

#[test]
fn standalone_preview_recovers_a_rejected_variant() -> Result<(), Error> {
    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let (unit, prop) = (ModelId(0xff40), ModelId(0xff41));
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.register_model(unit, plane());
    setup.pipelines_on_demand(true);
    let mut module = unit_module();
    module.passes[0] = MaterialPass::new(
        MaterialPhase::Opaque,
        "mesh_vertex",
        Some("missing_fragment"),
    );
    setup.set_material_module(unit, module);
    // The prop keeps the built-in material.
    setup.register_model(prop, plane());
    let mut renderer = Renderer::new(&gpu, FORMAT, Preset::High, &setup)?;
    let mut scene = Scene::default();
    scene.mesh(unit, Affine3A::IDENTITY, &Look::default());
    scene.mesh(prop, Affine3A::from_translation(Vec3::X), &Look::default());

    let mut target = renderer.create_target(&gpu, [96, 128])?;
    let eye = Vec3::new(0.0, 5.0, 0.0);
    let mut draws = 0;
    for _ in 0..4 {
        let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
        draws = renderer.encode_target(
            &gpu,
            &mut encoder,
            &mut target,
            &TargetFrame {
                view: TargetView {
                    view: rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Z),
                    projection: rh::proj::directx::orthographic(-2.0, 2.0, -2.0, 2.0, 4.0, 6.0),
                    eye,
                    clear: Color::TRANSPARENT,
                    lighting: None,
                },
                time: Default::default(),
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
            },
            &Assets::default(),
        )?;
        queue.submit([encoder.finish()]);
    }
    assert_eq!(draws, 3, "both models and the target post should draw");
    Ok(())
}
