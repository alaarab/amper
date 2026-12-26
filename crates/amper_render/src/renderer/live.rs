//! Native development shader reload. Keep drawing the previous program while a
//! replacement compiles. Coalesce a burst of writes to one follow-up per model.
use super::{GpuCx, MaterialModule, ModelId, Program, ProgramCache, RenderSetup, Renderer};
use crate::{
    MaterialPhase,
    geometry::{cut_out_twin, is_solid, solid_twin},
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
};

// The setup outlives a renderer. Publish only a successfully previewed
// replacement, never an unchecked disk edit or a superseded compilation.
#[derive(Clone, Debug)]
pub(crate) struct Watched {
    path: PathBuf,
    latest: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl Watched {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            latest: Default::default(),
        }
    }

    fn publish(&self, source: String) {
        *self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(source);
    }

    pub(super) fn snapshot(&self, initial: &MaterialModule) -> Option<MaterialModule> {
        let source = self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()?;
        let mut module = initial.clone();
        module.source = source.into();
        Some(module)
    }
}

impl RenderSetup {
    /// Use a WGSL file for the custom material already registered on this model.
    /// Watch its parent with `InitCx::watch_assets`. Passes and bindings stay fixed.
    /// GL keeps the initial shader. Other native backends rebuild in the background.
    pub fn watch_material_shader(&mut self, id: ModelId, path: &Path) -> std::io::Result<()> {
        let path = path.canonicalize()?;
        let entry = self
            .modules
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| std::io::Error::other("register a custom material before its shader"))?;
        std::sync::Arc::make_mut(&mut entry.module).source = std::fs::read_to_string(&path)?.into();
        self.shader_paths.insert(id.0, Watched::new(path));
        Ok(())
    }
}

/// Takes over an edited source for a program of a graph. Its solid parts choose their entry point
/// again, because only the cut-out one shows an edit of the cut-out path.
fn replace_graph_source(module: &mut MaterialModule, source: &str) {
    module.source = source.to_owned().into();
    for pass in &mut module.passes {
        if pass.phase == MaterialPhase::Opaque
            && let Some(solid) = pass.fragment.filter(|fragment| is_solid(fragment))
        {
            let cut_out = cut_out_twin(solid);
            pass.fragment = Some(solid_twin(source, cut_out).unwrap_or(cut_out));
        }
    }
}

type Compiled = Receiver<Result<(Program, String), String>>;

pub(super) struct Shader {
    index: usize,
    family: std::ops::Range<usize>,
    watched: Watched,
    module: MaterialModule,
    extra: Vec<wgpu::TextureView>,
    dirty: bool,
    // Only read through `&mut`; the mutex keeps the renderer `Sync` without locking.
    pending: Option<std::sync::Mutex<Compiled>>,
}

impl Shader {
    pub(super) fn new(
        index: usize,
        family: std::ops::Range<usize>,
        watched: Watched,
        module: MaterialModule,
        extra: Vec<wgpu::TextureView>,
    ) -> Self {
        Self {
            index,
            family,
            watched,
            module,
            extra,
            dirty: false,
            pending: None,
        }
    }
}

impl Renderer {
    pub(super) fn shader_changed(&mut self, path: &Path) {
        if self.live_shaders.is_empty() {
            return;
        }
        let resolved = path.canonicalize().ok();
        for shader in &mut self.live_shaders {
            shader.dirty |=
                path == shader.watched.path || resolved.as_ref() == Some(&shader.watched.path);
        }
    }

    /// Takes over the edits a renderer of the same setup saw but has not published, also one it
    /// is compiling: this renderer started with the published source.
    pub(super) fn take_edits(&mut self, previous: &mut Self) {
        for shader in &mut self.live_shaders {
            let old = previous
                .live_shaders
                .iter_mut()
                .find(|old| old.index == shader.index && old.watched.path == shader.watched.path);
            if let Some(old) = old {
                let compiling = old.pending.take().is_some();
                shader.dirty |= std::mem::take(&mut old.dirty) || compiling;
            }
        }
    }

