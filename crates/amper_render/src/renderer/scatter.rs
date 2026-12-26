//! Persistent instance streams for registered rigid models. Each mesh has a
//! local transform, so each needs its own packed stream across all primitives.
use super::*;
use crate::multimesh::{MultiMesh, Registered};

pub(super) struct Cached {
    mesh: Arc<MultiMesh>,
    /// All that the stream takes from the model, which can change without it.
    key: (Mat4, [u8; 3]),
    pub(super) buffer: Buffer,
    /// The mirrored instances, in order. Usually there are none.
    mirrored: Vec<std::ops::Range<u32>>,
}

impl Renderer {
    pub(super) fn prepare_scatter(
        &mut self,
        gpu: &GpuCx<'_>,
        frame: &FrameGpu<'_>,
        assets: &Assets,
        stats: &mut FrameStats,
        visibility: Option<&Visibility>,
    ) -> Result<(), Error> {
        let cascades = visibility.map_or(0, |v| v.count + v.faces);
        let depth_axis = crate::TransparentDraw::depth_axis(frame.view_projection, frame.view);
        let distance = visibility.and_then(|v| v.eye.zip(v.draw_distance));
        let far = crate::sky::FarPlane::new(frame.view_projection);
        let mut slot = 0;
        for (group, entry) in frame.scene.multimeshes.iter().enumerate() {
            let id = entry.model;
            // Only the main view supplies visibility. A preview may be drawn just once.
            if entry.mesh.data.is_empty()
                || (visibility.is_some() && self.upload_waits(gpu, assets, id))
                || !self.prepare_model(gpu, assets, id)?
            {
                continue;
            }
            let model = &self.models[&id.0].1;
            let levels = [crate::Lod::Lod0, crate::Lod::Lod1, crate::Lod::Lod2]
                .map(|lod| nearest_lod(model, lod));
            visible_ranges(
                &mut self.scatter_ranges,
                entry,
                frame.view_projection,
                frame.size,
                self.format.preset,
                distance,
            );
            let slack = (model.meshes.iter())
                .flat_map(|mesh| &mesh.primitives)
                .map(|primitive| &self.programs[primitive.program])
                .filter(|program| program.draws_opaque())
                .map(|program| program.reach[0])
                .reduce(f32::max);
            if !self.nears_far_plane
                && let Some(slack) = slack
            {
                // The visible ranges are those of chunks, in the same order.
                let mut visible = self.scatter_ranges.iter().peekable();
                self.nears_far_plane = entry.mesh.chunks.iter().any(|chunk| {
                    let start = chunk.range.start;
                    (visible.next_if(|(range, _)| range.start == start)).is_some()
                        && far.touches_box(chunk.min, chunk.max, slack)
                });
            }
            for (index, mesh) in model.meshes.iter().enumerate() {
                if !levels.contains(&Some(mesh.lod)) {
                    continue;
                }
                let rgb = self.capture_classes.get(&id.0).copied().unwrap_or_default();
                let key = (mesh.transform, rgb);
                // Earlier slots already belong to this frame. Look past them, so a stream
                // survives a change in the submission order.
                let kept = self.scatter[slot..]
                    .iter()
                    .position(|item| item.key == key && Arc::ptr_eq(&item.mesh, &entry.mesh));
                if let Some(ahead) = kept {
                    self.scatter[slot..=slot + ahead].rotate_right(1);
                } else {
                    let instances: Vec<_> = entry
                        .mesh
                        .data
                        .iter()
                        .map(|p| {
                            Instance::new(
                                p.transform() * mesh.transform,
                                None,
                                [p.colour, p.custom],
                                rgb,
                            )
                        })
                        .collect();
                    let mirrored =
                        mirrored_runs(instances.iter().map(|i| mirrored(&i.transform())));
                    let bytes = bytemuck::cast_slice(&instances);
                    // A target has its own slots and is encoded once per submission.
                    // Don't overwrite a stream another group will reuse later in this view.
                    if let Some(cached) = self.scatter.get_mut(slot)
                        && cached.buffer.size() == bytes.len() as u64
                        && (Arc::ptr_eq(&cached.mesh, &entry.mesh) || cached.key == key)
                        && !frame.scene.multimeshes[group + 1..]
                            .iter()
                            .any(|later| Arc::ptr_eq(&later.mesh, &cached.mesh))
                    {
                        gpu.queue.write_buffer(&cached.buffer, 0, bytes);
                        cached.key = key;
                        cached.mesh = Arc::clone(&entry.mesh);
                        cached.mirrored = mirrored;
                    } else {
                        let buffer = AssetUploads::new(gpu, &self.asset_upload_budget).buffer(
                            "registered MultiMesh",
                            bytes,
                            BufferUsages::VERTEX | BufferUsages::COPY_DST,
                        )?;
                        let cached = Cached {
                            mesh: entry.mesh.clone(),
                            key,
                            buffer,
                            mirrored,
                        };
                        self.scatter.insert(slot, cached);
                    }
                    stats.record_uploads(FrameUploads {
                        instance_bytes: bytes.len(),
                        ..Default::default()
                    });
                }
                let mirrored = &self.scatter[slot].mirrored;
                for (part, primitive) in mesh.primitives.iter().enumerate() {
                    let pipelines = &self.programs[primitive.program].pipelines;
                    for (pipeline, program) in pipelines.iter().enumerate() {
                        let state = &program.state;
                        if visibility.is_none() && state.phase != MaterialPhase::Opaque {
                            continue;
                        }
                        for view in pass_views(state, cascades) {
                            let mut emit = |first: u32, count: u32, depth: f32, mirrored: bool| {
                                self.draws.push(Draw {
                                    scatter: Some(slot),
                                    key: (id.0, index, part, None, 0, mirrored),
                                    program: primitive.program,
                                    pipeline,
                                    nearest_wins: nearest_wins(state),
                                    phase: state.phase,
                                    queue: state.queue,
                                    depth,
                                    instance: first,
                                    count,
                                    static_instance: false,
                                    order: self.job_orders + first as usize,
                                    view: view as u8,
                                });
                            };
                            let mut draw = |range: std::ops::Range<u32>| {
                                split_mirrored(range, mirrored, |range, mirrored| {
                                    if state.instance_filter.is_none()
                                        && Reads::of(state) != Reads::Each
                                    {
                                        let count = range.end - range.start;
                                        emit(range.start, count, 0., mirrored);
                                        return;
                                    }
                                    for i in range {
                                        let p = entry.mesh.data[i as usize];
                                        if state.instance_filter.is_none_or(|filter| {
                                            filter.matches([p.colour, p.custom])
                                        }) {
                                            let center = (p.transform() * mesh.transform)
                                                .transform_point3(primitive.center);
                                            let depth = depth_axis.dot(center.extend(1.));
                                            emit(i, 1, depth, mirrored);
                                        }
                                    }
                                });
                            };
                            if view != 0 {
                                // Off-camera chunks can still cast into a shadow view.
                                if levels[0] == Some(mesh.lod) {
                                    let visibility = visibility.expect("shadow view");
                                    let slack = cull_slack(state.vertex_slack);
                                    shadow_ranges(&entry.mesh, visibility, view, slack, draw);
                                }
                            } else {
                                for (range, level) in &self.scatter_ranges {
                                    if levels[*level] == Some(mesh.lod) {
                                        draw(range.clone())
                                    }
                                }
                            }
                        }
                    }
                }
                slot += 1;
            }
            self.job_orders += entry.mesh.data.len();
        }
        self.scatter.truncate(slot);
        Ok(())
    }
}

