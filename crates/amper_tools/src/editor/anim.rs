//! A dedicated editor workspace. The panel owns the preview clock and the source document.
use super::*;
use amper_anim::{ClipId, GraphLayer, Pose, PoseEdit, PoseHooks, RigConfig, RigId, Skeleton};
use amper_assets::{Clip, Marker};
use amper_client::{
    headless::{Gpu, Headless, HeadlessConfig},
    render::{Lod, Preset},
    ui::DevOverlay,
};
mod events;
mod properties;
pub(super) use properties::{Sequencer, Timeline, transparent_material};
mod bones;
mod live;
mod panel;
enum Field {
    Condition(usize, usize),
    Event(Option<usize>),
    Contact,
    Frame,
    Number(usize),
}

use events::Events;

const MODEL: ModelId = ModelId(0x8000_0001);

pub(super) fn run(model: &Path, graph: &Path, capture: Option<(&str, &Path)>) -> Result<(), Error> {
    let path = model.canonicalize()?.with_extension("anim.json");
    let events = Events::load(path.clone())?;
    let sidecar = DataPath::from_bytes(path, serde_json::to_vec(&events.data)?, 0);
    let model = amper_assets::read_model(&DataPath::new(model), Some(&sidecar))?;
    let graph = DataPath::new(graph);
    let preset = match std::env::var("AMPER_EDITOR_PRESET").as_deref() {
        Ok("low") => Preset::Mobile,
        Ok("high") => Preset::High,
        _ => Preset::Medium,
    };
    let init = move |cx: &mut InitCx<'_>| Viewer::new(cx, model, graph, events, preset);
    if let Some((shot, path)) = capture {
        if !matches!(shot, "anim" | "anim-onion" | "bones") {
            return Err("Use --screenshot anim PNG for a model".into());
        }
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu: Gpu::Any,
                ..Default::default()
            },
            init,
        )?;
        host.game().panel.onion = shot == "anim-onion";
        host.game().panel.bones.open = shot == "bones";
        host.step(5);
        host.wait_gpu()?;
        let start = std::time::Instant::now();
        host.step(8);
        host.wait_gpu()?;
        eprintln!(
            "Animation preview {:.2} ms/frame, GPU allocator bytes {:?}",
            start.elapsed().as_secs_f64() * 125.,
            host.gpu_memory(0).map(|m| m.allocated_bytes)
        );
        host.try_screenshot()?.save_png(path)?;
        return Ok(());
    }
    app::run(
        AppConfig {
            title: "Amper Editor | Animation",
            settings_key: "amper-animation",
            ..Default::default()
        },
        init,
    );
    Ok(())
}

struct Viewer {
    pointer: ActionId,
    rig: RigId,
    panel: Animation,
    overlay: DevOverlay,
    center: Vec3,
    radius: f32,
    yaw: f32,
    pose: Pose,
    rest: Pose,
    skeleton: Skeleton,
    globals: Vec<glam::Mat4>,
    ghost: Pose,
}

struct Animation {
    bones: bones::Panel,
    live: live::Live,
    field: Option<(Field, String)>,
    ctrl: bool,
    snap: bool,
    onion: bool,
    contact: String,
    span: Option<(usize, usize)>,
    layers: Vec<GraphLayer>,
    layer: usize,
    state: usize,
    clips: Vec<ClipId>,
    track_scroll: usize,
    take: usize,
    events: Events,
    seconds: f32,
    playing: bool,
    speed: f32,
    looping: bool,
    selected: Option<usize>,
    drag: Option<Drag>,
    status: String,
    scroll: usize,
    event_scroll: usize,
}
enum Drag {
    Lane(f32, Option<f32>),
    Pad,
    Slider(usize, f32, f32),
    Span(usize, usize, f32),
    Seek,
    Event(usize, f32),
}

