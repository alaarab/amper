use super::*;
use amper_render::wgpu as w;

// Native wgpu adapter and device requests complete synchronously.
fn ready<T>(future: impl Future<Output = T>) -> T {
    use std::task::{Context, Poll, Waker};
    let Poll::Ready(value) = std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop()))
    else {
        panic!("pending native wgpu request");
    };
    value
}

fn record(ui: &Ui, gpu: &GpuCx<'_>) -> (w::CommandBuffer, w::Buffer) {
    let size = w::Extent3d {
        width: 128,
        height: 128,
        depth_or_array_layers: 1,
    };
    let target = gpu.device.create_texture(&w::TextureDescriptor {
        label: None,
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: w::TextureDimension::D2,
        format: w::TextureFormat::Rgba8Unorm,
        usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let buffer = gpu.device.create_buffer(&w::BufferDescriptor {
        label: None,
        size: 128 * 128 * 4,
        usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
            color_attachments: &[Some(w::RenderPassColorAttachment {
                view: &target.create_view(&Default::default()),
                depth_slice: None,
                resolve_target: None,
                ops: w::Operations {
                    load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                    store: w::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        ui.draw(PassId::Ui, &mut pass);
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        w::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: w::TexelCopyBufferLayout {
                bytes_per_row: Some(512),
                ..Default::default()
            },
        },
        size,
    );
    (encoder.finish(), buffer)
}

fn readback(ui: &Ui, gpu: &GpuCx<'_>) -> Vec<u8> {
    submit_readback(gpu, record(ui, gpu))
}

fn submit_readback(gpu: &GpuCx<'_>, (commands, buffer): (w::CommandBuffer, w::Buffer)) -> Vec<u8> {
    let submission = gpu.queue.submit([commands]);
    buffer
        .slice(..)
        .map_async(w::MapMode::Read, |result| result.unwrap());
    gpu.device
        .poll(w::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(30)),
        })
        .unwrap();
    buffer.slice(..).get_mapped_range().unwrap().to_vec()
}

fn compose_glyph(ui: &mut Ui) {
    ui.set_text_quality(amper_render::Preset::Mobile);
    ui.load_font(&crate::test_font("Inter-Regular.ttf"))
        .unwrap();
    let screen = ui
        .load_screen(&DataPath::from_bytes(
            "glyph.screen.json",
            &br#"{"screen":"glyph","layer":"hud","root":{"text":{
            "text":"A","style":{"font_size":32,"colour":[1,1,1],"size":[96,64]}
        }}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(screen);
    ui.compose([1920, 1080], Mat4::IDENTITY);
}

#[test]
fn atlas_texels_match_sources_at_every_height() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    compose_glyph(&mut ui);
    let glyph = &ui.paint.instances[0];
    let [left, top, right, bottom] = glyph.bounds();
    let coverage = glyph.glyph_pixels(&ui.text.atlas_pixels().collect::<Vec<_>>());
    assert_eq!([left.fract(), top.fract()], [0., 0.]);
    assert_eq!(right - left, coverage[0].len() as f32);
    assert_eq!(bottom - top, coverage.len() as f32);
    assert!(coverage.first().unwrap().iter().any(|&a| a > 0.));
    assert!(coverage.last().unwrap().iter().any(|&a| a > 0.));

    // Keep the composed glyph and draw four unscaled quads in a small crop.
    ui.viewport = [128, 128];
    let mut sources = Vec::new();
    for (i, name) in ["rows", "columns", "rows2", "columns2"]
        .into_iter()
        .enumerate()
    {
        let pixels: [[[u8; 4]; 8]; 8] = std::array::from_fn(|y| {
            std::array::from_fn(|x| {
                let stripe = if i % 2 == 0 { y } else { x };
                [16 + stripe as u8 * 30, 40 + i as u8 * 50, 128, 255]
            })
        });
        let rgba = bytemuck::bytes_of(&pixels);
        if i < 2 {
            ui.register_image(name, [8, 8], rgba).unwrap();
        } else {
            ui.images.register_second_page(name, rgba);
        }
        ui.images.draw(
            name,
            Rect::new(Vec2::new((16 * i) as f32, 96.), Vec2::splat(8.)),
            Default::default(),
            [1.; 4],
            &mut ui.paint,
        );
        sources.push(pixels);
    }
    ui.ui_range = 0..ui.paint.instances.len() as u32;
    for height in [128, 256, 512, 1024, 2048] {
        if height > 128 {
            // Leave all probes clean. Only the filler is newly registered.
            ui.register_image(
                &format!("fill{height}"),
                [1, height - 2],
                &vec![0; (height as usize - 2) * 4],
            )
            .unwrap();
            ui.text.grow_coverage_page(height);
        }
        ui.upload(&gpu);
        let renderer = ui.renderer.as_ref().unwrap();
        renderer.assert_atlas_heights(height);
        assert_eq!(
            renderer.replaced_atlases(),
            if height == 128 { 0 } else { 2 }
        );
        let frame = readback(&ui, &gpu);
        ui.frame_submitted();
        assert_eq!(ui.renderer.as_ref().unwrap().replaced_atlases(), 0);
        let pixels = frame.as_chunks::<4>().0;
        for (i, source) in sources.iter().enumerate() {
            for (y, row) in source.iter().enumerate() {
                let start = (96 + y) * 128 + 16 * i;
                assert_eq!(
                    &pixels[start..start + 8],
                    row,
                    "height {height}, image {i}, row {y}"
                );
            }
        }
        for (y, row) in coverage.iter().enumerate() {
            for (x, &alpha) in row.iter().enumerate() {
                let pixel = pixels[(top as usize + y) * 128 + left as usize + x];
                assert_eq!(
                    pixel[3],
                    (alpha * 255.).round() as u8,
                    "height {height}, glyph A ({x},{y})"
                );
            }
        }
    }

    // Once the second page is empty the atlas gives it back. The first keeps its images.
    assert_eq!(ui.renderer.as_ref().unwrap().image_pages(), 2);
    for name in ["rows2", "columns2"] {
        assert!(ui.unregister_image(name));
    }
    ui.upload(&gpu);
    assert_eq!(ui.renderer.as_ref().unwrap().image_pages(), 1);
    let frame = readback(&ui, &gpu);
    let pixels = frame.as_chunks::<4>().0;
    for (i, source) in sources.iter().take(2).enumerate() {
        for (y, row) in source.iter().enumerate() {
            let start = (96 + y) * 128 + 16 * i;
            assert_eq!(&pixels[start..start + 8], row, "image {i}, row {y}");
        }
    }
}

#[test]
fn another_submission_cannot_retire_atlases_in_a_recorded_capture() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    compose_glyph(&mut ui);
    ui.viewport = [128, 128];
    ui.paint.instances.clear();
    ui.register_image("tile", [8, 8], &[255; 256]).unwrap();
    ui.images.draw(
        "tile",
        Rect::new(Vec2::ZERO, Vec2::splat(8.)),
        Default::default(),
        [1.; 4],
        &mut ui.paint,
    );
    // A target bind group also holds the old image atlas for masking.
    let target = device
        .create_texture(&w::TextureDescriptor {
            label: None,
            size: w::Extent3d::default(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm,
            usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    ui.register_target_image("preview", TargetId(1));
    assert!(ui.images.draw_target(
        "preview",
        Rect::new(Vec2::new(16., 0.), Vec2::splat(8.)),
        0.,
        false,
        [1.; 4],
        &mut ui.paint
    ));
    ui.ui_range = 0..ui.paint.instances.len() as u32;
    ui.upload_with_targets(&gpu, |_| Some(&target));
    let capture = record(&ui, &gpu);

    // A second renderer submits with the same atlases before they grow.
    ui.upload_with_targets(&gpu, |_| Some(&target));
    assert_eq!(&readback(&ui, &gpu)[..4], &[255; 4]);
    ui.frame_submitted();
    ui.register_image("tall", [1, 1000], &[0; 4000]).unwrap();
    ui.text.grow_coverage_page(1024);
    ui.upload_with_targets(&gpu, |_| Some(&target));
    assert_eq!(ui.renderer.as_ref().unwrap().replaced_atlases(), 0);
    assert_eq!(&readback(&ui, &gpu)[..4], &[255; 4]);
    ui.frame_submitted();
    assert_eq!(&submit_readback(&gpu, capture)[..4], &[255; 4]);
}

#[test]
fn a_frame_without_interface_gives_empty_image_pages_back() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    ui.compose([128, 128], Mat4::IDENTITY);
    let full = vec![255; 2046 * 2046 * 4];
    for name in ["kept", "a", "b", "c"] {
        ui.register_image(name, [2046, 2046], &full).unwrap();
    }
    let draw = |ui: &mut Ui| {
        ui.images.draw(
            "kept",
            Rect::new(Vec2::ZERO, Vec2::splat(128.)),
            Default::default(),
            [1.; 4],
            &mut ui.paint,
        );
        ui.ui_range = 0..ui.paint.instances.len() as u32;
        ui.upload(&gpu);
    };
    draw(&mut ui);
    assert_eq!(ui.renderer.as_ref().unwrap().image_layers(), 4);

    for name in ["b", "c"] {
        assert!(ui.unregister_image(name));
    }
    ui.paint.instances.clear();
    ui.upload(&gpu);
    assert_eq!(ui.renderer.as_ref().unwrap().image_layers(), 2);
    assert_eq!(ui.renderer.as_ref().unwrap().replaced_atlases(), 1);
    queue.submit([]);
    ui.frame_submitted();
    assert_eq!(ui.renderer.as_ref().unwrap().replaced_atlases(), 0);
    draw(&mut ui);
    let frame = readback(&ui, &gpu);
    assert_eq!(frame[(64 * 128 + 64) * 4..][..4], [255; 4]);
}

#[test]
fn a_sourced_image_keeps_no_pixels_and_survives_growth_and_a_new_renderer() {
    use std::{cell::Cell, rc::Rc};
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    ui.compose([128, 128], Mat4::IDENTITY);
    let calls = Rc::new(Cell::new(0));
    let counted = calls.clone();
    ui.register_image_from("sky", [64, 64], move || {
        counted.set(counted.get() + 1);
        Ok([10, 200, 90, 255].repeat(64 * 64))
    })
    .unwrap();
    assert_eq!(calls.get(), 1);
    ui.images.draw(
        "sky",
        Rect::new(Vec2::ZERO, Vec2::splat(64.)),
        Default::default(),
        [1.; 4],
        &mut ui.paint,
    );
    ui.ui_range = 0..ui.paint.instances.len() as u32;
    let shown = |ui: &Ui| readback(ui, &gpu)[(32 * 128 + 32) * 4..][..4].to_vec();

    let held = ui.images.cpu_bytes();
    ui.upload(&gpu);
    assert!(held - ui.images.cpu_bytes() >= 64 * 64 * 4);
    assert_eq!(shown(&ui), [10, 200, 90, 255]);

    // The atlas grows: the card copies the picture.
    ui.register_image("tall", [1, 1000], &[0; 4000]).unwrap();
    ui.upload(&gpu);
    assert_eq!(shown(&ui), [10, 200, 90, 255]);
    assert_eq!(calls.get(), 1);

    // A new renderer asks for it again and drops it again.
    let held = ui.images.cpu_bytes();
    ui.renderer = None;
    ui.upload(&gpu);
    assert_eq!(shown(&ui), [10, 200, 90, 255]);
    assert_eq!(calls.get(), 2);
    assert_eq!(ui.images.cpu_bytes(), held);

    // Registered plainly, it is an ordinary image again.
    ui.register_image("sky", [64, 64], &[255; 64 * 64 * 4])
        .unwrap();
    ui.renderer = None;
    ui.upload(&gpu);
    assert_eq!(shown(&ui), [255; 4]);
    assert_eq!(calls.get(), 2);
}

/// Texels that differ everywhere, so that a wrong row, column or strip shows.
fn pattern([w, h]: [u32; 2], seed: u32) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| {
            let [x, y] = [i % w, i / w];
            [x * 7 + seed, y * 5 + seed, (x ^ y) + seed * 31, 255].map(|c| c as u8)
        })
        .collect()
}

#[test]
fn pictures_on_demand_show_their_own_texels_through_eviction_packing_and_a_lost_renderer() {
    let instance = w::Instance::default();
    pictures_on_demand(ready(instance.request_adapter(&Default::default())).unwrap());
    // WebGL2 takes the same way through wgpu as OpenGL, where this computer has it.
    let instance = w::Instance::new(w::InstanceDescriptor {
        backends: w::Backends::GL,
        ..w::InstanceDescriptor::new_without_display_handle()
    });
    match ready(instance.request_adapter(&Default::default())) {
        Ok(adapter) => pictures_on_demand(adapter),
        Err(error) => println!("skipped OpenGL: {error}"),
    }
}

fn pictures_on_demand(adapter: w::Adapter) {
    println!("{:?}", adapter.get_info());
    let limits = adapter.limits();
    let (device, queue) = ready(adapter.request_device(&w::DeviceDescriptor {
        required_limits: limits,
        ..Default::default()
    }))
    .unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    const SIZE: [u32; 2] = [100, 120];
    let names: Vec<String> = (0..6).map(|i| format!("p{i}")).collect();
    for (i, name) in names.iter().enumerate() {
        let source = move |strip: u32| {
            let rows = pattern(SIZE, i as u32);
            let row = 100 * 4;
            let from = strip as usize * 50 * row;
            Ok(Some(rows[from..rows.len().min(from + 50 * row)].to_vec()))
        };
        let image = crate::OnDemandImage::in_strips(SIZE, 50, source);
        ui.register_image_on_demand(name, image).unwrap();
    }
    ui.register_image("kept", SIZE, &pattern(SIZE, 40)).unwrap();
    // Three of these need three pages.
    let tall = [1100, 1100];
    for name in ["x", "y", "z"] {
        let image = crate::OnDemandImage::new(tall, move || Ok(vec![200; 1100 * 1100 * 4]));
        ui.register_image_on_demand(name, image).unwrap();
    }
    let show = |ui: &mut Ui, name: &str| {
        ui.compose([128, 128], Mat4::IDENTITY);
        ui.images.draw(
            name,
            Rect::new(Vec2::ZERO, Vec2::new(100., 120.)),
            Default::default(),
            [1.; 4],
            &mut ui.paint,
        );
        ui.ui_range = 0..ui.paint.instances.len() as u32;
        ui.upload(&gpu);
    };
    let check = |ui: &mut Ui, name: &str, seed: u32| {
        show(ui, name);
        let frame = readback(ui, &gpu);
        ui.frame_submitted();
        for (y, row) in pattern(SIZE, seed).as_chunks::<400>().0.iter().enumerate() {
            assert_eq!(&frame[y * 512..][..400], row, "{name}, row {y}");
        }
    };
    for (i, name) in names.iter().enumerate() {
        check(&mut ui, name, i as u32);
    }
    let small = ui.images.cpu_bytes();
    for name in ["x", "y", "z"] {
        show(&mut ui, name);
    }
    check(&mut ui, "kept", 40);
    assert_eq!(ui.renderer.as_ref().unwrap().image_pages(), 3);
    assert!(ui.images.cpu_bytes() < small + 10_000, "no second copy");

    // The large ones are not drawn any more: the sheet is packed and the others move on the card.
    for frame in 0..700 {
        let i = frame % 3;
        ui.images.begin(false);
        for name in [&names[i], &names[i + 3]] {
            assert!(ui.images.prefetch(name));
        }
    }
    check(&mut ui, "p3", 3);
    assert_eq!(ui.renderer.as_ref().unwrap().image_pages(), 1);
    assert!(!ui.images.is_ready("x"));
    for (i, name) in names.iter().enumerate() {
        assert!(ui.images.is_ready(name));
        check(&mut ui, name, i as u32);
    }
    check(&mut ui, "kept", 40);

    // By now the pixels of the ordinary picture are compressed, and it comes back from them.
    for _ in 0..80 {
        show(&mut ui, "kept");
    }
    assert!(ui.images.is_packed("kept"));

    // The device is lost between two frames, and once between composing and drawing.
    ui.renderer = None;
    ui.compose([128, 128], Mat4::IDENTITY);
    assert!(!ui.images.is_ready("p0"), "it can wait");
    assert!(ui.images.is_ready("kept"));
    check(&mut ui, "p2", 2);
    check(&mut ui, "kept", 40);
    ui.renderer = None;
    ui.upload(&gpu);
    let frame = readback(&ui, &gpu);
    assert_eq!(&frame[..400], &pattern(SIZE, 40)[..400]);
    for (i, name) in names.iter().enumerate() {
        check(&mut ui, name, i as u32);
    }

    // With a single page, everything still draws in turn.
    ui.images.limit_pages(1);
    for name in ["x", "p4", "y", "p5", "z"] {
        match name.strip_prefix('p') {
            Some(i) => check(&mut ui, name, i.parse().unwrap()),
            None => show(&mut ui, name),
        }
    }
    check(&mut ui, "kept", 40);
}

#[test]
fn an_interface_is_still_only_while_nothing_on_it_changes() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    let mut show = |size: [u32; 2], quads: &[f32], image: bool| {
        for &x in quads {
            ui.immediate().quads.push(crate::Quad {
                at: Vec2::new(x, 0.),
                size: Vec2::splat(8.),
                color: [1.; 3],
            });
        }
        ui.compose(size, Mat4::IDENTITY);
        if image {
            ui.register_image("late", [2, 2], &[255; 16]).unwrap();
        }
        ui.upload(&gpu);
        ui.is_still()
    };
    let size = [128, 128];
    assert!(!show(size, &[0., 20.], false), "the first frame");
    assert!(show(size, &[0., 20.], false));
    assert!(!show(size, &[0., 21.], false), "a quad moved");
    assert!(show(size, &[0., 21.], false));
    assert!(!show(size, &[0.], false), "a quad left");
    assert!(show(size, &[0.], false));
    assert!(!show(size, &[0., 21.], false), "it came back unchanged");
    assert!(show(size, &[0., 21.], false));
    assert!(!show([128, 96], &[0., 21.], false), "the window turned");
    assert!(show([128, 96], &[0., 21.], false));
    assert!(!show([128, 96], &[0., 21.], true), "a picture arrived");
    assert!(show([128, 96], &[0., 21.], false));
    assert!(!show([128, 96], &[], false), "nothing is drawn");
}

#[test]
fn an_interface_that_waits_or_is_edited_is_not_still() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&Default::default())).unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    ui.load_font(&crate::test_font("Inter-Regular.ttf"))
        .unwrap();
    ui.model().declare("name", crate::Kind::Text);
    // Draws the same picture until nothing changes in it, and asks then.
    let still = |ui: &mut Ui| {
        for _ in 0..3 {
            ui.immediate().quads.push(crate::Quad {
                at: Vec2::ZERO,
                size: Vec2::splat(8.),
                color: [1.; 3],
            });
            ui.compose([128, 128], Mat4::IDENTITY);
            ui.upload(&gpu);
        }
        assert!(ui.renderer.as_ref().unwrap().still, "the picture stays");
        ui.is_still()
    };
    let load = |ui: &mut Ui, json: &'static [u8]| {
        ui.load_screen(&DataPath::from_bytes("menu.json", json, 0))
            .unwrap()
    };
    assert!(still(&mut ui));
    let entry = load(
        &mut ui,
        br#"{"screen":"entry","layer":"hud","root":{"box":{"enter":{"fade":true,"duration":1,"delay":5}}}}"#,
    );
    ui.push(entry);
    assert!(!still(&mut ui), "a transition waits for its delay");
    ui.pop(LayerName::Hud);
    assert!(still(&mut ui));
    let form = load(
        &mut ui,
        br#"{"screen":"form","layer":"modal","default_focus":"field","root":{"text_input":{"id":"field","bind":"name"}}}"#,
    );
    ui.push(form);
    assert!(!still(&mut ui), "a field is edited");
    assert!(ui.end_editing());
    assert!(still(&mut ui));
}