fn visible_ranges(
    ranges: &mut Vec<(std::ops::Range<u32>, usize)>,
    entry: &Registered,
    vp: Mat4,
    size: [u32; 2],
    preset: Preset,
    distance: Option<(Vec3, f32)>,
) {
    ranges.clear();
    ranges.extend(crate::multimesh::visibility(
        &entry.mesh.chunks,
        vp,
        size,
        preset,
        &entry.errors,
        |chunk| {
            distance.is_some_and(|(eye, limit)| {
                let nearest = eye.max(chunk.min).min(chunk.max);
                eye.distance_squared(nearest) > limit * limit
            }) || entry.hidden.as_ref().is_some_and(|(camera, hidden)| {
                *camera == vp && hidden.contains(&chunk.range.start)
            })
        },
    ));
}

/// The runs of set flags.
fn mirrored_runs(flags: impl Iterator<Item = bool>) -> Vec<std::ops::Range<u32>> {
    let mut runs: Vec<std::ops::Range<u32>> = Vec::new();
    for (i, _) in flags.enumerate().filter(|&(_, mirrored)| mirrored) {
        let i = i as u32;
        match runs.last_mut() {
            Some(run) if run.end == i => run.end = i + 1,
            _ => runs.push(i..i + 1),
        }
    }
    runs
}

