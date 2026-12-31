//! Optional one-shot publisher animation.
use crate::{render::wgpu::*, ui::SafeArea};

/// Window startup presentation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Intro {
    /// Present the game directly.
    #[default]
    None,
    /// Play the Amperhall gate and sting with the `intro` feature enabled.
    Amperhall,
}

impl Intro {
    pub(crate) fn enabled(self) -> Self {
        if self == Self::Amperhall && !cfg!(feature = "intro") {
            crate::shell::warn("Amperhall intro requested but the intro feature is disabled");
            return Self::None;
        }
        self
    }
}

#[test]
fn intro_feature_controls_opt_in() {
    assert_eq!(Intro::None.enabled(), Intro::None);
    assert_eq!(
        Intro::Amperhall.enabled() == Intro::Amperhall,
        cfg!(feature = "intro")
    );
}

#[cfg(feature = "intro")]
fn atlas_pixels() -> Result<Vec<u8>, crate::Error> {
    let source = std::io::Cursor::new(include_bytes!("atlas.png").as_slice());
    let mut reader = png::Decoder::new(source).read_info()?;
    let mut pixels = vec![0; 1536 * 512 * 2];
    let info = reader.next_frame(&mut pixels)?;
    if (info.width, info.height, info.color_type) != (1536, 512, png::ColorType::GrayscaleAlpha) {
        return Err("invalid gate atlas".into());
    }
    Ok(pixels)
}
#[cfg(not(feature = "intro"))]
pub(crate) const STING: &[u8] = &[];
#[cfg(feature = "intro")]
pub(crate) const STING: &[u8] = include_bytes!("sting.ogg");

#[derive(Default)]
struct Timeline {
    ready: Option<f32>,
    skip: Option<f32>,
}

fn smooth(start: f32, end: f32, t: f32) -> f32 {
    let u = ((t - start) / (end - start)).clamp(0., 1.);
    u * u * (3. - 2. * u)
}

impl Timeline {
    fn cue(&self, t: f32) -> f32 {
        let ready = self.ready.unwrap_or(f32::INFINITY);
        let fade_in = smooth(3., 3.18, t.min(ready));
        fade_in * (1. - smooth(0., 0.2, t - ready))
    }

    // Artwork is composited onto coal, which hides the game. Both stay until there is a game to
    // show, however long that takes. Then the artwork leaves, and halfway through the coal
    // begins to clear, so no frame shows neither the artwork nor the game.
    fn sample(&self, t: f32) -> [f32; 2] {
        let Some(ready) = self.ready else {
            return [1., 1.];
        };
        let leave = ready.max(2.15);
        let start = self.skip.map_or(leave, |skip| skip.max(ready));
        // A skip that comes while it leaves anyway changes nothing.
        let (start, art, end) = if start < leave {
            (start, 0.15, 0.30)
        } else {
            (leave, 0.27, 0.45)
        };
        [
            1. - smooth(start, start + art, t),
            1. - smooth(start + art * 0.5, start + end, t),
        ]
    }
}

fn layout([w, h]: [u32; 2], a: SafeArea) -> [f32; 5] {
    let w = (w as f32 - a.left - a.right).max(0.);
    let h = (h as f32 - a.top - a.bottom).max(0.);
    let short = w.min(h);
    let scale = short.clamp(420., 4320.).min(short * 1.4).max(1.) / 1000.;
    let margin = scale * (48. / 1.08);
    [
        a.left + w * 0.5,
        a.top + h * 0.5,
        scale,
        a.left + w - margin,
        a.top + h - margin,
    ]
}

struct Art {
    pipe: RenderPipeline,
    group: BindGroup,
    params: Buffer,
}

