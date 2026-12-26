//! GPU rendering and resource statistics for canvas batches.
use crate::{Canvas, Light2D, Preset, Quad, Vec2};
use wgpu::*;

/// Draws prepared canvas quads using a reusable instance buffer and a paired set of atlases.
pub struct Renderer2D {
    pipeline: RenderPipeline,
    uniform: Buffer,
    instances: Buffer,
    bindings: [BindGroup; 2],
}
/// Work and buffer usage for one [`Renderer2D::draw`] call.
#[derive(Debug)]
pub struct Stats {
    /// Quad instances submitted across all batches.
    pub instances: u32,
    /// Draw calls needed to fit the quads into the instance buffer.
    pub draws: u32,
    /// Bytes transferred for instances and uniforms, zero for an empty canvas.
    pub uploaded_bytes: u64,
    /// Occluders outside the chosen lights or beyond the edge budget.
    pub dropped_polygons: usize,
    /// Visible lights retained after applying the preset.
    pub lights: usize,
    /// Shadow segments retained from whole occluder polygons.
    pub edges: usize,
    /// Combined capacity in bytes of the reusable uniform and instance buffers.
    pub buffer_bytes: u64,
}
impl Renderer2D {
    /// Supply matching atlas views. Reuse the diffuse view when normals are disabled.
    pub fn new(
        d: &Device,
        format: TextureFormat,
        atlas: &TextureView,
        normals: &TextureView,
    ) -> Self {
        let module = d.create_shader_module(include_wgsl!("canvas.wgsl"));
        const ATTRIBUTES: [VertexAttribute; 5] = vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4];
        let pipeline = d.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Canvas"),
            layout: None,
            vertex: VertexState {
                module: &module,
                entry_point: Some("vertex"),
                compilation_options: Default::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: size_of::<Quad>() as u64,
                    step_mode: VertexStepMode::Instance,
                    attributes: &ATTRIBUTES,
                })],
            },
            primitive: PrimitiveState {
                topology: PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(FragmentState {
                module: &module,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform = d.create_buffer(&BufferDescriptor {
            label: Some("canvas lights"),
            size: 674 * 16,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bindings = [FilterMode::Linear, FilterMode::Nearest].map(|filter| {
            let sampler = d.create_sampler(&SamplerDescriptor {
                mag_filter: filter,
                min_filter: filter,
                ..Default::default()
            });
            d.create_bind_group(&BindGroupDescriptor {
                label: Some("canvas atlas"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::TextureView(atlas),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(normals),
                    },
                    BindGroupEntry {
                        binding: 3,
                        resource: BindingResource::Sampler(&sampler),
                    },
                ],
            })
        });
        Self {
            pipeline,
            uniform,
            instances: buffer(d, 1),
            bindings,
        }
    }
    /// Encode canvas uploads in pass order, including multiple draws per submission.
    pub fn draw(
        &mut self,
        d: &Device,
        _q: &Queue,
        encoder: &mut CommandEncoder,
        target: &TextureView,
        load: LoadOp<wgpu::Color>,
        canvas: &mut Canvas,
    ) -> Stats {
        let bytes = canvas.prepare() as u64;
        // Leave room for the first upload's uniform header. Keep the
        // reusable vertex buffer small even on high-limit devices.
        let uniforms = self.uniform.size();
        let limit = (d.limits().max_buffer_size - uniforms).min(4 << 20);
        let batch = limit as usize / size_of::<Quad>();
        let capacity = bytes.next_power_of_two().min(limit);
        if capacity > self.instances.size() {
            self.instances = buffer(d, capacity)
        }
        let (lights, edges) = match canvas.preset {
            Preset::Low => (4, 0),
            Preset::Medium => (8, 32),
            Preset::High => (16, 128),
        };
        // Rank by projected coverage, keeping submission order for ties.
        // The first light left out decides how far the last ones fade.
        let mut visible = Vec::with_capacity(lights + 1);
        for light in &canvas.lights {
            let pos = light.position;
            let radius = light.radius;
            let closest = pos.max(Vec2::ZERO).min(canvas.viewport);
            if radius <= 0. || closest.distance_squared(pos) >= radius * radius {
                continue;
            }
            let size = (pos + radius).min(canvas.viewport) - (pos - radius).max(Vec2::ZERO);
            let area = size.x * size.y;
            let at = visible.partition_point(|(score, _)| *score >= area);
            if at <= lights {
                if visible.len() > lights {
                    visible.pop();
                }
                visible.insert(at, (area, light));
            }
        }
        let strengths = strengths(
            &visible.iter().map(|(area, _)| *area).collect::<Vec<_>>(),
            lights,
        );
        visible.truncate(lights);
        let lights = visible.len();
        // Only whole polygons that can shadow a chosen light consume slots.
        let mut selected = [[Vec2::ZERO; 2]; 128];
        let mut polygons = 0;
        let mut start = 0;
        let mut used = 0;
        for &end in &canvas.polygon_ends {
            let polygon = &canvas.edges[start..end];
            start = end;
            if used + polygon.len() <= edges
                && visible
                    .iter()
                    .any(|(_, light)| polygon.iter().any(|edge| in_range(edge, light)))
            {
                selected[used..used + polygon.len()].copy_from_slice(polygon);
                used += polygon.len();
                polygons += 1;
            }
        }
        let edges = used;
        let mut data = [[0f32; 4]; 674];
        data[0] = [
            canvas.viewport.x,
            canvas.viewport.y,
            lights as f32,
            edges as f32,
        ];
        data[1][..3].copy_from_slice(&canvas.ambient);
        for (i, (_, l)) in visible.iter().enumerate() {
            data[2 + i * 2] = [l.position.x, l.position.y, l.radius, l.height];
            data[3 + i * 2][..3].copy_from_slice(&l.rgb.map(|c| c * strengths[i]));
            // A ray ending inside the light cannot intersect edges outside its disk.
            let mut count = 0;
            for (index, edge) in selected[..edges].iter().enumerate() {
                if in_range(edge, l) {
                    data[162 + i * 32 + count / 4][count % 4] = index as f32;
                    count += 1;
                }
            }
            data[3 + i * 2][3] = count as f32;
        }
        for (row, [a, b]) in data[34..34 + edges].iter_mut().zip(&selected) {
            *row = [a.x, a.y, b.x, b.y]
        }
        // Queue writes all run before the first pass. Place each copy directly
        // ahead of the pass that uses it so later cameras cannot overwrite it.
        let instances = canvas.packed.len() as u32;
        let draws = canvas.packed.len().div_ceil(batch);
        // An empty canvas still applies the requested clear.
        for index in 0..draws.max(1) {
            let start = index * batch;
            let quads = &canvas.packed[start..(start + batch).min(canvas.packed.len())];
            let bytes = std::mem::size_of_val(quads) as u64;
            let header = if index == 0 { uniforms } else { 0 };
            if !quads.is_empty() {
                let upload = d.create_buffer(&BufferDescriptor {
                    label: Some("Canvas upload"),
                    size: header + bytes,
                    usage: BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                });
                // Mapping fails when the device refused the memory, which it reports itself.
                // The copies below then make the device refuse all commands of this frame.
                if let Ok(mut view) = upload.get_mapped_range_mut(..) {
                    let header = header as usize;
                    if header > 0 {
                        view.slice(..header)
                            .copy_from_slice(bytemuck::cast_slice(&data));
                    }
                    view.slice(header..)
                        .copy_from_slice(bytemuck::cast_slice(quads));
                    drop(view);
                    upload.unmap();
                }
                if header > 0 {
                    encoder.copy_buffer_to_buffer(&upload, 0, &self.uniform, 0, header);
                }
                encoder.copy_buffer_to_buffer(&upload, header, &self.instances, 0, bytes);
            }
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("canvas"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: if index == 0 { load } else { LoadOp::Load },
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if instances > 0 {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bindings[canvas.camera.pixel_snap as usize], &[]);
                pass.set_vertex_buffer(0, self.instances.slice(..));
                pass.draw(0..4, 0..quads.len() as u32);
            }
        }
        Stats {
            instances,
            draws: draws as u32,
            uploaded_bytes: if instances == 0 {
                0
            } else {
                bytes + self.uniform.size()
            },
            dropped_polygons: canvas.polygon_ends.len() - polygons,
            lights,
            edges,
            buffer_bytes: self.instances.size() + self.uniform.size(),
        }
    }
}
fn buffer(d: &Device, size: u64) -> Buffer {
    d.create_buffer(&BufferDescriptor {
        label: Some("canvas instances"),
        size: size.max(80),
        usage: BufferUsages::COPY_DST | BufferUsages::VERTEX,
        mapped_at_creation: false,
    })
}

#[allow(clippy::disallowed_methods, reason = "presentation-only light culling")]
fn in_range(&[a, b]: &[Vec2; 2], light: &Light2D) -> bool {
    let v = b - a;
    let t = ((light.position - a).dot(v) / v.length_squared()).clamp(0., 1.);
    (a + t * v).distance_squared(light.position) <= light.radius * light.radius
}

/// How strongly each of the first `limit` lights shines, from their coverage in falling order.
/// The last quarter of the places fades towards the first light left out, so lights change
/// places in the dark. Nothing fades while every light has a place.
#[allow(clippy::disallowed_methods, reason = "presentation-only light fading")]
fn strengths(areas: &[f32], limit: usize) -> [f32; 16] {
    let mut strengths = [1.; 16];
    if let Some(&cut) = areas.get(limit) {
        let full = (1.25 * cut).min(areas[limit - 1 - limit / 4]);
        if full > cut {
            for (strength, area) in strengths.iter_mut().zip(&areas[..limit]) {
                *strength = ((area - cut) / (full - cut)).clamp(0., 1.);
            }
        }
    }
    strengths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lights_change_places_in_the_dark() {
        let faded = |areas: &[f32]| strengths(areas, 4)[..4].to_vec();
        assert_eq!(faded(&[9., 8., 7., 6.]), [1.; 4], "all have a place");
        assert_eq!(faded(&[5.; 6]), [1.; 4], "equal lights keep their order");
        let before = faded(&[100., 90., 80., 10.1, 10.]);
        assert_eq!(before[..3], [1.; 3]);
        assert!(before[3] < 0.05, "about to lose its place: {before:?}");
        assert_eq!(faded(&[100., 90., 80., 20., 10.]), [1.; 4]);
    }
}
