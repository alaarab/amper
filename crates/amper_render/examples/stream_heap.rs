//! Measures concurrent ZPAK loads through the main-view upload path.
//! Run with `--features amper_client_core/heap-scopes --example stream_heap -- bc pack.zpak ...`.
//! Use `rgba` to exercise the CPU fallback on the same Vulkan adapter.
//! Prefix a pack with `whole:` to load it as the browser loads an unstreamed pack: every mip
//! is decoded without a decode lease and held until the pack completes. Such a pack is then
//! dropped without an upload, so its numbers cover the load staging only.
//! The last lines give each scope's live bytes, its own peak, and what it held at the total peak.
#![allow(clippy::disallowed_methods)] // Load timing belongs to this measurement, outside rules execution.

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client_core::Error> {
    use amper_assets::{
        AssetEvent, Assets, ModelId, PackStep, STREAM_MIP_BYTES, STREAM_PACK_SOURCE_BYTES,
        StreamBudget, ZpakStream,
    };
    use amper_client_core::{
        PaletteArena,
        heap::{Scope, Scoped, snapshot},
    };
    use amper_render::{
        FrameGpu, GpuCx, Look, Preset, RenderSetup, Renderer, Scene, SceneOverlays, wgpu,
    };
    use std::{alloc::System, fs::File, io::Read, sync::Arc, time::Instant};

    #[global_allocator]
    static ALLOC: Scoped<System> = Scoped::new(System);

    let mut args = std::env::args().skip(1);
    let features = match args.next().as_deref() {
        Some("bc") => wgpu::Features::TEXTURE_COMPRESSION_BC,
        Some("rgba") => wgpu::Features::empty(),
        _ => return Err("expected bc or rgba followed by one or more ZPAKs".into()),
    };
    let mut streams = args
        .map(|path| {
            let (whole, path) = match path.strip_prefix("whole:") {
                Some(path) => (true, path),
                None => (false, path.as_str()),
            };
            let stream = Some(ZpakStream::default());
            Ok((File::open(path)?, stream, None, None, whole, None))
        })
        .collect::<Result<Vec<_>, amper_client_core::Error>>()?;
    let streamed = streams.iter().filter(|stream| !stream.4).count();
    if streams.is_empty() {
        return Err("expected one or more ZPAKs".into());
    }
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
    descriptor.backends = wgpu::Backends::VULKAN;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        required_features: features,
        required_limits:
            wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
        ..Default::default()
    }))?;
    let gpu = GpuCx::new(&device, &queue);
    let size = [128; 2];
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("stream heap measurement"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let start = Instant::now();
    let mut renderer = Renderer::new(&gpu, format, Preset::Medium, &RenderSetup::default())?;
    let assets = Assets::default();
    let palettes = PaletteArena::new(1, 1);
    let mut scene = Scene::with_capacity(streams.len());
    let mut ready = false;
    let mut uploaded = 0;
    let mut frame = 0;
    let source_budget = StreamBudget::new(STREAM_PACK_SOURCE_BYTES);
    let decode_budget = StreamBudget::new(STREAM_MIP_BYTES);
    let report = |label, frame| {
        let heap = snapshot();
        let stream = heap.scopes[Scope::TextureStream as usize].bytes;
        let assets = heap.scopes[Scope::Assets as usize].bytes;
        println!(
            "{label} frame={frame} ms={} stream_live={} stream_peak={} assets_live={} assets_peak={} total_live={} total_peak={}",
            start.elapsed().as_millis(),
            stream.live_bytes,
            stream.peak_bytes,
            assets.live_bytes,
            assets.peak_bytes,
            heap.total.live_bytes,
            heap.total.peak_bytes,
        );
    };
    loop {
        let mut done = true;
        for (i, (file, stream, geometry, source_lease, whole, mip_lease)) in
            streams.iter_mut().enumerate()
        {
            let Some(pack) = stream else { continue };
            done = false;
            let id = ModelId(u32::try_from(i)?);
            let revision = 1;
            // Up to one transport chunk and one decode or publication per turn.
            let mut allowance = 64 * 1024;
            loop {
                if pack.source_capacity() == 0 {
                    drop(source_lease.take());
                }
                if pack.input_needed() > 0 {
                    if allowance == 0 {
                        break;
                    }
                    if source_lease.is_none() {
                        let Some(lease) = source_budget.try_reserve(pack.input_needed()) else {
                            break;
                        };
                        *source_lease = Some(lease);
                    }
                    let len = pack.input_needed().min(allowance);
                    pack.push_with(len, |out| {
                        file.read_exact(out)?;
                        Ok(())
                    })?;
                    allowance -= len;
                    if pack.input_needed() > 0 {
                        break;
                    }
                }
                if let Some(bytes) = pack.next_mip_bytes().filter(|_| !*whole) {
                    let Some(lease) = decode_budget.try_reserve(bytes) else {
                        break;
                    };
                    *mip_lease = Some(lease);
                }
                let event = match pack.advance()? {
                    PackStep::NeedBytes => {
                        drop(source_lease.take());
                        continue;
                    }
                    PackStep::Model if *whole => {
                        *geometry = Some(Arc::default());
                        break;
                    }
                    PackStep::Complete if *whole => {
                        if file.read(&mut [0])? != 0 {
                            return Err("trailing pack data".into());
                        }
                        stream.take().unwrap().finish()?;
                        break;
                    }
                    PackStep::Mip { .. } if *whole => break,
                    PackStep::Model => {
                        let model = Arc::new(pack.take_geometry().unwrap());
                        *geometry = Some(Arc::clone(&model));
                        scene.mesh(id, glam::Affine3A::IDENTITY, &Look::default());
                        AssetEvent::GeometryReady {
                            id,
                            revision,
                            model,
                        }
                    }
                    PackStep::Mip {
                        texture,
                        level,
                        layout,
                        ..
                    } => AssetEvent::MipReady {
                        id,
                        revision,
                        texture,
                        level,
                        layout,
                        mip: pack.take_mip().unwrap(),
                        lease: mip_lease.take(),
                    },
                    PackStep::Complete => {
                        if file.read(&mut [0])? != 0 {
                            return Err("trailing pack data".into());
                        }
                        let model = stream.take().unwrap().finish()?;
                        Arc::make_mut(geometry.as_mut().unwrap()).textures = model.textures;
                        AssetEvent::Ready { id, revision }
                    }
                    _ => break,
                };
                renderer.asset_event(&gpu, event)?;
                break;
            }
        }
        // Group producer turns into a nominal frame cadence, independent of host speed.
        if frame % 8 == 0 || done {
            let mut encoder = device.create_command_encoder(&Default::default());
            renderer.encode(
                &gpu,
                &mut encoder,
                &target,
                &FrameGpu {
                    time: Default::default(),
                    size,
                    scene: &scene,
                    palettes: &palettes,
                    view_projection: glam::Mat4::IDENTITY,
                    view: None,
                    eye: None,
                    render_scale: 1.0,
                },
                &assets,
                SceneOverlays::default(),
            )?;
            let submission = queue.submit([encoder.finish()]);
            uploaded += renderer.take_uploads().count();
            device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })?;
            if frame == 0 {
                report("first-frame", frame);
            }
            if !ready && streams.iter().all(|stream| stream.2.is_some()) {
                report("ready", frame);
                ready = true;
            }
            if done && renderer.deferred_stream_events() == 0 {
                assert_eq!(
                    uploaded, streamed,
                    "all streamed models must finish uploading"
                );
                report("complete", frame);
                let heap = snapshot();
                println!(
                    "total peak {} B, composition recorded at {} B",
                    heap.total.peak_bytes, heap.at_total_peak_bytes
                );
                println!(
                    "{:<16}{:>14}{:>14}{:>16}",
                    "scope", "live", "peak", "at total peak"
                );
                for row in heap.scopes.iter() {
                    println!(
                        "{:<16}{:>14}{:>14}{:>16}",
                        row.scope,
                        row.bytes.live_bytes,
                        row.bytes.peak_bytes,
                        row.at_total_peak_bytes
                    );
                }
                break;
            }
        }
        frame += 1;
    }
    Ok(())
}

#[cfg(target_arch = "wasm32")]
fn main() {}