#[test]
fn a_shrunken_download_leaves_its_neighbours_alone() {
    let instance = w::Instance::default();
    let adapter = ready(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = ready(adapter.request_device(&w::DeviceDescriptor {
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .unwrap();
    let gpu = GpuCx::new(&device, &queue);
    let mut ui = Ui::default();
    ui.set_target_format(w::TextureFormat::Rgba8Unorm);
    ui.images.limit_pages(1);
    const SIZE: [u32; 2] = [100, 120];
    ui.register_image("a", [2046, 1500], &vec![9; 2046 * 1500 * 4])
        .unwrap();
    ui.register_image("n", SIZE, &pattern(SIZE, 3)).unwrap();
    let there = std::rc::Rc::new(std::cell::Cell::new(13));
    let strips = there.clone();
    let source = move |strip| Ok((strip < strips.get()).then(|| vec![200; 1800 * 50 * 4]));
    let picture = crate::OnDemandImage::in_strips([1800, 700], 50, source);
    ui.register_image_on_demand("b", picture).unwrap();
    let show = |ui: &mut Ui, names: &[&str]| {
        ui.compose([128, 128], Mat4::IDENTITY);
        for name in names {
            let rect = Rect::new(Vec2::ZERO, Vec2::new(100.0, 120.0));
            ui.images
                .draw(name, rect, Default::default(), [1.0; 4], &mut ui.paint);
        }
        ui.ui_range = 0..ui.paint.instances.len() as u32;
        ui.images.limit_pages(1);
        ui.upload(&gpu);
    };
    let scope = device.push_error_scope(w::ErrorFilter::Validation);
    for _ in 0..5 {
        show(&mut ui, &["a", "n", "b"]);
    }
    assert!(!ui.images.is_ready("b"));
    there.set(14);
    show(&mut ui, &["a", "n", "b"]);
    assert!(ui.images.is_ready("b"));
    show(&mut ui, &["a", "n"]);
    let frame = readback(&ui, &gpu);
    assert!(ready(scope.pop()).is_none());
    for (y, row) in pattern(SIZE, 3).as_chunks::<400>().0.iter().enumerate() {
        assert_eq!(frame[y * 512..][..400], row[..], "row {y}");
    }
}
