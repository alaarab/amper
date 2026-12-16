#![cfg(target_os = "linux")]
//! A pass forwards a state call to wgpu only when it changes what the pass has bound.

use amper_client_core::Error;
use amper_render::{
    pipeline_stats::{FramePass, FrameStage, FrameStats},
    wgpu::*,
};
use pollster::block_on;

// A row of 64 texels meets the copy alignment without padding.
const SIDE: u32 = 64;
const FORMAT: TextureFormat = TextureFormat::Rgba8Unorm;
const SHADER: &str = "
@group(0) @binding(0) var<uniform> tint: vec4f;
@vertex fn vertex(@location(0) at: vec2f, @location(1) shift: vec2f) -> @builtin(position) vec4f {
    return vec4f(at + shift, 0.0, 1.0);
}
@fragment fn fragment() -> @location(0) vec4f { return tint; }
";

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

/// One draw as the scene recorder issues it: every piece of state, then the draw.
fn draw(
    pass: &mut FramePass<'_, '_>,
    pipeline: &RenderPipeline,
    group: &BindGroup,
    (corners, shifts, indices): (&Buffer, &Buffer, &Buffer),
    instance: u64,
) {
    pass.set_pipeline(pipeline);
    pass.set_stencil_reference(0);
    pass.set_bind_group(0, group, &[]);
    pass.set_vertex_buffer(0, corners.slice(..));
    pass.set_vertex_buffer(1, shifts.slice(instance * 8..));
    pass.set_index_buffer(indices.slice(..), IndexFormat::Uint16);
    pass.draw_indexed(0..3, 0, 0..1);
}

fn render(deduplicated: bool) -> Result<(Vec<u8>, FrameStats), Error> {
    let (device, queue) = device()?;
    let module = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("draw state"),
        source: ShaderSource::Wgsl(SHADER.into()),
    });
    let pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("draw state"),
        layout: None,
        vertex: VertexState {
            module: &module,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[
                Some(VertexBufferLayout {
                    array_stride: 8,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &vertex_attr_array![0 => Float32x2],
                }),
                Some(VertexBufferLayout {
                    array_stride: 8,
                    step_mode: VertexStepMode::Instance,
                    attributes: &vertex_attr_array![1 => Float32x2],
                }),
            ],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(FragmentState {
            module: &module,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(FORMAT.into())],
        }),
        multiview_mask: None,
        cache: None,
    });
    let buffer = |label, usage, bytes: &[u8]| {
        let buffer = device.create_buffer(&BufferDescriptor {
            label: Some(label),
            size: bytes.len() as u64,
            usage: usage | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, bytes);
        buffer
    };
    let floats = |values: &[f32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect()
    };
    let tint = buffer(
        "tint",
        BufferUsages::UNIFORM,
        &floats(&[1.0, 0.5, 0.25, 1.0]),
    );
    let group = device.create_bind_group(&BindGroupDescriptor {
        label: Some("tint"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[BindGroupEntry {
            binding: 0,
            resource: tint.as_entire_binding(),
        }],
    });
    // A small triangle, drawn at three places by three draws of one instance each.
    let corners = buffer(
        "corners",
        BufferUsages::VERTEX,
        &floats(&[-0.4, -0.4, 0.4, -0.4, 0.0, 0.4]),
    );
    let shifts = buffer(
        "shifts",
        BufferUsages::VERTEX,
        &floats(&[-0.5, -0.5, 0.5, -0.5, 0.0, 0.5]),
    );
    let indices = buffer(
        "indices",
        BufferUsages::INDEX,
        &[0u16, 1, 2, 0]
            .iter()
            .flat_map(|index| index.to_ne_bytes())
            .collect::<Vec<_>>(),
    );
    let size = Extent3d {
        width: SIDE,
        height: SIDE,
        depth_or_array_layers: 1,
    };
    let target = device.create_texture(&TextureDescriptor {
        label: Some("draw state readback"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: FORMAT,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("draw state readback"),
        size: (SIDE * SIDE * 4).into(),
        usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let desc = RenderPassDescriptor {
        label: Some("draw state"),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: &view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations {
                load: LoadOp::Clear(Color::BLACK),
                store: StoreOp::Store,
            },
        })],
        ..Default::default()
    };
    let mut stats = FrameStats::default();
    let mut encoder = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut pass = stats.begin_pass(&mut encoder, &desc, FrameStage::Opaque);
        let buffers = (&corners, &shifts, &indices);
        for instance in 0..3 {
            if !deduplicated {
                // Handing out the wgpu pass forgets what is bound, as a legacy contributor does.
                pass.raw();
            }
            draw(&mut pass, &pipeline, &group, buffers, instance);
        }
    }
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(SIDE * 4),
                rows_per_image: Some(SIDE),
            },
        },
        size,
    );
    let submit = queue.submit([encoder.finish()]);
    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    slice.map_async(MapMode::Read, move |result| tx.send(result).unwrap());
    device.poll(PollType::Wait {
        submission_index: Some(submit),
        timeout: None,
    })?;
    rx.recv()??;
    Ok((slice.get_mapped_range()?.to_vec(), stats))
}

#[test]
fn draws_sharing_state_forward_it_once_and_render_the_same_frame() -> Result<(), Error> {
    let (image, stats) = render(true)?;
    assert_eq!(stats.draws, 3);
    assert_eq!(stats.state_calls, 3 * 6);
    // Per draw only the instance slot's offset changes: 6 calls for the first draw, 1 after.
    assert_eq!(stats.state_calls_forwarded, 6 + 2);
    assert_eq!(stats.pipeline_switches, 1);
    assert_eq!(stats.bind_group_switches, 1);
    assert!(image.contains(&255), "the triangles drew");

    // With the record reset before every draw each call reaches wgpu again.
    let (forwarded_image, forwarded) = render(false)?;
    assert_eq!(forwarded.state_calls, 3 * 6);
    assert_eq!(forwarded.state_calls_forwarded, 3 * 6);
    assert_eq!(forwarded.pipeline_switches, 3);
    assert_eq!(forwarded_image, image);
    Ok(())
}