    pub(super) fn poll_shaders(&mut self, gpu: &GpuCx<'_>) {
        // A material that still waits would replace the new program with its old one. An edit
        // stays queued until all are ready.
        if self.pending_warmup.is_some() {
            return;
        }
        // Bound simultaneous compilation after a directory-wide save. A
        // dirty entry stays queued until it can start with the newest file.
        let mut busy = self
            .live_shaders
            .iter()
            .filter(|s| s.pending.is_some())
            .count();
        for shader in &mut self.live_shaders {
            if let Some(rx) = &mut shader.pending {
                let rx = rx
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let result = match rx.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => Err("shader compiler stopped".into()),
                };
                busy -= 1;
                shader.pending = None;
                if !shader.dirty {
                    match result {
                        Ok((mut program, source)) => {
                            program.variants = self.programs[shader.index].variants;
                            shader.watched.publish(source);
                            self.programs[shader.index] = program;
                            self.models.generation += 1;
                            for (id, (_, model)) in &mut self.models.map {
                                if model
                                    .meshes
                                    .iter()
                                    .flat_map(|m| &m.primitives)
                                    .any(|part| part.program == shader.index)
                                {
                                    model.world_generation = self.models.generation;
                                    self.variant_bindings.retain(|(model, _), _| model != id);
                                    model.rebind(gpu, &self.programs, &self.defaults, None);
                                }
                            }
                        }
                        Err(error) => log::warn!("{}: {error}", shader.watched.path.display()),
                    }
                }
            }
            if busy >= 2 || !std::mem::take(&mut shader.dirty) {
                continue;
            }
            let mut module = shader.module.clone();
            let path = shader.watched.path.clone();
            let extra = shader.extra.clone();
            // A module of the game keeps the entry points it names.
            let graph = self.programs[shader.index].variants;
            // Some Vulkan drivers finish compiling at the first draw. Use a
            // resident primitive and private attachments before publishing.
            // All variants share bindings. A model may only use one of them,
            // so warm the others with that mesh instead of retrying every frame.
            let Some(warm) = self.targets.as_ref().and_then(|targets| {
                let part = self
                    .models
                    .values()
                    .flat_map(|(_, model)| &model.meshes)
                    .flat_map(|mesh| &mesh.primitives)
                    .find(|part| shader.family.contains(&part.program) && part.count >= 3)?;
                Some(WarmDraw {
                    part: part.clone(),
                    defaults: self.defaults.clone(),
                    frame: self.frame_groups[0].clone(),
                    samples: targets.samples.clone(),
                    transparent: targets.transparent_samples.clone(),
                })
            }) else {
                // Keep drawing the previous program until a preview is possible.
                shader.dirty = true;
                continue;
            };
            let layouts = self.layouts.clone();
            let format = self.format.clone();
            let device = gpu.device.clone();
            let queue = gpu.queue.clone();
            let collector = gpu.collector.clone();
            let cache = gpu.cache.cloned();
            let (send, recv) = sync_channel(1);
            let spawn = std::thread::Builder::new()
                .name("material reload".into())
                .spawn(move || {
                    let compile = || -> Result<(Program, String), amper_client_core::Error> {
                        let source = std::fs::read_to_string(path)?;
                        if module.source.contains("AMPER_STOCK_AO_BINDING")
                            != source.contains("AMPER_STOCK_AO_BINDING")
                        {
                            return Err("live shader changed its binding layout".into());
                        }
                        let tagged = module.source.contains("const SSR_RECEIVER = true;");
                        if graph {
                            replace_graph_source(&mut module, &source);
                        } else {
                            module.source = source.clone().into();
                        }
                        if tagged {
                            module = crate::Reflections::tag_opaque(module);
                        }
                        let gpu = GpuCx {
                            device: &device,
                            queue: &queue,
                            collector,
                            cache: cache.as_ref(),
                            token: None,
                        };
                        let program = checked(&device, || {
                            let program = Program::with_textures(
                                &gpu,
                                &layouts,
                                &format,
                                &module,
                                extra,
                                &mut ProgramCache::default(),
                            )?;
                            program.validate_variants(&gpu, &format);
                            Ok(program)
                        })?;
                        // Never submit an invalid pipeline, and keep the next
                        // error scopes active through first use and the fence.
                        checked(&device, || warm.draw(&gpu, &format, &program))?;
                        Ok((program, source))
                    };
                    let _ = send.send(compile().map_err(|e| e.to_string()));
                });
            match spawn {
                Ok(_) => {
                    busy += 1;
                    shader.pending = Some(std::sync::Mutex::new(recv));
                }
                Err(error) => log::warn!("shader worker: {error}"),
            }
        }
    }
}