impl Viewer {
    fn new(
        cx: &mut InitCx<'_>,
        model: amper_assets::Model,
        graph: DataPath,
        events: Events,
        preset: Preset,
    ) -> Result<Self, Error> {
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../../../amper_client/examples/assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        cx.input.load_actions(&DataPath::from_bytes("actions.json",br#"{"contexts":{"menu":{"actions":{"pick":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#.as_slice(),0))?;
        let skeleton = Skeleton::from_skin(model.skin.as_ref().ok_or("Expected a skinned model")?)?;
        let pose = Pose::rest(&skeleton);
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = -min;
        for p in model
            .meshes
            .iter()
            .filter(|m| m.skinned)
            .flat_map(|m| &m.primitives)
        {
            min = min.min(p.bounds.min);
            max = max.max(p.bounds.max);
        }
        if !min.is_finite() {
            return Err("No skinned primitives".into());
        }

        let (live, layers) = live::Live::new(&model, &graph)?;
        cx.register_skinned_model(MODEL, model)?;
        cx.render.preset = preset;
        cx.render.set_clear_color([0.026, 0.041, 0.067, 1.]);

        let clips: Vec<_> = live
            .model
            .clips
            .iter()
            .map(|clip| cx.anim.clip(MODEL, &clip.name).ok_or("Unbound clip"))
            .collect::<Result<_, _>>()?;
        let first = live.model.clips.first().ok_or("Model has no clips")?;
        let preview = cx.anim.single_clip_graph(&first.name);
        let rig = cx.anim.add_rig(MODEL, preview, &RigConfig::default());
        if rig.0 == u32::MAX {
            return Err("Could not bind preview rig".into());
        }
        let mut panel = Animation {
            bones: bones::Panel::new(&live.model, events.path.as_deref()),
            live,
            field: None,
            ctrl: false,
            snap: true,
            onion: false,
            contact: String::new(),
            span: None,
            layers,
            layer: 0,
            state: 0,
            clips,
            track_scroll: 0,
            take: 0,
            events,
            seconds: 0.,
            playing: false,
            speed: 1.,
            looping: true,
            selected: None,
            drag: None,
            status: String::new(),
            scroll: 0,
            event_scroll: 0,
        };
        let layer = panel
            .layers
            .iter()
            .position(|l| !l.states.is_empty())
            .ok_or("No graph states")?;
        panel.choose(layer, panel.layers[layer].initial);
        panel.seconds = panel.clip().duration * 0.4;
        Ok(Self {
            pointer: cx.input.action("pick"),
            rig,
            panel,
            overlay: DevOverlay::default(),
            center: (min + max) * 0.5,
            radius: (max - min).length().max(0.01) * 0.5,
            yaw: 0.52,
            globals: vec![glam::Mat4::IDENTITY; skeleton.bone_count()],
            skeleton,
            ghost: pose.clone(),
            rest: pose.clone(),
            pose,
        })
    }
}

impl Animation {
    fn active(&self) -> Option<&Clip> {
        let id = self.layers[self.layer].states[self.state]
            .clips
            .get(self.take)?;
        self.clips
            .iter()
            .position(|i| i == id)
            .map(|i| &self.live.model.clips[i])
    }
    fn clip(&self) -> &Clip {
        self.active().unwrap_or(&self.live.model.clips[0])
    }
    fn choose(&mut self, layer: usize, state: usize) {
        self.live.route.clear();
        self.live.edge = 0;
        self.live.dirty = true;
        self.layer = layer;
        self.state = state;
        self.take = 0;
        self.reset();
    }
    fn reset(&mut self) {
        let node = &self.layers[self.layer].states[self.state];
        if let Some(id) = node.clips.get(self.take) {
            let clip = &self.live.model.clips[self.clips.iter().position(|i| i == id).unwrap()];
            self.looping = node.looped.unwrap_or_else(|| {
                self.events
                    .data
                    .clips
                    .get(&clip.name)
                    .is_some_and(|m| m.looped)
            });
        }
        self.seconds = 0.;
        self.span = None;
        self.contact.clear();
        self.selected = None;
        self.event_scroll = 0;
        self.playing = false;
        self.drag = None;
        self.status.clear();
    }
}

struct Context<'a> {
    frame: &'a mut DevOverlay,
    cursor: Option<Vec2>,
    pressed: bool,
    held: bool,
    wheel: f32,
}

impl Game for Viewer {
    fn dev_key(&mut self, key: &KeyStroke) -> bool {
        if self.panel.bones.open {
            if matches!(key.physical, PhysicalKey::Code(ControlLeft | ControlRight)) {
                self.panel.ctrl = key.pressed;
            }
            if key.pressed && key.physical == PhysicalKey::Code(Escape) {
                self.panel.bones.open = false;
            }
            return true;
        }
        self.panel.key(key)
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if cx.size.contains(&0) {
            return;
        }
        let [w, h] = cx.size.map(|n| n as f32);
        let mut view = Bounds {
            width: w,
            height: h,
            ..Default::default()
        };
        let bounds = view.take(self.panel.dock(), self.panel.extent().min(w * 0.58));
        let input = cx.input.state().get(self.pointer);
        let cursor = cx.input.cursor_pixels();
        let wheel = cx.input.wheel_pixels();
        if cursor.is_some_and(|p| p.x < bounds.x && p.y < h - 222.) && self.panel.field.is_none() {
            self.yaw += wheel * 0.01;
        }
        self.overlay = DevOverlay::default();
        self.panel.tick(cx.time.real_dt);
        self.panel.show(
            &mut Context {
                frame: &mut self.overlay,
                cursor,
                pressed: input.edges.pressed > 0 && self.panel.field.is_none(),
                held: input.held,
                wheel,
            },
            bounds,
        );
        let distance = self.radius * 3.1 * (h / view.width).max(1.);
        let eye =
            self.center + Quat::from_rotation_y(self.yaw) * Vec3::new(0., 0.28, 1.) * distance;
        let mut proj = rh::proj::directx::perspective(0.78, w / h, distance * 0.01, distance * 10.);
        proj.z_axis.x = bounds.width / w;
        if bounds.width >= 480. && h >= 696. {
            proj.z_axis.y = -180. / h;
        }
        let camera = rh::view::look_at_mat4(eye, self.center, Vec3::Y);
        cx.camera.set_matrices(camera, proj);
        if self.panel.onion
            && let Some(clip) = self.panel.active()
        {
            let project = |matrix: glam::Mat4| {
                let ndc = (proj * camera).project_point3(matrix.w_axis.truncate());
                Vec2::new((1. + ndc.x) * w * 0.5, (1. - ndc.y) * h * 0.5)
            };
            for (offset, color) in [(-3., [1., 0.55, 0.22, 1.]), (3., [0.22, 0.86, 1., 1.])] {
                let t = self.panel.seconds + offset / f32::from(self.panel.events.data.fps);
                self.skeleton
                    .sample(clip, t, self.panel.looping, &mut self.ghost);
                self.skeleton
                    .globals(&self.ghost, glam::Mat4::IDENTITY, &mut self.globals);
                for (i, bone) in self.skeleton.skin().bones.iter().enumerate() {
                    let point = project(self.globals[i]);
                    let parent = bone
                        .parent
                        .map_or(point - Vec2::Y * 4., |j| project(self.globals[j as usize]));
                    self.overlay.lines.push((parent, point, 3., color));
                    self.overlay.lines.push((
                        point - Vec2::X * 3.,
                        point + Vec2::X * 3.,
                        6.,
                        color,
                    ));
                }
            }
        }
        cx.scene.skinned(
            MODEL,
            Lod::Lod0,
            self.rig,
            &Look {
                color: [0.48, 0.76, 0.92],
                ..Default::default()
            },
        );
    }
    fn pose_hooks(&mut self) -> Option<&mut dyn PoseHooks> {
        Some(self)
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        cx.ui.dev_overlay(std::mem::take(&mut self.overlay))
    }
}

impl PoseHooks for Viewer {
    fn edit_pose(&mut self, edit: &mut PoseEdit<'_>) {
        if edit.rig != self.rig {
            return;
        }
        // Sample absolute time after blending so scrubbing never inherits inertia.
        if !self.panel.live.scrub
            && let Some(pose) = self.panel.live.pose()
        {
            self.pose.translations.copy_from_slice(&pose.translations);
            self.pose.rotations.copy_from_slice(&pose.rotations);
        } else if self.panel.active().is_some() {
            edit.skeleton
                .sample(self.panel.clip(), self.panel.seconds, false, &mut self.pose);
        } else {
            self.pose
                .translations
                .copy_from_slice(&self.rest.translations);
            self.pose.rotations.copy_from_slice(&self.rest.rotations);
        }
        edit.translations_mut()
            .copy_from_slice(&self.pose.translations);
        edit.rotations_mut().copy_from_slice(&self.pose.rotations);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client::headless::{ScriptAction, ScriptFrame};

    fn sample(gpu: Gpu, preset: Preset) -> Result<Headless<Viewer>, Error> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let path = root.join("tests/art/bobbin/export/bobbin.glb");
        let events = Events::open(
            None,
            std::fs::read_to_string(path.with_extension("anim.json"))?,
        )?;
        let model = amper_assets::read_model(&DataPath::new(path), None)?;
        let graph = DataPath::new(root.join("examples/editor/bobbin.graph.json"));
        Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu,
                ..Default::default()
            },
            |cx| Viewer::new(cx, model, graph, events, preset),
        )
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn preview_frame_budget() -> Result<(), Error> {
        for preset in [Preset::Mobile, Preset::Medium, Preset::High] {
            let mut host = sample(Gpu::Any, preset)?;
            host.game().panel.playing = true;
            host.step(8);
            host.wait_gpu()?;
            let before = host.gpu_memory(0);
            // wall-clock: real time for the opt-in GPU frame budget across quality presets.
            let start = std::time::Instant::now();
            host.step(30);
            host.wait_gpu()?;
            let ms = start.elapsed().as_secs_f64() * 1000. / 30.;
            let after = host.gpu_memory(0);
            eprintln!(
                "{preset:?} {ms:.2} ms/frame, allocated bytes {:?}",
                after.as_ref().map(|m| m.allocated_bytes)
            );
            assert!(ms < 100., "preview slower than 10 fps");
            assert!(host.frame_stats().draws > 0);
            if let (Some(a), Some(b)) = (before, after) {
                assert!(
                    b.allocated_bytes <= a.allocated_bytes + 8 * 1024 * 1024,
                    "unexpected steady-state GPU growth"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn drag_blend_point_drives_runtime_weights() -> Result<(), Error> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut model = amper_assets::read_model(
            &DataPath::new(root.join("tests/art/bobbin/export/bobbin.glb")),
            None,
        )?;
        let mut second = model.clips[0].clone();
        second.name = "other".into();
        model.clips.push(second);
        let dir = tempfile::tempdir()?;
        let graph = dir.path().join("graph.json");
        std::fs::write(
            &graph,
            r#"{"graph":"Blend","params":{"speed":"f32"},"layers":[{"name":"base","timeline":"world","states":{"Move":{"loop":true,"blend1d":{"param":"speed","points":[[0,"idle"],[2,{"clip":"other","cycle_offset":0.5}]]}}}}]}"#,
        )?;
        let events = Events::load(dir.path().join("model.anim.json"))?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                gpu: Gpu::None,
                ..Default::default()
            },
            |cx| Viewer::new(cx, model, DataPath::new(graph), events, Preset::Mobile),
        )?;
        let action = host.game().pointer;
        for (i, x, held) in [(1, 32., true), (2, 190.7, true), (3, 190.7, false)] {
            host.input().set_cursor_pixels(i, Vec2::new(x, 142.));
            host.input().set_frame(
                i,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
        }
        host.step(5);
        let p = &host.game().panel;
        assert!((p.live.inputs[0].value - 1.5).abs() < 0.001);
        assert!(p.live.weights.contains("other 75%"), "{}", p.live.weights);
        assert_eq!(p.clip().name, "other");
        Ok(())
    }

    #[test]
    fn destination_travel_overrides_false_guard_and_pauses() -> Result<(), Error> {
        let mut host = sample(Gpu::None, Preset::Medium)?;
        let p = &mut host.game().panel;
        p.tick(0.);
        let alert = p.layers[0]
            .states
            .iter()
            .position(|s| s.name == "Alert")
            .unwrap();
        p.live.route.push(alert);
        p.playing = true;
        p.tick(0.016);
        assert_eq!(p.state, alert);
        assert!(p.playing);
        for _ in 0..100 {
            p.tick(0.016);
        }
        assert_eq!(p.state, alert);
        assert!(!p.playing);
        assert!(p.live.route.is_empty());
        Ok(())
    }

    #[test]
    fn live_travel_and_contact_keys() -> Result<(), Error> {
        let mut host = sample(Gpu::None, Preset::Medium)?;
        let p = &mut host.game().panel;
        p.tick(0.);
        for (v, state) in [(1., "Alert"), (0., "Idle")] {
            p.live.inputs[0].value = v;
            p.live.dirty = true;
            p.tick(0.);
            assert_eq!(p.layers[0].states[p.state].name, state);
        }
        p.seconds = 0.411;
        p.selected = Some(0);
        p.contact = "left".into();
        p.add_span();
        assert_eq!(p.spans(), [[12., 15.]]);
        assert_eq!(p.selected, None);
        assert_eq!(p.span, Some((0, 0)));
        p.move_to(10.2);
        assert_eq!(p.spans(), [[10., 15.]]);
        assert_eq!(p.events.data.clips["idle"].events.len(), 1);
        p.seconds = 0.411;
        p.delete();
        assert!(p.spans().is_empty());
        assert_eq!(p.events.data.clips["idle"].events.len(), 1);
        p.snap = false;
        assert!((p.frame() - 12.33).abs() < 0.001);
        Ok(())
    }

    #[test]
    fn named_lane_drag_and_nearest_event() -> Result<(), Error> {
        let mut host = sample(Gpu::None, Preset::Medium)?;
        let panel = &mut host.game().panel;
        panel.seconds = 18.3 / 30.;
        panel.snap = false;
        panel.save(None, "near".into());
        panel.selected = Some(0);
        let action = host.game().pointer;
        for (i, x, y, held) in [
            (1, 1302., 735., true),
            (2, 1302., 735., false),
            (3, 717., 763., true),
            (4, 537.75, 763., true),
            (5, 537.75, 763., false),
        ] {
            host.input().set_cursor_pixels(i, Vec2::new(x, y));
            host.input().set_frame(
                i,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
        }
        host.step(3);
        assert_eq!(host.game().panel.selected, Some(1));
        host.game().panel.snap = true;
        host.step(4);
        let keys = &host.game().panel.events.data.clips["idle"].events;
        assert_eq!(keys[0].frame, 12.);
        assert!((keys[1].frame - 18.3).abs() < 0.001);
        Ok(())
    }

    #[test]
    fn drag_and_add_through_panel() -> Result<(), Error> {
        let mut host = sample(Gpu::None, Preset::Medium)?;
        let action = host.game().pointer;
        for (i, x, y, held) in [
            (1, 1302., 735., true),
            (2, 1186., 735., true),
            (3, 1186., 735., false),
            (4, 1120., 850., true),
        ] {
            host.input().set_cursor_pixels(i, Vec2::new(x, y));
            host.input().set_frame(
                i,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
        }
        host.step(5);
        let events = &host.game().panel.events.data.clips["idle"].events;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].frame, 12.);
        assert_eq!(events[1].name, "hit");
        assert_eq!(events[1].frame, 12.);
        Ok(())
    }

    #[test]
    fn scrub_is_absolute_and_repeatable() -> Result<(), Error> {
        let mut host = sample(Gpu::None, Preset::Mobile)?;
        let action = host.game().pointer;
        for (index, x) in [(1, 1064.), (2, 1296.), (3, 1064.)] {
            host.input().set_cursor_pixels(index, Vec2::new(x, 720.));
            host.input().set_frame(
                index,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held: true,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
        }
        host.step(2);
        assert!((host.game().panel.seconds - 0.2).abs() < 0.001);
        let first = host.game().pose.clone();
        host.step(1);
        assert_ne!(host.game().pose.translations, first.translations);
        host.step(1);
        assert_eq!(host.game().pose.translations, first.translations);
        assert_eq!(host.game().pose.rotations, first.rotations);
        let panel = &mut host.game().panel;
        assert_eq!(panel.layers[0].edges.len(), 2);
        panel.playing = true;
        panel.speed = 2.;
        panel.tick(0.);
        panel.tick(0.4);
        assert!((panel.seconds - 0.2).abs() < 0.001);
        panel.looping = false;
        panel.tick(0.32);
        assert_eq!(panel.seconds, panel.clip().duration);
        assert!(!panel.playing);
        Ok(())
    }
}