/// Hands `range` on in parts that are wholly inside or outside the `mirrored` runs.
fn split_mirrored(
    range: std::ops::Range<u32>,
    mirrored: &[std::ops::Range<u32>],
    mut draw: impl FnMut(std::ops::Range<u32>, bool),
) {
    let mut at = range.start;
    let first = mirrored.partition_point(|run| run.end <= range.start);
    for run in &mirrored[first..] {
        if run.start >= range.end {
            break;
        }
        let (start, end) = (run.start.max(at), run.end.min(range.end));
        if at < start {
            draw(at..start, false);
        }
        draw(start..end, true);
        at = end;
    }
    if at < range.end {
        draw(at..range.end, false);
    }
}

#[test]
fn mirrored_placements_split_a_range_without_losing_any() {
    let runs = mirrored_runs([false, true, true, false, false, true].into_iter());
    assert_eq!(runs, [1..3, 5..6]);
    let split = |range, runs: &[std::ops::Range<u32>]| {
        let mut parts = Vec::new();
        split_mirrored(range, runs, |range, mirrored| parts.push((range, mirrored)));
        parts
    };
    assert_eq!(
        split(0..6, &runs),
        [(0..1, false), (1..3, true), (3..5, false), (5..6, true)]
    );
    assert_eq!(split(2..4, &runs), [(2..3, true), (3..4, false)]);
    assert_eq!(split(3..5, &runs), [(3..5, false)]);
    assert_eq!(split(0..6, &[]), [(0..6, false)]);
    assert!(split(3..3, &runs).is_empty());
}

