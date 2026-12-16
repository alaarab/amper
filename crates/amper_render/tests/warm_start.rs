//! cargo test --release --locked -p amper_render --test warm_start -- --ignored --nocapture
use amper_client_core::Error;
use amper_render::{
    GpuCx, ModelId, Preset, RenderSetup, Renderer, Warmup,
    pipeline_stats::{PipelineCollector, pipeline_threads},
    primitives,
    wgpu::*,
};
use pollster::block_on;
use web_time::Instant;

/// Measures a same-device rebuild on Metal or the selected backend. Both
/// builds use cache: None, so this excludes loading a pipeline cache file.
#[test]
#[ignore = "builds two High renderers on a headless GPU"]
fn warm_start() -> Result<(), Error> {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default()))?;
    let (device, queue) = block_on(adapter.request_device(&DeviceDescriptor::default()))?;
    let gpu = GpuCx::new(&device, &queue);
    println!(
        "{:?} workers={}",
        adapter.get_info(),
        pipeline_threads(&device)
    );
    let mut setup = RenderSetup::default();
    setup.preset = Preset::High;
    setup.post.bloom = Some(Default::default());
    setup.post.ssao = Some(Default::default());
    // Stock programs cover opaque, masked and blended, each one- and two-sided.
    for i in 0..18 {
        let id = ModelId(i);
        let mut model = primitives::plane();
        model.meshes[0].skinned = i % 2 == 0;
        let flash = [i as f32 / 20., 0.5, 1.];
        let material = match i % 3 {
            0 => primitives::lit_material_shadowed(flash),
            1 => primitives::unlit_material(flash),
            _ => primitives::lit_material(flash),
        };
        setup.register_model(id, model);
        setup.set_material_module(id, material);
    }
    for build in 1..=2 {
        let collector = PipelineCollector::default();
        #[allow(
            clippy::disallowed_methods,
            reason = "measure renderer startup in the ignored benchmark"
        )]
        let start = Instant::now(); // wall-clock: real time
        let renderer = Renderer::new_with_warmup(
            &gpu,
            TextureFormat::Rgba8Unorm,
            Preset::High,
            &setup,
            None,
            collector.clone(),
            Warmup::Now,
        )?;
        let wall = start.elapsed().as_secs_f64() * 1000.;
        let counts = collector.counts();
        assert_eq!(counts.total(), 96);
        assert_eq!(counts.materials, 88);
        assert_eq!(counts.post, 8);
        assert_eq!(counts.shader_modules, 27);
        let (wgsl, modules) = collector.shader_times_ms();
        println!(
            "build={build} {counts:?} wall_ms={wall:.3} wgsl_ms={wgsl:.3} modules_ms={modules:.3} pipelines_ms={:.3}",
            collector.startup_stats().creation_ms
        );
        // Outside the timed interval, while renderer resources are live.
        match device.generate_allocator_report() {
            Some(report) => println!(
                "reserved_bytes={} allocated_bytes={}",
                report.total_reserved_bytes, report.total_allocated_bytes
            ),
            None => println!("GPU allocator report unavailable"),
        }
        drop(renderer);
    }
    Ok(())
}