fn checked<T>(
    device: &wgpu::Device,
    run: impl FnOnce() -> Result<T, amper_client_core::Error>,
) -> Result<T, amper_client_core::Error> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let result = run();
    let error = pollster::block_on(internal.pop());
    if let Some(error) = error.or(pollster::block_on(validation.pop())) {
        return Err(error.to_string().into());
    }
    result
}

struct WarmDraw {
    defaults: super::AssetDefaults,
    part: super::GpuPrimitive,
    frame: wgpu::BindGroup,
    samples: wgpu::BindGroup,
    transparent: wgpu::BindGroup,
}

impl WarmDraw {
    fn draw(
        self,
        gpu: &GpuCx<'_>,
        format: &super::GeometryFormat,
        program: &Program,
    ) -> Result<(), amper_client_core::Error> {
        use wgpu::util::DeviceExt;
        let device = gpu.device;
        let material = self.part.preview_binding(gpu, program, &self.defaults);
        let instance = super::Instance::new(glam::Mat4::IDENTITY, None, [[1.; 4]; 2], [0; 3]);
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("shader preview instance"),
            contents: bytemuck::bytes_of(&instance),
            usage: wgpu::BufferUsages::VERTEX,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        use super::MaterialPhase::*;
        for phase in [
            Opaque,
            DepthNormals,
            Shadow,
            Transparent,
            Outline,
            Silhouette,
            CaptureMask,
            VfxCoverage,
        ] {
            if !program.pipelines.iter().any(|p| p.state.phase == phase) {
                continue;
            }
            let single = matches!(phase, DepthNormals | Shadow | CaptureMask | VfxCoverage);
            let samples = if single { 1 } else { format.preset.samples() };
            let color = (phase != Shadow).then(|| {
                super::target(
                    device,
                    "shader preview",
                    [8; 2],
                    if matches!(phase, Opaque | Transparent | Outline | Silhouette) {
                        format.preset.color_format()
                    } else {
                        wgpu::TextureFormat::Rgba8Unorm
                    },
                    samples,
                    wgpu::TextureUsages::empty(),
                )
            });
            let depth = super::target(
                device,
                "shader preview depth",
                [8; 2],
                if single { format.shadow } else { format.depth },
                samples,
                wgpu::TextureUsages::empty(),
            );
            let attachments = [color.as_ref().and_then(|view| {
                super::attachment(view, None, wgpu::LoadOp::Clear(wgpu::Color::BLACK))
            })];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: if phase == Shadow { &[] } else { &attachments },
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: depth.texture().format().has_stencil_aspect().then_some(
                        wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0),
                            store: wgpu::StoreOp::Store,
                        },
                    ),
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.frame, &[]);
            pass.set_bind_group(1, &material, &[]);
            if matches!(phase, Opaque | Outline | Silhouette) {
                pass.set_bind_group(2, &self.samples, &[]);
            } else if matches!(phase, Transparent | VfxCoverage) {
                pass.set_bind_group(2, &self.transparent, &[]);
            }
            pass.set_vertex_buffer(0, self.part.vertices.slice(..));
            pass.set_vertex_buffer(1, buffer.slice(..));
            pass.set_vertex_buffer(2, self.part.normals.slice(..));
            pass.set_index_buffer(self.part.indices.slice(..), self.part.index_format);
            for pipeline in &program.pipelines {
                if pipeline.state.phase == phase {
                    let main = pipeline.gpu.get();
                    let debug = pipeline.debug(
                        crate::pipeline_stats::PipelineCtx::with_cache(
                            device,
                            &gpu.collector,
                            gpu.cache,
                        ),
                        format,
                    );
                    let target = pipeline.target(device, format, &gpu.collector, gpu.cache);
                    // The driver may defer finalization until the first draw.
                    for variant in [
                        Some(main),
                        (!std::ptr::eq(debug, main)).then_some(debug),
                        target,
                        pipeline.diffusion(
                            crate::pipeline_stats::PipelineCtx::with_cache(
                                device,
                                &gpu.collector,
                                gpu.cache,
                            ),
                            format,
                        ),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        pass.set_pipeline(variant);
                        pass.draw_indexed(0..self.part.count.min(36), 0, 0..1);
                    }
                }
            }
        }
        let index = gpu.queue.submit([encoder.finish()]);
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: Some(std::time::Duration::from_secs(10)),
        })?;
        Ok(())
    }
}