// Keep consecutive cells in one draw. Directional casters can be in
// front of the near plane, so use the same side planes as ordinary jobs.
fn shadow_ranges(
    mesh: &MultiMesh,
    visibility: &Visibility,
    view: usize,
    slack: f32,
    mut draw: impl FnMut(std::ops::Range<u32>),
) {
    let (planes, margin): (&[_], _) = if view <= visibility.count {
        (
            &visibility.cascades[view - 1],
            slack + visibility.cascade_slack[view - 1],
        )
    } else {
        (&visibility.local[view - visibility.count - 1], slack)
    };
    let mut run = 0..0;
    for chunk in &mesh.chunks {
        let center = ((chunk.max + chunk.min) * 0.5).extend(1.);
        let extent = ((chunk.max - chunk.min) * 0.5).extend(0.);
        if planes
            .iter()
            .any(|plane| plane.dot(center) + plane.abs().dot(extent) < -margin)
        {
            if !run.is_empty() {
                draw(run);
                run = 0..0;
            }
        } else {
            if run.is_empty() {
                run.start = chunk.range.start;
            }
            run.end = chunk.range.end;
        }
    }
    if !run.is_empty() {
        draw(run);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn scatter_reuses_the_buffer_when_placements_change() -> Result<(), Error> {
    use super::shared_texture_tests::{device, draw_test_view};
    use crate::multimesh::Placement;

    let (device, queue) = device()?;
    let gpu = GpuCx::new(&device, &queue);
    let mut setup = RenderSetup::default();
    let id = ModelId(1);
    setup.register_model(id, crate::primitives::cuboid());
    let mut renderer = Renderer::new(&gpu, TextureFormat::Rgba8Unorm, Preset::Medium, &setup)?;
    let mut scene = Scene::default();
    let mut first = None;
    for x in [0., 0.25] {
        let placement = Placement::new(
            glam::Affine3A::from_translation(Vec3::X * x),
            [x; 4],
            [0.; 4],
        );
        let group = Arc::new(MultiMesh::new([placement], 1., 1., 0.));
        scene.clear();
        group.submit(&mut scene, id, [0.; 3], None);
        draw_test_view(&gpu, &mut renderer, &scene)?;
        let slot = &renderer.scatter[0];
        assert_eq!(
            first.get_or_insert_with(|| slot.buffer.clone()),
            &slot.buffer
        );
        assert!(Arc::ptr_eq(&group, &slot.mesh));
        assert!(renderer.frame_stats().uploads.instance_bytes > 0);
        draw_test_view(&gpu, &mut renderer, &scene)?;
        assert_eq!(renderer.frame_stats().uploads.instance_bytes, 0);
    }
    Ok(())
}

#[test]
fn scatter_shadow_ranges_keep_off_camera_casters() {
    use crate::multimesh::Placement;
    use glam::{Affine3A, camera::rh::proj::directx::orthographic};
    let clip = orthographic(-2., 2., -2., 2., 0., 10.);
    let mut shadow = ShadowFrame::default();
    shadow.cascades[0].clip = clip;
    let mut visibility = Visibility::new(
        Mat4::IDENTITY,
        &shadow,
        ShadowSettings::for_preset(Preset::High),
        None,
        None,
    );
    visibility.local[0] = crate::shadows::frustum(clip);
    visibility.faces = 1;
    let mesh = MultiMesh::new(
        [(-4., -1.), (-1., -1.), (0., 50.), (1., -1.), (4., -1.)].map(|(x, z)| {
            Placement::new(
                Affine3A::from_translation(Vec3::new(x, 0., z)),
                [1.; 4],
                [0.; 4],
            )
        }),
        1.,
        0.1,
        0.,
    );
    let ranges = |view| {
        let mut result = Vec::new();
        shadow_ranges(&mesh, &visibility, view, 0., |r| result.push(r));
        result
    };
    assert_eq!(ranges(1).as_slice(), std::slice::from_ref(&(1..4)));
    assert_eq!(ranges(visibility.count + 1), vec![1..2, 3..4]);
}

#[test]
fn scatter_reuses_visible_ranges_without_keeping_previous_groups() {
    use crate::multimesh::Placement;
    let item = Placement::new(glam::Affine3A::IDENTITY, [1.; 4], [0.; 4]);
    let mut scene = Scene::default();
    for count in [2, 1] {
        let group = Arc::new(MultiMesh::new(vec![item; count], 1., 0.1, 0.));
        group.submit(&mut scene, ModelId(0), [0., 0.006, 2.], None);
    }
    let mut ranges = Vec::with_capacity(16);
    let storage = ranges.as_ptr();
    for (entry, end) in scene.multimeshes.iter().zip([2, 1]) {
        visible_ranges(
            &mut ranges,
            entry,
            Mat4::IDENTITY,
            [400, 100], // Only the horizontal error exceeds one pixel.
            Preset::High,
            None,
        );
        assert_eq!(ranges, [(0..end, 0)]);
        assert_eq!(ranges.as_ptr(), storage);
    }
}
