//! Material programs built on other threads while the first scene is already on screen.
//!
//! [`RenderSetup::warm_first`](crate::RenderSetup::warm_first) names the models the first scene
//! needs. Their programs are the warm-up's own; every other program waits here. A few at a time
//! leave the renderer, get their pipelines on threads and come back between two frames, whole:
//! until then the renderer counts them as missing ([`Renderer::model_waits`]).

use std::thread::JoinHandle;

use super::*;
use crate::geometry::PendingProgram;

/// Programs with pipelines to build that leave the renderer together. Few, so that what a
/// loading screen asks for is soon next.
const TOGETHER: usize = 16;

/// Programs that leave together at most, those that share every pipeline included.
const TOGETHER_SHARED: usize = 128;

#[derive(Default)]
pub(super) struct Later {
    /// Programs no thread has yet, the next first.
    queue: VecDeque<usize>,
    /// Every program that is not ready, those of `job` included.
    left: BTreeSet<usize>,
    /// Those the game waits for. They are at the front of `queue`.
    wanted: BTreeSet<usize>,
    // Dropping the renderer leaves the thread to finish by itself, like the start-up thread:
    // closing the window must not wait for a driver.
    job: Option<Job>,
    /// Ready programs whose new pipelines still need their hidden first draw, because a frame
    /// took them from the threads.
    undrawn: Vec<usize>,
}

struct Job {
    programs: Vec<usize>,
    /// Those of `programs` with a pipeline that nothing else had built.
    fresh: Vec<usize>,
    thread: JoinHandle<Vec<PendingProgram>>,
}

impl Later {
    /// Queues the material programs that finish behind the first scene, in this order.
    pub fn new(programs: impl Iterator<Item = usize>) -> Self {
        let queue: VecDeque<_> = programs.collect();
        Self {
            left: queue.iter().copied().collect(),
            queue,
            ..Self::default()
        }
    }

    /// How many programs are not finished yet.
    pub fn len(&self) -> usize {
        self.left.len()
    }

    /// Takes the programs in `chosen` out, unless a thread has them.
    fn remove(&mut self, chosen: &BTreeSet<usize>) -> Vec<usize> {
        let (taken, queue): (Vec<_>, Vec<_>) = self
            .queue
            .drain(..)
            .partition(|program| chosen.contains(program));
        self.queue = queue.into();
        self.finished(&taken);
        taken
    }

    fn finished(&mut self, programs: &[usize]) {
        for program in programs {
            self.left.remove(program);
            self.wanted.remove(program);
        }
    }

    /// Puts what the game waits for first. Both groups keep their order.
    fn want(&mut self, mut wanted: BTreeSet<usize>) {
        wanted.retain(|program| self.left.contains(program));
        if wanted == self.wanted {
            return;
        }
        let (mut queue, rest): (VecDeque<_>, VecDeque<_>) = self
            .queue
            .drain(..)
            .partition(|program| wanted.contains(program));
        queue.extend(rest);
        self.queue = queue;
        self.wanted = wanted;
    }

    /// The programs that leave next. A wanted one does not wait for others in its company.
    fn next(&mut self, unbuilt: &BTreeSet<usize>) -> Vec<usize> {
        let mut programs = Vec::new();
        let mut building = 0;
        let wanted = self
            .queue
            .front()
            .is_some_and(|program| self.wanted.contains(program));
        while let Some(&program) = self.queue.front() {
            if building == TOGETHER
                || programs.len() == TOGETHER_SHARED
                || self.wanted.contains(&program) != wanted
            {
                break;
            }
            self.queue.pop_front();
            building += usize::from(unbuilt.contains(&program));
            programs.push(program);
        }
        programs
    }
}

impl Renderer {
    /// Goes on with the material programs behind the first scene: takes those the threads have
    /// finished, draws each new pipeline once in a small picture nobody sees, and hands the
    /// threads the next few. Call it between two frames, with nothing recorded and not
    /// submitted. It waits for nothing, and does nothing before the first scene's own programs
    /// are drawn or once every program is ready.
    pub fn prepare_later(&mut self, gpu: &GpuCx<'_>) {
        amper_client_core::heap_scope!(Render);
        let Some(pending) = &self.pending_warmup else {
            return;
        };
        if pending.next < pending.order.len() {
            return;
        }
        if let Some(job) = &pending.later.job {
            if !job.thread.is_finished() {
                return;
            }
            self.take_job(gpu, true);
        } else if !pending.later.undrawn.is_empty() {
            self.draw_undrawn(gpu, &[]);
        }
        self.start_job(gpu);
    }