impl Art {
    #[cfg(not(feature = "intro"))]
    fn new(_: &Device, _: &Queue, _: TextureFormat) -> Result<Self, crate::Error> {
        Err("intro feature disabled".into())
    }
    #[cfg(feature = "intro")]
    fn new(device: &Device, queue: &Queue, format: TextureFormat) -> Result<Self, crate::Error> {
        let shader = device.create_shader_module(include_wgsl!("gate.wgsl"));
        let pipe = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Amperhall"),
            layout: None,
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vertex"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState {
                    format,
                    blend: Some(BlendState::ALPHA_BLENDING),
                    write_mask: ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let atlas = device.create_texture(&TextureDescriptor {
            label: Some("gate SDF"),
            size: Extent3d {
                width: 1536,
                height: 512,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rg8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            atlas.as_image_copy(),
            &atlas_pixels()?,
            TexelCopyBufferLayout {
                bytes_per_row: Some(3072),
                ..Default::default()
            },
            atlas.size(),
        );
        let sampler = device.create_sampler(&SamplerDescriptor {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 48,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let group = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &pipe.get_bind_group_layout(0),
            entries: &[
                BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(&atlas.create_view(&Default::default())),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(&sampler),
                },
            ],
        });
        Ok(Self {
            pipe,
            group,
            params,
        })
    }
    fn draw(
        &self,
        device: &Device,
        queue: &Queue,
        view: &TextureView,
        center: [f32; 5],
        time: [f32; 4],
        load: bool,
    ) {
        let [x, y, s, right, bottom] = center;
        let [t, light, opacity, cue] = time;
        queue.write_buffer(
            &self.params,
            0,
            bytemuck::cast_slice(&[x, y, s, t, light, opacity, cue, 0., right, bottom, 0., 0.]),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: if load {
                            LoadOp::Load
                        } else {
                            LoadOp::Clear(Color::BLACK)
                        },
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipe);
            pass.set_bind_group(0, &self.group, &[]);
            pass.draw(0..3, 0..1);
        }
        queue.submit([encoder.finish()]);
    }
}

#[cfg(all(feature = "intro", feature = "capture", not(target_arch = "wasm32")))]
/// Render the intro against coal at fixed time steps, with a separate WAV track.
///
/// # Errors
/// Returns GPU, readback and file errors or invalid capture parameters.
pub fn capture(
    out: &std::path::Path,
    size: [u32; 2],
    area: SafeArea,
    fps: u32,
    ready: f32,
    raw: bool,
) -> Result<(), crate::Error> {
    use crate::{
        capture::readback::Staging,
        shell::gpu::{GpuDevice, extent},
    };
    use std::io::Write;
    if !(1..=240).contains(&fps) || !(0.0..=120.).contains(&ready) || size.contains(&0) {
        return Err("invalid intro capture dimensions, fps or ready time".into());
    }
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle_from_env());
    let gpu = pollster::block_on(GpuDevice::new(&instance, None, false))?;
    if size
        .iter()
        .any(|&n| n > gpu.device.limits().max_texture_dimension_2d)
    {
        return Err("capture exceeds device limit".into());
    }
    let format = TextureFormat::Rgba8UnormSrgb;
    let art = Art::new(&gpu.device, &gpu.queue, format)?;
    let target = gpu.device.create_texture(&TextureDescriptor {
        label: None,
        size: extent(size),
        dimension: TextureDimension::D2,
        format,
        mip_level_count: 1,
        sample_count: 1,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut copy = Staging::new(&gpu.device, size)?;
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join("sting.ogg"), STING)?;
    let timeline = Timeline {
        ready: Some(ready),
        skip: None,
    };
    gpu.health.check()?;
    let mut stream = if raw {
        Some(std::fs::File::create(out.join("frames.rgba"))?)
    } else {
        None
    };
    for i in
        0..((ready + if ready > 3. { 0.65 } else { 0.45 }).max(2.6) * fps as f32).round() as u32
    {
        let t = i as f32 / fps as f32;
        let [light, alpha] = timeline.sample(t);
        art.draw(
            &gpu.device,
            &gpu.queue,
            &view,
            layout(size, area),
            [t, light * alpha, 1., timeline.cue(t)],
            false,
        );
        copy.submit(&gpu, &target);
        let frame = copy.read(&gpu)?;
        if let Some(file) = &mut stream {
            file.write_all(&frame.rgba)?;
        } else {
            frame.save_png(out.join(format!("{i:05}.png")))?;
        }
    }
    Ok(())
}

use crate::shell::gpu::GpuDevice;
use web_time::Instant;

pub(crate) struct Player {
    #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
    pub(crate) recording: Option<crate::capture::startup::Recording>,
    #[cfg(target_arch = "wasm32")]
    failed: std::rc::Rc<std::cell::Cell<bool>>,
    art: Art,
    start: Option<Instant>,
    timeline: Timeline,
    format: TextureFormat,
    pub area: SafeArea,
}