#[test]
fn reconstruction_uses_the_last_published_shader_even_without_the_file() {
    let setup = Watched::new(PathBuf::from("absent.wgsl"));
    let initial = crate::primitives::unlit_material([1.; 3]);
    assert!(setup.snapshot(&initial).is_none());
    let renderer = setup.clone();
    renderer.publish("replacement".into());
    let rebuilt = setup.snapshot(&initial).unwrap();
    assert_eq!(rebuilt.source, "replacement");
    assert_eq!(rebuilt.passes.len(), initial.passes.len());
    renderer.publish("next".into());
    assert_eq!(rebuilt.source, "replacement");
    assert_eq!(setup.snapshot(&initial).unwrap().source, "next");
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn failed_preview_keeps_published_source() -> Result<(), amper_client_core::Error> {
    let (device, queue) = super::shared_texture_tests::device()?;
    let watched = Watched::new("preview.wgsl".into());
    watched.publish("working".into());
    let outer = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let preview = checked(&device, || {
        let mut encoder = device.create_command_encoder(&Default::default());
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("preview without COPY_DST"),
            size: 4,
            usage: wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        encoder.clear_buffer(&buffer, 0, None);
        queue.submit([encoder.finish()]);
        Ok("broken".to_owned())
    });
    if let Ok(source) = preview {
        watched.publish(source);
    }
    assert!(pollster::block_on(outer.pop()).is_none());
    assert_eq!(
        watched
            .snapshot(&MaterialModule::stock_opaque())
            .unwrap()
            .source,
        "working"
    );
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn an_edit_saved_while_materials_wait_moves_to_the_next_renderer()
-> Result<(), amper_client_core::Error> {
    let (device, queue) = super::shared_texture_tests::device()?;
    let gpu = GpuCx::new(&device, &queue);
    let path = std::env::temp_dir().join(format!("live-{}.wgsl", std::process::id()));
    let id = ModelId(1);
    let material = crate::primitives::unlit_material([1.; 3]);
    std::fs::write(&path, material.source.as_bytes())?;
    let mut setup = RenderSetup::default();
    setup.register_model(id, crate::primitives::plane());
    setup.set_material_module(id, material);
    setup.watch_material_shader(id, &path)?;
    std::fs::remove_file(&path)?;
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut old = Renderer::new(&gpu, format, crate::Preset::High, &setup)?;
    let mut new = Renderer::new(&gpu, format, crate::Preset::Medium, &setup)?;
    let watched = old.live_shaders[0].watched.path.clone();
    old.shader_changed(&watched);
    new.take_models(&gpu, &mut old);
    assert!(new.live_shaders[0].dirty && !old.live_shaders[0].dirty);

    // One that was being compiled is compiled again.
    let (_send, compiling) = sync_channel(1);
    new.live_shaders[0].dirty = false;
    new.live_shaders[0].pending = Some(std::sync::Mutex::new(compiling));
    old.take_models(&gpu, &mut new);
    assert!(old.live_shaders[0].dirty && new.live_shaders[0].pending.is_none());
    Ok(())
}

#[test]
fn a_reloaded_graph_chooses_its_solid_entry_point_again() {
    let mut module = MaterialModule::stock_opaque().solid();
    let stock = module.source.to_string();
    let main = |module: &MaterialModule| {
        let mut passes = module.passes.iter();
        let pass = passes.find(|pass| pass.phase == MaterialPhase::Opaque);
        pass.and_then(|pass| pass.fragment)
    };
    assert_eq!(main(&module), Some("amper_opaque_forward"));
    replace_graph_source(
        &mut module,
        &stock.replace("(radiance)", "(radiance * 0.5)"),
    );
    assert_eq!(main(&module), Some("amper_opaque_forward"));
    let call = "return stock_forward(v, front);";
    assert!(stock.contains(call));
    replace_graph_source(&mut module, &stock.replace(call, "return vec4(1.0);"));
    assert_eq!(main(&module), Some("forward"));
}