    /// Puts the materials of these models before all others that are not ready, in place of the
    /// models named before. Ready ones cost nothing.
    pub fn want_models(&mut self, ids: &[ModelId]) {
        if self.pending_warmup.is_none() {
            return;
        }
        let programs = self.programs_of(ids);
        if let Some(pending) = &mut self.pending_warmup {
            pending.later.want(programs);
        }
    }

    /// Adds the materials of these models to those the first scene waits for. Call it before the
    /// first [`prepare_step`](Self::prepare_step).
    pub fn warm_with_first(&mut self, ids: &[ModelId]) {
        let programs = self.programs_of(ids);
        if let Some(pending) = &mut self.pending_warmup {
            let programs = pending.later.remove(&programs);
            pending.order.extend(programs);
        }
    }

    /// Whether a material of this model is not ready, one the first scene waits for included.
    /// Drawing the model then waits for it.
    pub fn model_waits(&self, id: ModelId) -> bool {
        self.pending_warmup.as_ref().is_some_and(|pending| {
            let first = &pending.order[pending.next..];
            self.programs_drawn_by(id)
                .any(|program| pending.later.left.contains(&program) || first.contains(&program))
        })
    }

    /// The models with a material of their own that is not ready, and the copies of such models.
    pub fn waiting_models(&self) -> impl Iterator<Item = ModelId> + '_ {
        self.custom
            .keys()
            .chain(&self.model_copies)
            .map(|&id| ModelId(id))
            .filter(|&id| self.model_waits(id))
    }

    /// Material programs that are not ready: what the first scene waits for, and the rest. One
    /// that a frame needed early counts until [`prepare_later`](Self::prepare_later) is done
    /// with it.
    pub fn programs_left(&self) -> usize {
        self.pending_warmup.as_ref().map_or(0, |pending| {
            pending.order.len() - pending.next + pending.later.len() + pending.later.undrawn.len()
        })
    }

    /// The programs a warm-up starts with, and those that follow behind the scene.
    pub(super) fn split_warmup(&self, warmup: Warmup, first: &[ModelId]) -> (Vec<usize>, Later) {
        let all = 0..self.programs.len();
        if warmup == Warmup::Now || first.is_empty() {
            return (all.collect(), Later::default());
        }
        let first = self.programs_of(first);
        // Only a program that waits for its check can be built away from the renderer. Any model
        // without a material of its own draws with the stock ones.
        let later: BTreeSet<_> = self
            .pending_programs
            .iter()
            .map(|pending| pending.index)
            .filter(|program| *program >= self.stock_programs && !first.contains(program))
            .collect();
        (
            all.filter(|program| !later.contains(program)).collect(),
            Later::new(later.into_iter()),
        )
    }

    fn programs_of(&self, ids: &[ModelId]) -> BTreeSet<usize> {
        ids.iter()
            .flat_map(|&id| self.programs_drawn_by(id))
            .collect()
    }

    /// A copy made by [`copy_model`](Self::copy_model) has no material registered under its ID.
    /// Its primitives name the programs of the model it came from.
    fn programs_drawn_by(&self, id: ModelId) -> impl Iterator<Item = usize> + '_ {
        let copy = self
            .model_copies
            .contains(&id.0)
            .then(|| self.models.get(&id.0))
            .flatten();
        let registered = if copy.is_some() {
            0..0
        } else {
            model_programs(self.custom.get(&id.0), self.stock_programs, |i| {
                self.programs[i].variants
            })
        };
        copy.into_iter()
            .flat_map(|(_, model)| &model.meshes)
            .flat_map(|mesh| &mesh.primitives)
            .map(|part| part.program)
            .chain(registered)
    }

    /// Finishes the materials this scene draws, if any is not ready: a complete picture late,
    /// never one with a stock material or a part missing. A game that asks for its models before
    /// it draws them never waits here.
    pub(super) fn finish_drawn(&mut self, gpu: &GpuCx<'_>, scene: &Scene) {
        let Some(pending) = self.pending_warmup.as_ref().filter(|_| !self.warming) else {
            return;
        };
        let mut ids: BTreeSet<u32> = scene
            .instances
            .iter()
            .filter(|draw| draw.occlusion != crate::OcclusionMode::OccluderOnly)
            .map(|draw| draw.model.0)
            .chain(scene.multimeshes.iter().map(|entry| entry.model.0))
            .collect();
        if let Some(world) = scene.world.and_then(|id| self.worlds.get(&(id.0 as usize))) {
            ids.extend(world.meshes.iter().map(|(id, ..)| id.0));
        }
        let ids: Vec<_> = ids.into_iter().map(ModelId).collect();
        let mut drawn = self.programs_of(&ids);
        let in_job = pending
            .later
            .job
            .as_ref()
            .is_some_and(|job| job.programs.iter().any(|program| drawn.contains(program)));
        let held: BTreeSet<_> = self.pending_programs.iter().map(|p| p.index).collect();
        drawn.retain(|program| held.contains(program) || pending.later.left.contains(program));
        if drawn.is_empty() {
            return;
        }
        let started = Instant::now();
        if in_job {
            // An encoder may be open, so nothing is drawn here.
            self.take_job(gpu, false);
        }
        let programs = self
            .pending_warmup
            .as_mut()
            .map_or_else(Vec::new, |pending| pending.later.remove(&drawn));
        self.finish_programs(gpu, &drawn);
        self.end_later(&programs, 0);
        log::warn!(
            "{} materials were drawn before their pipelines were ready, the frame waited {:.1} ms",
            drawn.len(),
            started.elapsed().as_secs_f64() * 1000.0
        );
    }

    /// Builds what these programs still lack and puts them in their places.
    fn finish_programs(&mut self, gpu: &GpuCx<'_>, programs: &BTreeSet<usize>) {
        self.resolve_programs(gpu, programs);
        // What is left: the stock program of a material that was just rejected.
        self.finish_pipelines(gpu, programs);
    }

    fn end_later(&mut self, programs: &[usize], draws: usize) {
        let Some(pending) = &mut self.pending_warmup else {
            return;
        };
        pending.draws += draws;
        pending.later.finished(programs);
        if pending.next == pending.order.len()
            && pending.later.left.is_empty()
            && pending.later.undrawn.is_empty()
        {
            self.warmup = Some((pending.draws, pending.started.elapsed()));
            self.pending_warmup = None;
        }
    }

    /// Waits for the threads if they are not finished, and takes their programs. Without `draw`
    /// the next [`prepare_later`](Self::prepare_later) draws their pipelines.
    fn take_job(&mut self, gpu: &GpuCx<'_>, draw: bool) {
        let Some(job) = self
            .pending_warmup
            .as_mut()
            .and_then(|pending| pending.later.job.take())
        else {
            return;
        };
        match job.thread.join() {
            Ok(built) => self.pending_programs.extend(built),
            Err(panic) => std::panic::resume_unwind(panic),
        }
        if let Some(pending) = &mut self.pending_warmup {
            pending.later.undrawn.extend(job.fresh);
        }
        self.finish_programs(gpu, &job.programs.iter().copied().collect());
        if draw {
            self.draw_undrawn(gpu, &job.programs);
        } else {
            self.end_later(&job.programs, 0);
        }
    }

    /// Draws every pipeline that waits for it once, and counts `programs` as ready.
    fn draw_undrawn(&mut self, gpu: &GpuCx<'_>, programs: &[usize]) {
        let undrawn = self
            .pending_warmup
            .as_mut()
            .map_or_else(Vec::new, |pending| {
                std::mem::take(&mut pending.later.undrawn)
            });
        let drawn = if undrawn.is_empty() {
            Ok(0)
        } else {
            self.draw_warm_batch(gpu, self.output, &undrawn, false)
        };
        // The pipelines are there without it.
        let draws = drawn.unwrap_or_else(|error| {
            log::warn!("could not draw new pipelines once: {error}");
            0
        });
        self.end_later(programs, draws);
    }

    fn start_job(&mut self, gpu: &GpuCx<'_>) {
        let Some(pending) = &mut self.pending_warmup else {
            return;
        };
        let unbuilt: BTreeSet<_> = self
            .pending_programs
            .iter()
            .filter(|pending| !pending.program.is_built())
            .map(|pending| pending.index)
            .collect();
        let programs = pending.later.next(&unbuilt);
        let Some(first) = programs.first() else {
            return;
        };
        // A loading screen has the machine to itself. A scene in motion keeps half of it.
        let workers = crate::pipeline_stats::warmup_threads(gpu.device);
        let workers = if pending.later.wanted.contains(first) {
            workers
        } else {
            workers.div_ceil(2)
        };
        let fresh: Vec<_> = programs
            .iter()
            .copied()
            .filter(|program| unbuilt.contains(program))
            .collect();
        let chosen: BTreeSet<_> = programs.iter().copied().collect();
        let (mut taken, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_programs)
            .into_iter()
            .partition(|pending| chosen.contains(&pending.index));
        self.pending_programs = kept;
        let (device, queue) = (gpu.device.clone(), gpu.queue.clone());
        let (collector, cache) = (self.collector.clone(), gpu.cache.cloned());
        let (format, on_use) = (self.format.clone(), self.variants_on_use);
        // Handed over once the thread runs, so a system that refuses one loses nothing.
        let (send, receive) = std::sync::mpsc::channel::<Vec<PendingProgram>>();
        let thread = std::thread::Builder::new()
            .name("later pipelines".into())
            .spawn(move || {
                let mut taken = receive.recv().unwrap_or_default();
                let gpu = GpuCx {
                    collector,
                    device: &device,
                    queue: &queue,
                    cache: cache.as_ref(),
                    token: None,
                };
                let mut pending: Vec<_> = taken.iter_mut().collect();
                crate::pipeline_stats::beside_frames(true, || {
                    crate::geometry::prepare_programs(
                        &gpu,
                        &format,
                        &mut pending,
                        &[],
                        on_use,
                        workers,
                    );
                });
                taken
            });
        match thread {
            Ok(thread) => {
                let _ = send.send(taken);
                pending.later.job = Some(Job {
                    programs,
                    fresh,
                    thread,
                });
            }
            Err(error) => {
                log::warn!("could not start a pipeline thread: {error}");
                self.pending_programs.append(&mut taken);
                pending.later.undrawn.extend(fresh);
                self.finish_programs(gpu, &chosen);
                self.draw_undrawn(gpu, &programs);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_game_waits_for_leaves_first_and_alone() {
        let mut later = Later::new(3..60);
        let unbuilt = (0..60).collect();
        assert_eq!(later.next(&unbuilt), (3..19).collect::<Vec<_>>());

        // 5 is on its way already, 1 was never missing.
        later.want(BTreeSet::from([1, 5, 40, 50]));
        assert_eq!(later.next(&unbuilt), [40, 50]);
        assert_eq!(later.next(&unbuilt), (19..35).collect::<Vec<_>>());
        assert_eq!(later.len(), 57, "none is ready before it comes back");
        later.finished(&[5, 40, 50]);
        assert!(later.wanted.is_empty());
        assert_eq!(later.len(), 54);
    }

    #[test]
    fn no_program_is_lost_or_built_twice() {
        let mut later = Later::new(0..200);
        // Most share their pipelines with an earlier one.
        let unbuilt = (0..200).filter(|program| program % 9 == 0).collect();
        let mut seen = Vec::new();
        for round in 0.. {
            later.want([(round * 37) % 200, (round * 61) % 200].into());
            let next = later.next(&unbuilt);
            if next.is_empty() {
                break;
            }
            seen.extend(next);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn a_program_taken_out_does_not_come_again() {
        let mut later = Later::new(0..6);
        assert_eq!(later.remove(&BTreeSet::from([4, 1, 9])), [1, 4]);
        assert_eq!(later.next(&BTreeSet::new()), [0, 2, 3, 5]);
        assert_eq!(later.len(), 4);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod gpu_tests {
    use super::*;
    use crate::pipeline_stats::PipelineCollector;

    const MODELS: [ModelId; 3] = [ModelId(1), ModelId(2), ModelId(3)];

    /// A renderer with three game materials behind its first scene, which is drawn already.
    fn behind(gpu: &GpuCx<'_>, first: &[ModelId]) -> Result<Renderer, Error> {
        behind_with(gpu, first, |setup| setup.prewarm(&[]))
    }

    fn behind_with(
        gpu: &GpuCx<'_>,
        first: &[ModelId],
        configure: impl FnOnce(&mut RenderSetup),
    ) -> Result<Renderer, Error> {
        let mut setup = RenderSetup {
            preset: Preset::Medium,
            ..Default::default()
        };
        for (id, red) in MODELS.into_iter().zip([0.25, 0.5, 0.75]) {
            setup.register_model(id, crate::primitives::plane());
            setup.set_material_module(id, crate::primitives::unlit_material([red, 0., 0.]));
        }
        assert_eq!(setup.material_models().collect::<Vec<_>>(), MODELS);
        configure(&mut setup);
        setup.warm_first(first);
        let mut renderer = Renderer::new_with_warmup(
            gpu,
            TextureFormat::Rgba8Unorm,
            Preset::Medium,
            &setup,
            None,
            PipelineCollector::default(),
            Warmup::Batched,
        )?;
        assert!(MODELS.iter().all(|&id| renderer.model_waits(id)));
        let step = renderer.prepare_step(gpu, usize::MAX).expect("a warm-up");
        assert_eq!(step.done, step.total);
        let left = renderer.programs_left();
        renderer.prepare_later(gpu);
        assert_eq!(
            renderer.programs_left(),
            left,
            "the first scene is not drawn"
        );
        assert!(renderer.warm_step(gpu, usize::MAX)?.is_none());
        assert_eq!(renderer.warmup_waiting(), 0);
        Ok(renderer)
    }

    fn has_own_material(renderer: &Renderer, id: ModelId) -> bool {
        renderer.programs[renderer.custom[&id.0].program.unwrap()]
            .pipelines
            .iter()
            .any(|pipeline| pipeline.state.fragment == Some("primitive_unlit"))
    }

    /// Lets the threads work until `done`, and checks each frame that a model counts as ready
    /// exactly when it has its own material.
    fn frames_until(
        renderer: &mut Renderer,
        gpu: &GpuCx<'_>,
        mut done: impl FnMut(&Renderer) -> bool,
    ) {
        // wall-clock: hang guard for the threads.
        let start = Instant::now();
        while !done(renderer) {
            assert!(start.elapsed().as_secs() < 60);
            // wall-clock: poll backoff while the threads build materials.
            std::thread::sleep(std::time::Duration::from_millis(1));
            renderer.prepare_later(gpu);
            for id in MODELS {
                assert_ne!(renderer.model_waits(id), has_own_material(renderer, id));
            }
        }
    }

    fn draw(renderer: &mut Renderer, gpu: &GpuCx<'_>, id: ModelId) -> Result<usize, Error> {
        let mut scene = Scene::default();
        scene.mesh(id, glam::Affine3A::IDENTITY, &crate::Look::default());
        let mut target = renderer.create_target(gpu, [32; 2])?;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let draws = renderer.encode_target(
            gpu,
            &mut encoder,
            &mut target,
            &TargetFrame {
                view: TargetView {
                    view: Mat4::IDENTITY,
                    projection: Mat4::IDENTITY,
                    eye: Vec3::ZERO,
                    clear: Color::TRANSPARENT,
                    lighting: None,
                },
                time: Default::default(),
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
            },
            &Assets::default(),
        )?;
        gpu.queue.submit([encoder.finish()]);
        Ok(draws)
    }

    #[test]
    fn the_scene_opens_with_its_own_materials_and_the_rest_follows() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let whole = behind(&gpu, &[])?;
        assert_eq!(whole.programs_left(), 0);
        assert!(whole.pipeline_warmup().is_some());

        let mut renderer = behind(&gpu, &MODELS[..1])?;
        assert_eq!(
            MODELS.map(|id| renderer.model_waits(id)),
            [false, true, true]
        );
        assert_eq!(renderer.waiting_models().collect::<Vec<_>>(), MODELS[1..]);
        assert_eq!(renderer.programs_left(), 2);
        assert!(renderer.pipeline_warmup().is_none());
        assert!(renderer.pipeline_counts().materials < whole.pipeline_counts().materials);

        frames_until(&mut renderer, &gpu, |renderer| {
            renderer.programs_left() == 0
        });
        assert!(renderer.pipeline_warmup().is_some());
        assert_eq!(renderer.pipeline_counts(), whole.pipeline_counts());
        Ok(())
    }

    /// Acts as a browser whose driver is still compiling until the value is dropped.
    struct SlowBrowser;

    impl SlowBrowser {
        fn new() -> Self {
            crate::pipeline_stats::PRETEND_BROWSER.set(true);
            Self::compiling(usize::MAX);
            Self
        }

        /// Lets this many of the next polls find their pipeline unfinished.
        fn compiling(polls: usize) {
            crate::pipeline_stats::PRETEND_COMPILING.set(polls);
        }
    }

    impl Drop for SlowBrowser {
        fn drop(&mut self) {
            crate::pipeline_stats::PRETEND_BROWSER.set(false);
            Self::compiling(0);
        }
    }

    /// A renderer that creates everything at startup, for one material with two pipelines.
    fn eager(gpu: &GpuCx<'_>, second_fragment: &'static str) -> Result<Renderer, Error> {
        let mut setup = RenderSetup {
            preset: Preset::Medium,
            ..Default::default()
        };
        setup.pipelines_on_demand(false);
        setup.register_model(MODELS[0], crate::primitives::plane());
        let mut material = crate::primitives::unlit_material([0.5, 0., 0.]);
        let mut second = material.passes[0].clone();
        second.cull = Some(Face::Back);
        second.fragment = Some(second_fragment);
        material.passes.push(second);
        setup.set_material_module(MODELS[0], material);
        Renderer::new(gpu, TextureFormat::Rgba8Unorm, Preset::Medium, &setup)
    }

    #[test]
    fn eager_browser_materials_show_stock_until_every_pipeline_is_ready() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let _browser = SlowBrowser::new();
        let mut renderer = eager(&gpu, "primitive_unlit")?;
        assert_eq!(renderer.startup_materials.len(), 2, "both are started");
        for _ in 0..3 {
            renderer.resolve_materials(&gpu);
            assert!(!has_own_material(&renderer, MODELS[0]), "stock is shown");
        }
        // The first is still compiling when the second is ready.
        SlowBrowser::compiling(1);
        renderer.resolve_materials(&gpu);
        assert!(!has_own_material(&renderer, MODELS[0]), "one is missing");
        let waiting = &renderer.pending_programs[0].program.pipelines;
        assert!(waiting[1].gpu.is_ready(), "no pipeline waits for another");

        renderer.resolve_materials(&gpu);
        assert!(has_own_material(&renderer, MODELS[0]));
        assert!(renderer.pending_programs.is_empty());
        let program = renderer.custom[&MODELS[0].0].program.unwrap();
        let pipelines = &renderer.programs[program].pipelines;
        assert!(pipelines.iter().all(|pipeline| pipeline.gpu.is_ready()));
        assert!(draw(&mut renderer, &gpu, MODELS[0])? > 0);
        Ok(())
    }

    #[test]
    fn eager_browser_materials_keep_stock_when_one_pipeline_is_rejected() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let _browser = SlowBrowser::new();
        let mut renderer = eager(&gpu, "missing_fragment")?;
        SlowBrowser::compiling(0);
        renderer.resolve_materials(&gpu);
        assert!(renderer.pending_programs.is_empty());
        assert!(!has_own_material(&renderer, MODELS[0]));
        assert!(draw(&mut renderer, &gpu, MODELS[0])? > 0);
        Ok(())
    }

    #[test]
    fn naming_the_first_models_is_enough_for_a_warm_up() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let renderer = behind_with(&gpu, &MODELS[..1], |_| ())?;
        assert_eq!(renderer.waiting_models().collect::<Vec<_>>(), MODELS[1..]);
        assert!(has_own_material(&renderer, MODELS[0]));
        Ok(())
    }

    #[test]
    fn a_game_that_shows_debug_views_has_their_pipelines_before_the_scene() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        for asked in [false, true] {
            for warmup in [Warmup::Now, Warmup::Batched] {
                let mut setup = RenderSetup {
                    preset: Preset::Medium,
                    ..Default::default()
                };
                setup.register_model(MODELS[0], crate::primitives::plane());
                let material = crate::primitives::unlit_material([0.5, 0., 0.]);
                setup.set_material_module(MODELS[0], material);
                setup.prewarm(&[]);
                if asked {
                    setup.warm_debug_views();
                }
                let mut renderer = Renderer::new_with_warmup(
                    &gpu,
                    TextureFormat::Rgba8Unorm,
                    Preset::Medium,
                    &setup,
                    None,
                    PipelineCollector::default(),
                    warmup,
                )?;
                if warmup == Warmup::Batched {
                    renderer.leave_unused_variants(true);
                    renderer.prepare_step(&gpu, usize::MAX);
                    while renderer.warm_step(&gpu, usize::MAX)?.is_some() {}
                }
                let ready = renderer.pipeline_counts().materials;
                let ctx = PipelineCtx::new(&device, &renderer.collector);
                for pipeline in renderer.programs.iter().flat_map(|p| &p.pipelines) {
                    pipeline.debug(ctx, &renderer.format);
                }
                let built = renderer.pipeline_counts().materials - ready;
                assert_eq!(built == 0, asked, "{warmup:?}: {built} built on first use");
            }
        }
        Ok(())
    }

    #[test]
    fn a_picture_nobody_sees_keeps_the_scenes_shadow_tiles() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = behind(&gpu, &[])?;
        renderer.local.owners[1] = Some((7, 0));
        let owners = renderer.local.owners;
        let output = renderer.output;
        // What the last visible frame uploaded, too.
        let uploads = [3, 5, 7];
        [
            renderer.model_uploads,
            renderer.model_upload_bytes,
            renderer.palette_upload_bytes,
        ] = uploads;
        renderer.draw_warm_batch(&gpu, output, &[0], false)?;
        assert_eq!(renderer.local.owners, owners);
        assert_eq!(
            [
                renderer.model_uploads(),
                renderer.model_upload_bytes,
                renderer.palette_upload_bytes(),
            ],
            uploads
        );
        Ok(())
    }

    #[test]
    fn a_copy_waits_for_the_material_of_its_model() -> Result<(), Error> {
        const COPY: ModelId = ModelId(90);
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        for on_a_thread in [false, true] {
            let mut renderer = behind(&gpu, &MODELS[..1])?;
            assert!(renderer.copy_model(MODELS[1], COPY));
            assert!(renderer.model_waits(COPY));
            assert!(renderer.waiting_models().any(|id| id == COPY));
            renderer.want_models(&[COPY]);
            if on_a_thread {
                renderer.prepare_later(&gpu);
            }
            assert_eq!(
                draw(&mut renderer, &gpu, COPY)?,
                2,
                "the copy and the post pass"
            );
            assert!(has_own_material(&renderer, MODELS[1]));
            assert!(!renderer.model_waits(COPY));
            assert!(
                renderer.model_waits(MODELS[2]),
                "only the copy was asked for"
            );
        }
        Ok(())
    }

    const GROUND: ModelId = ModelId(4);
    const CASTER: ModelId = ModelId(5);

    /// The main view from above: a box over a floor below a local light, and `shown` beside it.
    fn picture(
        renderer: &mut Renderer,
        gpu: &GpuCx<'_>,
        shown: &[ModelId],
        shadow: bool,
    ) -> Result<Vec<u8>, Error> {
        use glam::{Affine3A, camera::rh};
        const SIDE: u32 = 64;

        let look = crate::Look::default();
        let mut scene = Scene::default();
        scene.mesh(GROUND, Affine3A::from_scale(Vec3::splat(8.)), &look);
        scene.mesh(CASTER, Affine3A::from_translation(Vec3::Y), &look);
        for (place, &id) in shown.iter().enumerate() {
            let at = Vec3::new(place as f32 * 1.5 - 1.5, 0.2, 2.);
            scene.mesh(id, Affine3A::from_translation(at), &look);
        }
        let light = crate::PointLight {
            position: Vec3::new(1., 4., 0.),
            color: [1.; 3],
            intensity: 20.,
            radius: 12.,
        };
        let down = Vec3::new(-0.25, -1., 0.);
        if shadow {
            scene.shadowed_spot_light(7, light, down, 0.8);
        } else {
            scene.spot_light(light, down, 0.8);
        }
        let eye = Vec3::new(0., 8., 5.);
        let view = rh::view::look_at_mat4(eye, Vec3::ZERO, Vec3::Y);
        let projection = rh::proj::directx::orthographic(-3., 3., -3., 3., 0.1, 30.);
        let size = Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        };
        let image = gpu.device.create_texture(&TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: renderer.output,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let buffer = gpu.device.create_buffer(&BufferDescriptor {
            label: None,
            size: u64::from(SIDE * SIDE * 4),
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.encode(
            gpu,
            &mut encoder,
            &image.create_view(&Default::default()),
            &FrameGpu {
                time: Default::default(),
                size: [SIDE; 2],
                scene: &scene,
                palettes: &PaletteArena::new(0, 0),
                view_projection: projection * view,
                view: Some(view),
                eye: Some(eye),
                render_scale: 1.,
            },
            &Assets::default(),
            SceneOverlays::default(),
        )?;
        encoder.copy_texture_to_buffer(
            image.as_image_copy(),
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
        gpu.queue.submit([encoder.finish()]);
        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        gpu.device.poll(PollType::wait_indefinitely())?;
        rx.recv()??;
        Ok(slice.get_mapped_range()?.to_vec())
    }

    #[test]
    fn a_warm_up_behind_the_scene_changes_no_picture() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let start = |first: &[ModelId]| {
            behind_with(&gpu, first, |setup| {
                // Dark, because a plain material shows its full colour without any lamp: on white
                // neither the lamp nor its shadow would be seen.
                for (id, mut model) in [
                    (GROUND, crate::primitives::plane()),
                    (CASTER, crate::primitives::cuboid()),
                ] {
                    model.meshes[0].primitives[0].material = Some(0);
                    model.materials.push(amper_assets::Material {
                        shading: amper_assets::Shading::Stylized,
                        base_color: [0.3, 0.3, 0.3, 1.],
                        ..Default::default()
                    });
                    setup.register_model(id, model);
                }
                setup.prewarm(&[]);
            })
        };
        // The first frame shows what the start built, the others every material.
        let models = MODELS;
        let frames: [&[ModelId]; 3] = [&models[..1], &models, &models];
        let mut whole = start(&[])?;
        let mut expected = Vec::new();
        for shown in frames {
            expected.push(picture(&mut whole, &gpu, shown, true)?);
        }
        let mut unshadowed = start(&[])?;
        let lit = picture(&mut unshadowed, &gpu, frames[0], false)?;
        let shadowed = lit
            .chunks(4)
            .zip(expected[0].chunks(4))
            .filter(|(lit, shown)| lit[0] >= shown[0].saturating_add(12))
            .count();
        assert!(
            shadowed >= 50,
            "the picture shows the local shadow: {shadowed} darker pixels"
        );
        assert!(expected[0] != expected[1], "and the materials");

        // Hidden draws between the first two frames, then a frame that needs the materials
        // before any thread or while one has them, with the hidden draws after it.
        for (ahead, on_a_thread) in [(true, true), (false, false), (false, true)] {
            let mut renderer = start(&MODELS[..1])?;
            for (frame, shown) in frames.into_iter().enumerate() {
                // Not assert_eq, which would print every pixel.
                assert!(
                    picture(&mut renderer, &gpu, shown, true)? == expected[frame],
                    "frame {frame}, ahead {ahead}, on a thread {on_a_thread}"
                );
                if frame == 0 && !ahead {
                    if on_a_thread {
                        renderer.prepare_later(&gpu);
                    }
                    continue;
                }
                let owners = renderer.local.owners;
                assert!(owners.iter().any(Option::is_some));
                frames_until(&mut renderer, &gpu, |renderer| {
                    renderer.programs_left() == 0
                });
                assert_eq!(renderer.local.owners, owners);
            }
        }
        Ok(())
    }

    #[test]
    fn a_loading_screens_models_come_before_the_others() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        let mut renderer = behind(&gpu, &MODELS[..1])?;
        renderer.want_models(&[MODELS[0], MODELS[2]]);
        frames_until(&mut renderer, &gpu, |renderer| {
            !renderer.model_waits(MODELS[2])
        });
        assert!(renderer.model_waits(MODELS[1]));
        frames_until(&mut renderer, &gpu, |renderer| {
            renderer.programs_left() == 0
        });
        Ok(())
    }

    #[test]
    fn a_model_drawn_too_early_has_its_own_material() -> Result<(), Error> {
        let (device, queue) = shared_texture_tests::device()?;
        let gpu = GpuCx::new(&device, &queue);
        for on_a_thread in [false, true] {
            let mut renderer = behind(&gpu, &MODELS[..1])?;
            if on_a_thread {
                renderer.prepare_later(&gpu);
            }
            assert_eq!(
                draw(&mut renderer, &gpu, MODELS[1])?,
                2,
                "the model and the post pass"
            );
            assert!(has_own_material(&renderer, MODELS[1]));
            assert!(!renderer.model_waits(MODELS[1]));
            // From the threads both materials came back, and neither had its hidden draw yet.
            assert_eq!(renderer.model_waits(MODELS[2]), !on_a_thread);
            assert_eq!(renderer.programs_left(), if on_a_thread { 2 } else { 1 });
            assert!(renderer.pipeline_warmup().is_none());
            frames_until(&mut renderer, &gpu, |renderer| {
                renderer.programs_left() == 0
            });
            draw(&mut renderer, &gpu, MODELS[2])?;
        }
        Ok(())
    }
}