pub(crate) fn guard<T>(f: impl FnOnce() -> Result<T, crate::Error>) -> Result<T, crate::Error> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err("intro presentation interrupted".into()))
}
impl Player {
    /// Prepare the atlas and pipeline for the surface format.
    pub(crate) fn new(
        gpu: &GpuDevice,
        format: TextureFormat,
        area: SafeArea,
    ) -> Result<Self, crate::Error> {
        let scopes = [
            ErrorFilter::OutOfMemory,
            ErrorFilter::Internal,
            ErrorFilter::Validation,
        ]
        .map(|filter| gpu.device.push_error_scope(filter));
        let art = guard(|| Art::new(&gpu.device, &gpu.queue, format));
        #[cfg(not(target_arch = "wasm32"))]
        for scope in scopes.into_iter().rev() {
            if let Some(error) = pollster::block_on(scope.pop()) {
                return Err(error.into());
            }
        }
        #[cfg(target_arch = "wasm32")]
        let failed = {
            let failed = std::rc::Rc::new(std::cell::Cell::new(false));
            for scope in scopes.into_iter().rev() {
                let status = failed.clone();
                let result = scope.pop();
                wasm_bindgen_futures::spawn_local(async move {
                    if let Some(error) = result.await
                        && !status.replace(true)
                    {
                        log::warn!("intro disabled: {error}");
                    }
                });
            }
            failed
        };
        Ok(Self {
            #[cfg(target_arch = "wasm32")]
            failed,
            #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
            recording: None,
            format,
            art: art?,
            start: None,
            timeline: Timeline::default(),
            area,
        })
    }
    #[cfg(any(target_arch = "wasm32", target_os = "android"))]
    /// Begin the timeline after blocking setup on the coal frame.
    pub(crate) fn resume(&mut self) {
        self.start = Some(Instant::now());
    }
    /// Time since the first presentation, in seconds.
    pub(crate) fn elapsed(&self) -> f32 {
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if let Some(recording) = &self.recording {
            return recording.time();
        }
        self.start.map_or(0., |start| start.elapsed().as_secs_f32())
    }
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn exclude_pause(&mut self, paused: std::time::Duration) {
        if let Some(start) = self.start.as_mut() {
            *start += paused;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn end(&self) {
        let reason = if self.timeline.skip.is_some() {
            "skipped"
        } else {
            "played"
        };
        eprintln!(
            "amper:intro end elapsed={:.3} reason={reason}",
            self.elapsed()
        );
    }

    /// Latch the first skip request.
    pub(crate) fn skip(&mut self) {
        let t = self.elapsed();
        self.timeline.skip.get_or_insert(t);
    }
    /// Paint a standalone frame and present the surface texture. Returns false if it was cancelled:
    /// the image is dropped then, and the surface needs configuring before the next acquire.
    pub(crate) fn present(
        &mut self,
        gpu: &GpuDevice,
        frame: SurfaceTexture,
        cancelled: impl Fn() -> bool,
    ) -> Result<bool, crate::Error> {
        let view = frame.texture.create_view(&TextureViewDescriptor {
            format: Some(self.format),
            ..Default::default()
        });
        let size = [frame.texture.width(), frame.texture.height()];
        if cancelled() {
            return Ok(false);
        }
        self.paint(&gpu.device, &gpu.queue, &view, size, false);
        #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
        if let Some(recording) = &self.recording
            && !cancelled()
        {
            recording.write(gpu, &frame.texture)?;
        }
        if cancelled() {
            return Ok(false);
        }
        gpu.queue.present(frame);
        self.start.get_or_insert_with(Instant::now);
        Ok(true)
    }
    /// Composite the lockup and return whether the game is now unobscured.
    pub(crate) fn paint(
        &mut self,
        device: &Device,
        queue: &Queue,
        view: &TextureView,
        size: [u32; 2],
        game: bool,
    ) -> bool {
        let t = self.elapsed();
        #[cfg(target_arch = "wasm32")]
        if self.failed.get() {
            return true;
        }
        if game {
            #[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
            let t = self
                .recording
                .as_ref()
                .map_or(t, |recording| t.max(recording.ready_at));
            self.timeline.ready.get_or_insert(t);
        }
        let [light, opacity] = self.timeline.sample(t);
        if opacity <= 0. {
            return true;
        }
        self.art.draw(
            device,
            queue,
            view,
            layout(size, self.area),
            [t, light, opacity, self.timeline.cue(t)],
            game,
        );
        false
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;

    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc::{self, Receiver, SyncSender},
        },
        thread::JoinHandle,
        time::Duration,
    };

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum Exit {
        Stopped,
        /// Stopped with an acquired image that was not presented. Vulkan never gets it back, so
        /// the surface needs configuring before the next acquire.
        Dropped,
        Outdated,
        Lost,
    }
    /// Stops the next worker right after an acquire: it reports, then waits for the go.
    #[cfg(all(test, target_os = "linux", feature = "intro"))]
    pub(crate) static BETWEEN: std::sync::Mutex<Option<(SyncSender<()>, Receiver<()>)>> =
        std::sync::Mutex::new(None);
    type Returned = (Surface<'static>, Result<(Player, Exit), String>);
    pub(crate) struct Worker {
        stop: SyncSender<()>,
        cancelled: Arc<AtomicBool>,
        returned: Receiver<Returned>,
        thread: JoinHandle<()>,
        stopping: bool,
    }

    // Preserve the player, including its first presentation instant, when
    // a window transition only invalidates the surface configuration.
    fn run<S, P>(
        surface: S,
        mut player: P,
        play: impl FnOnce(&S, &mut P) -> Result<Exit, crate::Error>,
    ) -> (S, Result<(P, Exit), String>) {
        let result = guard(|| play(&surface, &mut player));
        let reason = match &result {
            Ok(Exit::Stopped) => "stopped",
            Ok(Exit::Dropped) => "dropped",
            Ok(Exit::Outdated) => "outdated",
            Ok(Exit::Lost) => "lost",
            Err(_) => "error",
        };
        eprintln!("amper:intro worker-exit {reason}");
        (
            surface,
            result
                .map(|exit| (player, exit))
                .map_err(|error| error.to_string()),
        )
    }

    /// `present` tells whether it presented the image.
    fn acquired(
        current: CurrentSurfaceTexture,
        present: impl FnOnce(SurfaceTexture) -> Result<bool, crate::Error>,
    ) -> Result<Option<Exit>, crate::Error> {
        match current {
            CurrentSurfaceTexture::Success(image) => {
                if !present(image)? {
                    return Ok(Some(Exit::Dropped));
                }
            }
            CurrentSurfaceTexture::Suboptimal(image) => {
                present(image)?;
                return Ok(Some(Exit::Outdated));
            }
            CurrentSurfaceTexture::Outdated => return Ok(Some(Exit::Outdated)),
            CurrentSurfaceTexture::Lost => return Ok(Some(Exit::Lost)),
            CurrentSurfaceTexture::Timeout | CurrentSurfaceTexture::Occluded => (),
            CurrentSurfaceTexture::Validation => {
                return Err("intro surface validation failed".into());
            }
        }
        Ok(None)
    }

    /// The stop came while the worker waited for `current`, which is dropped now.
    fn stopped_with(current: &CurrentSurfaceTexture) -> Exit {
        match current {
            CurrentSurfaceTexture::Success(_) | CurrentSurfaceTexture::Suboptimal(_) => {
                Exit::Dropped
            }
            _ => Exit::Stopped,
        }
    }

    impl Worker {
        pub(crate) fn spawn(
            surface: &mut Option<Surface<'static>>,
            player: Player,
            gpu: &GpuDevice,
        ) -> Result<Self, crate::Error> {
            let gpu = gpu.clone();
            let (stop, signal) = mpsc::sync_channel(1);
            let (send, returned) = mpsc::sync_channel(1);
            // Transfer only after thread creation succeeds.
            let (give, take) = mpsc::sync_channel::<Surface<'static>>(1);
            let cancelled = Arc::new(AtomicBool::new(false));
            let cancel = cancelled.clone();
            let thread = std::thread::Builder::new()
                .name("amper-intro".into())
                .spawn(move || {
                    let Ok(surface) = take.recv() else { return };
                    let result = run(surface, player, |surface, player| {
                        let frame = Duration::from_nanos(16_666_667);
                        let mut next = player.start.unwrap_or_else(Instant::now) + frame;
                        let revoked = || cancel.load(Ordering::Acquire);
                        loop {
                            if revoked()
                                || !matches!(
                                    signal.recv_timeout(
                                        next.saturating_duration_since(Instant::now())
                                    ),
                                    Err(mpsc::RecvTimeoutError::Timeout)
                                )
                            {
                                break;
                            }
                            #[cfg(feature = "capture")]
                            if let Some(rec) = &player.recording
                                && rec.done()?
                            {
                                break;
                            }
                            if revoked() {
                                break;
                            }
                            let current = surface.get_current_texture();
                            #[cfg(all(test, target_os = "linux", feature = "intro"))]
                            if let Some((acquired, go)) = BETWEEN.lock().unwrap().take() {
                                acquired.send(()).unwrap();
                                go.recv_timeout(Duration::from_secs(10)).unwrap();
                            }
                            if revoked() || signal.try_recv() != Err(mpsc::TryRecvError::Empty) {
                                return Ok(stopped_with(&current));
                            }
                            if let Some(exit) =
                                acquired(current, |image| player.present(&gpu, image, revoked))?
                            {
                                return Ok(exit);
                            }
                            #[cfg(feature = "capture")]
                            let fixed = player.recording.is_some();
                            #[cfg(not(feature = "capture"))]
                            let fixed = false;
                            let period = if !fixed && player.elapsed() >= 2.6 {
                                frame * 2
                            } else {
                                frame
                            };
                            next = (next + period).max(Instant::now());
                        }
                        Ok(Exit::Stopped)
                    });
                    let _ = send.send(result);
                })?;
            if let Err(error) = give.send(surface.take().ok_or("intro has no surface")?) {
                *surface = Some(error.0);
                return Err("intro thread unavailable".into());
            }
            Ok(Self {
                stop,
                cancelled,
                returned,
                thread,
                stopping: false,
            })
        }

        // wgpu owns the acquire timeout. Revoke late frames at the boundary
        // of every driver call, and never reuse a surface without an acknowledgement.
        pub(crate) fn finish(
            &mut self,
            suspend: bool,
            recording: bool,
        ) -> Result<Option<Returned>, crate::Error> {
            if suspend {
                self.cancelled.store(true, Ordering::Release);
            }
            let _ = self.stop.try_send(());
            let wait = if suspend || (!recording && !self.stopping) {
                Duration::from_millis(64)
            } else {
                Duration::ZERO
            };
            self.stopping = true;
            match self.returned.recv_timeout(wait) {
                Ok(pair) => Ok(Some(pair)),
                // Keep the receiver and the exclusive loan intact. Later frames
                // poll for acknowledgement without blocking the event loop.
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(error) => Err(error.into()),
            }
        }

        #[cfg(all(test, target_os = "linux", feature = "intro"))]
        pub(crate) fn stalled(
            surface: Surface<'static>,
            player: Player,
            exit: Exit,
        ) -> (Self, SyncSender<()>, Receiver<()>) {
            let (stop, _signal) = mpsc::sync_channel(1);
            let (send, returned) = mpsc::sync_channel(1);
            let (release, held) = mpsc::sync_channel(1);
            let (ack, done) = mpsc::sync_channel(1);
            let cancelled = Arc::new(AtomicBool::new(false));
            let revoked = cancelled.clone();
            let thread = std::thread::spawn(move || {
                held.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(revoked.load(Ordering::Acquire));
                let _ = send.send((surface, Ok((player, exit))));
                let _ = ack.send(());
            });
            (
                Self {
                    stop,
                    returned,
                    thread,
                    cancelled,
                    stopping: false,
                },
                release,
                done,
            )
        }
        pub(crate) fn retired(&self) -> bool {
            self.thread.is_finished()
        }
    }
    impl Drop for Worker {
        fn drop(&mut self) {
            self.cancelled.store(true, Ordering::Release);
            let _ = self.stop.try_send(());
        }
    }
    #[test]
    fn early_outdated_and_loss_keep_the_original_timeline() {
        for (current, exit) in [
            (CurrentSurfaceTexture::Outdated, Exit::Outdated),
            (CurrentSurfaceTexture::Lost, Exit::Lost),
        ] {
            let (surface, result) = run(42, Timeline::default(), |_, timeline| {
                assert_eq!(timeline.sample(0.4), [1., 1.]);
                Ok(acquired(current, |_| panic!("no drawable"))?.unwrap())
            });
            let (mut timeline, reason) = result.unwrap();
            assert_eq!((surface, reason), (42, exit));
            timeline.ready = Some(0.93);
            assert_eq!(timeline.sample(2.1), [1., 1.]);
            assert_eq!(timeline.sample(2.6), [0., 0.]);
        }
    }

    #[test]
    fn present_failure_returns_surface_without_player() {
        let (surface, result) = run(42, (), |_, _| Err("injected present failure".into()));
        assert_eq!(surface, 42);
        assert_eq!(result.unwrap_err(), "injected present failure");
    }
}
use crate::audio::{Audio, Bus, Emit, VoiceHandle};
#[cfg(all(test, target_os = "linux", feature = "intro"))]
pub(crate) use native::BETWEEN;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use native::{Exit, Worker};
pub(crate) fn audible(master: f32, ui: f32, muted: bool) -> bool {
    !muted && master * ui > 0.
}
pub(crate) fn prepare(
    audio: &mut Audio,
    muted: bool,
) -> Result<Option<crate::audio::SoundId>, crate::Error> {
    if !audible(
        audio.bus_volume(Bus::Master),
        audio.bus_volume(Bus::Ui),
        muted,
    ) {
        return Ok(None);
    }
    let bank = crate::DataPath::from_bytes(
        "intro.json",
        br#"{"amperhall.intro":{"files":["sting.ogg"],"bus":"ui"}}"#.as_slice(),
        0,
    );
    guard(|| audio.load_bank_shared(&bank, |_| Ok(STING.into())))?;
    Ok(audio.sound("amperhall.intro"))
}

pub(crate) fn play(
    audio: &mut Audio,
    sound: Option<crate::audio::SoundId>,
) -> Result<Option<VoiceHandle>, crate::Error> {
    let Some(sound) = sound else { return Ok(None) };
    let result = guard(|| Ok(audio.play(sound, Emit::Ui, &Default::default())));
    audio.release_media(sound);
    result
}

#[cfg(all(test, feature = "intro"))]
mod tests {
    use super::*;
    #[test]
    fn normal_early_and_once_per_launch() {
        assert_eq!(crate::app::AppConfig::default().intro, Intro::None);
        let timeline = Timeline {
            ready: Some(0.2),
            skip: None,
        };
        assert_eq!(timeline.sample(0.), [1., 1.]);
        assert_eq!(timeline.sample(2.15), [1., 1.]);
        assert!((timeline.sample(2.285)[0] - 0.5).abs() < 0.001);
        assert_eq!(timeline.sample(2.42)[0], 0.);
        for t in [2.61, 5., 500.] {
            assert_eq!(timeline.sample(t), [0., 0.]);
        }
    }
    #[test]
    fn late_game_keeps_the_logo() {
        let timeline = Timeline {
            ready: Some(15.),
            skip: None,
        };
        for t in [2.15, 2.42, 2.61, 10., 15.] {
            assert_eq!(timeline.sample(t), [1., 1.]);
        }
        // Without a game there is no end to it.
        assert_eq!(Timeline::default().sample(600.), [1., 1.]);
        assert_eq!(timeline.cue(3.), 0.);
        assert!((timeline.cue(3.09) - 0.5).abs() < 0.001);
        assert_eq!(timeline.cue(15.), 1.);
        assert!((timeline.cue(15.1) - 0.5).abs() < 0.001);
        assert_eq!(timeline.cue(15.21), 0.);
        assert!((timeline.sample(15.135)[0] - 0.5).abs() < 0.001);
        assert_eq!(timeline.sample(15.46), [0., 0.]);
    }
    #[test]
    fn skip_before_or_after_ready() {
        for (ready, skip) in [(0.1, 1.), (1., 0.1)] {
            let timeline = Timeline {
                ready: Some(ready),
                skip: Some(skip),
            };
            assert_eq!(timeline.sample(1.), [1., 1.]);
            assert!((timeline.sample(1.075)[0] - 0.5).abs() < 0.001);
            assert_eq!(timeline.sample(1.15)[0], 0.);
            assert_eq!(timeline.sample(1.31), [0., 0.]);
        }
    }

    #[test]
    fn no_empty_frame_between_the_logo_and_the_game() {
        for ready in [0., 1.5, 2.1, 2.28, 2.45, 2.99, 3.08, 6.] {
            for skip in [
                None,
                Some(0.1),
                Some(2.19),
                Some(2.41),
                Some(2.53),
                Some(6.1),
            ] {
                let timeline = Timeline {
                    ready: Some(ready),
                    skip,
                };
                let mut previous = [1., 1.];
                for ms in 0..7500 {
                    let t = ms as f32 / 1000.;
                    let at = format!("ready={ready} skip={skip:?} t={t}");
                    let [art, backdrop] = timeline.sample(t);
                    assert!(art <= previous[0] && backdrop <= previous[1], "{at}");
                    // The backdrop hides the game, so without the logo there would be nothing.
                    assert!(art >= 0.2 || backdrop <= 0.95, "empty: {at}");
                    // The logo never lies on a game that can be seen well.
                    assert!(art <= 0.5 || backdrop == 1., "both: {at}");
                    if t < ready {
                        assert_eq!([art, backdrop], [1., 1.], "{at}");
                    }
                    previous = [art, backdrop];
                }
                assert_eq!(previous, [0., 0.]);
            }
        }
    }

    #[test]
    fn safe_lockup() {
        assert_eq!(layout([1920, 1080], SafeArea::ZERO)[3..], [1872., 1032.]);
        for [w, h] in [
            [1920, 1080],
            [3440, 1440],
            [5120, 1440],
            [1024, 768],
            [2532, 1170],
            [768, 1024],
            [390, 844],
            [320, 180],
            [7680, 4320],
        ] {
            let a = if w == 2532 {
                SafeArea {
                    left: 141.,
                    right: 141.,
                    bottom: 63.,
                    top: 0.,
                }
            } else {
                SafeArea::ZERO
            };
            let [x, y, s, ..] = layout([w, h], a);
            // Include the widest tracking and the outer rivets.
            assert!(x - 310. * s > a.left && x + 310. * s < w as f32 - a.right);
            assert!(y - 165. * s > a.top && y + 165. * s < h as f32 - a.bottom);
        }
    }
    #[test]
    fn atlas_has_both_contours() {
        let atlas = atlas_pixels().unwrap();
        assert!(atlas[2 * (256 * 1536 + 256)] > 128);
        assert!(atlas[2 * (420 * 1536 + 256)] < 128);
        assert_eq!(atlas[2 * (352 * 1536 + 1472)], 255);
    }
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn volume_and_bank() {
        use crate::audio::{Audio, Bus};
        assert!(!audible(1., 1., true));
        assert!(!audible(0., 1., false));
        assert!(!audible(1., 0., false));
        let mut audio = Audio::with_capacity(2);
        audio.set_bus_volume(Bus::Master, 0.5);
        audio.set_bus_volume(Bus::Ui, 0.4);
        let sound = prepare(&mut audio, false).unwrap();
        assert!(sound.is_some());
        assert!(audio.sample_bytes() > 0);
        audio.release_media(sound.unwrap());
        assert_eq!(audio.sample_bytes(), 0);
        assert_eq!(
            audio.bus_volume(Bus::Master) * audio.bus_volume(Bus::Ui),
            0.2
        );
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn intro_pixels() -> Result<(), crate::Error> {
        use crate::{capture::readback::Staging, shell::gpu::extent};
        let mut desc = InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = Backends::VULKAN;
        let gpu = pollster::block_on(GpuDevice::new(&Instance::new(desc), None, true))?;
        let format = TextureFormat::Rgba8UnormSrgb;
        let art = Art::new(&gpu.device, &gpu.queue, format)?;
        gpu.health.check()?;
        for size in [[640, 360], [360, 640], [1920, 1080]] {
            let tex = gpu.device.create_texture(&TextureDescriptor {
                label: None,
                size: extent(size),
                dimension: TextureDimension::D2,
                format,
                mip_level_count: 1,
                sample_count: 1,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let mut copy = Staging::new(&gpu.device, size)?;
            let center = layout(size, SafeArea::ZERO);
            let mut background = Vec::new();
            for t in [0., 0.6, 50. / 60., 51. / 60., 0.95, 1.8] {
                art.draw(
                    &gpu.device,
                    &gpu.queue,
                    &tex.create_view(&Default::default()),
                    center,
                    [t, 1., 1., 0.],
                    false,
                );
                copy.submit(&gpu, &tex);
                let image = copy.read(&gpu)?;
                if t == 0. {
                    assert!(
                        image
                            .rgba
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .all(|p| *p == [18, 15, 14, 255])
                    );
                } else {
                    if (0.83..0.86).contains(&t) {
                        // Check inside the crown, well below the flare.
                        let [x, y, s, ..] = center;
                        let index = (y - 128. * s) as usize * size[0] as usize + x as usize;
                        let red = image.rgba[index * 4];
                        if t < 0.85 {
                            assert!(red < 160, "premature join {red}");
                        } else {
                            assert!(red > 220, "open weld {red}");
                        }
                    }
                    if t == 0.95 {
                        background.clone_from(&image.rgba);
                        continue;
                    }
                    if t > 1.6 {
                        if size == [1920, 1080] {
                            // Compare the eight gaps and the strip above the rule to the
                            // pre-lettering halo. Allow for its slight dimming and dither.
                            let check = |x: usize, y: usize| {
                                let i = (y * 1920 + x) * 4;
                                assert!(
                                    image.rgba[i].abs_diff(background[i]) <= 4,
                                    "stray ink at {x},{y}"
                                );
                            };
                            for mid in [752, 825, 882, 937, 998, 1063, 1125, 1177] {
                                for x in mid - 5..mid + 5 {
                                    for y in 596..667 {
                                        check(x, y);
                                    }
                                }
                            }
                            for x in 697..1223 {
                                for y in 667..693 {
                                    check(x, y);
                                }
                            }
                        }
                        // Project the text band onto X. Every capital should form
                        // its own island, with a dark gap before the next.
                        let [cx, cy, s, ..] = center;
                        let pixel = |x: usize, y: usize| image.rgba[(y * size[0] as usize + x) * 4];
                        let mut visible = false;
                        let mut letters = 0;
                        for x in 0..size[0] as usize {
                            let ink = ((cy + 60. * s) as usize..(cy + 120. * s) as usize)
                                .any(|y| pixel(x, y) > 150);
                            letters += usize::from(ink && !visible);
                            visible = ink;
                        }
                        assert_eq!(letters, 9);
                        let y = (cy - 156. * s) as usize;
                        assert!(pixel(cx as usize, y) < 55);
                    }
                    let rows = image.rgba.chunks_exact(size[0] as usize * 4);
                    let bright = |row: &[u8]| row.as_chunks::<4>().0.iter().any(|p| p[0] > 175);
                    assert!(rows.clone().take(size[1] as usize / 2).any(bright));
                    assert_eq!(
                        rows.skip((center[1] + 40. * center[2]) as usize)
                            .any(bright),
                        t > 1.6
                    );
                }
            }
            // A game that takes long: the mark in the corner stands beside the whole logo.
            let [x, y] = [center[3] as usize, center[4] as usize];
            let mut frame = |cue| -> Result<[bool; 2], crate::Error> {
                let view = tex.create_view(&Default::default());
                art.draw(
                    &gpu.device,
                    &gpu.queue,
                    &view,
                    center,
                    [3.18, 1., 1., cue],
                    false,
                );
                copy.submit(&gpu, &tex);
                let image = copy.read(&gpu)?;
                let mark = image.rgba[(y * size[0] as usize + x) * 4] > 175;
                let rows = image.rgba.chunks_exact(size[0] as usize * 4);
                let logo = rows
                    .take(size[1] as usize * 3 / 4)
                    .any(|row| row.as_chunks::<4>().0.iter().any(|p| p[0] > 175));
                Ok([logo, mark])
            };
            assert_eq!(frame(0.)?, [true, false]);
            assert_eq!(frame(1.)?, [true, true]);
        }
        Ok(())
    }
}
