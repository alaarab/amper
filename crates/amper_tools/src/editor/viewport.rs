//! Standalone scene assets and viewport controls.
mod environment;
use super::*;
use amper_edit::{LightKind, RenderDescription};
use amper_render::{
    FrameInputs, InstanceFilter, LightingFrame, Lod, MaterialModule, MaterialPhase, PointLight,
    Preset,
};
use std::{cell::Cell, collections::BTreeMap, path::PathBuf, rc::Rc};

pub(super) mod navigation;
/// Match the radial range cutoff at the outer cone and along the axis.
fn spot_gizmo(
    scene: &mut amper_render::Scene,
    origin: Vec3,
    rotation: Quat,
    range: f32,
    angle: f32,
) {
    if !angle.is_finite() || angle <= 0. || !range.is_finite() || range <= 0. {
        return;
    }
    let angle = angle.min(std::f32::consts::PI);
    let mut line = |a: Vec3, b: Vec3| {
        let Some(axis) = (b - a).try_normalize() else {
            return;
        };
        let width = (range * 0.003).clamp(0.008, 0.04);
        let transform = glam::Affine3A::from_scale_rotation_translation(
            Vec3::new(width, a.distance(b), width),
            rotation * Quat::from_rotation_arc(Vec3::Y, axis),
            origin + rotation * a,
        );
        scene.mesh(
            ModelId(BOX + 2),
            transform,
            &Look {
                color: [1., 0.65, 0.12],
                ..Default::default()
            },
        );
    };
    let rim = |i: usize, a: f32| {
        let (y, x) = (i as f32 * std::f32::consts::TAU / 48.).sin_cos();
        Vec3::new(x * a.sin(), y * a.sin(), -a.cos()) * range
    };
    for i in 0..48 {
        line(rim(i, angle), rim(i + 1, angle));
        if i % 12 == 0 {
            line(Vec3::ZERO, rim(i, angle));
            for j in 0..8 {
                line(
                    rim(i, angle * j as f32 / 8.),
                    rim(i, angle * (j + 1) as f32 / 8.),
                );
            }
        }
    }
}

const GRID: u32 = u32::MAX - 7;
const LAMP: u32 = u32::MAX - 6;
const BOX: u32 = u32::MAX - 4;

#[derive(Clone, Copy, Default, PartialEq)]
enum Display {
    #[default]
    Lit,
    Unlit,
    Wire,
    Occlusion,
}
#[derive(Clone, Copy, Default)]
struct Options {
    debug: bool,
    simulate: bool,
    generate: Option<bool>,
    nav: bool,
    nav_shot: bool,
    bake: bool,
    route: bool,
    progress: Option<usize>,
    ortho: bool,
    grid: bool,
    neutral: bool,
    panel: bool,
    section: usize,
    scroll: usize,
    effects: amper_render::environment::Effects,
    camera: bool,
    force_world: bool,
    blocked: bool,
    has_camera: bool,
    revert: bool,
    saved: bool,
    dirty: bool,
    sky: usize,
    hour: Option<u8>,
    a: f32,
    b: f32,
    file: usize,
    filename: [u8; 16],
    save: bool,
    rescan: bool,
    restore: bool,
    linked_hour: Option<u8>,
    display: Display,
    axis: Option<usize>,
    aligned: Option<usize>,
}
pub(super) fn register_environments(editor: &mut Editor, scene: &std::path::Path) {
    for (name, ext) in [
        ("WorldEnvironment", "environment.json"),
        ("Camera", "camera.environment.json"),
    ] {
        let file = scene.with_extension(ext);
        let Some(file) = file.file_name() else {
            continue;
        };
        let mut fields = BTreeMap::from([(
            "environment".into(),
            amper_edit::Field {
                kind: "String".into(),
                range: None,
                doc: Some("An .environment.json filename beside the scene".into()),
                value: amper_edit::Value::Text(file.to_string_lossy().into_owned()),
            },
        )]);
        if name == "Camera" {
            fields.insert(
                "current".into(),
                amper_edit::Field {
                    kind: "bool".into(),
                    range: None,
                    doc: Some("Use this camera environment at startup".into()),
                    value: amper_edit::Value::Bool(false),
                },
            );
        }
        editor.register_component(name, fields);
    }
}

struct Toolbar(
    Rc<Cell<Options>>,
    Rc<std::cell::RefCell<PathBuf>>,
    Rc<std::cell::RefCell<bake::Bake>>,
);
mod bake;
impl EditorPanel<PanelCx<'_>> for Toolbar {
    fn inspects_resource(&self) -> bool {
        self.0.get().panel
    }
    fn scene_only(&self) -> bool {
        true
    }
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        if !self.0.get().panel { 68. } else { 104. }
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        self.2.borrow_mut().toolbar(
            cx,
            Bounds {
                y: b.y + if self.0.get().panel { 36. } else { 0. },
                ..b
            },
        );
        let b = Bounds { height: 36., ..b };
        let mut o = self.0.get();
        cx.frame
            .panels
            .push(Rect::new(Vec2::new(b.x, b.y), Vec2::new(b.width, b.height)));
        let status = o.progress.map(|p| format!("Cancel {p}%"));
        let labels = [
            if o.ortho { "Ortho" } else { "Perspective" },
            "Top",
            "Front",
            "Side",
            "Grid",
            match o.display {
                Display::Lit => "Lit",
                Display::Unlit => "Unlit",
                Display::Wire => "Wireframe",
                Display::Occlusion => "Occlusion",
            },
            "Environment",
            "Physics",
            if o.simulate { "Reset" } else { "Simulate" },
            "Convex",
            "Trimesh",
            status.as_deref().unwrap_or("Bake"),
            if o.route {
                "Stop route"
            } else {
                "Simulate route"
            },
        ];
        let mut x = b.x;
        for (i, label) in labels.into_iter().enumerate() {
            if i >= 11 && !o.nav {
                break;
            }
            let width = if i >= 11 {
                b.width * 0.095
            } else {
                b.width
                    * if o.nav { 0.81 } else { 1. }
                    * [
                        0.115, 0.065, 0.08, 0.07, 0.07, 0.09, 0.08, 0.11, 0.12, 0.095, 0.105,
                    ][i]
            };
            let hover = cx
                .cursor
                .is_some_and(|p| p.y < b.y + 36. && p.x >= x && p.x < x + width);
            let active = match i {
                0 => o.ortho,
                1..=3 => o.aligned == Some(i),
                4 => o.grid,
                5 => o.display != Display::Lit,
                6 => o.panel,
                7 => o.debug,
                8 => o.simulate,
                12 => o.route,
                _ => false,
            };
            if hover && cx.pressed && cx.cursor.is_some_and(|p| p.y >= b.y) {
                match i {
                    0 => o.ortho = !o.ortho,
                    1..=3 => o.axis = Some(i),
                    4 => o.grid = !o.grid,
                    5 => {
                        o.display = match o.display {
                            Display::Lit => Display::Unlit,
                            Display::Unlit => Display::Wire,
                            Display::Wire => Display::Occlusion,
                            Display::Occlusion => Display::Lit,
                        }
                    }
                    6 => o.panel = !o.panel,
                    7 => o.debug = !o.debug,
                    8 => o.simulate = !o.simulate,
                    11 => o.bake = true,
                    12 => o.route = !o.route,
                    _ => o.generate = Some(i == 9),
                }
            }
            if active || hover {
                cx.frame.lines.push((
                    Vec2::new(x + 4., b.y + 33.),
                    Vec2::new(x + width - 4., b.y + 33.),
                    2.,
                    [0.23, 0.74, 0.93, 1.],
                ));
            }
            let short = [
                if o.ortho { "Ortho" } else { "Persp" },
                "Top",
                "Fr",
                "Side",
                "Grid",
                if o.display == Display::Wire {
                    "Wire"
                } else {
                    label
                },
                "Env",
                "Phys",
                if o.simulate { "Reset" } else { "Sim" },
                "Hull",
                "Tri",
                if o.progress.is_some() {
                    "Cancel"
                } else {
                    "Bake"
                },
                if o.route { "Stop" } else { "Route" },
            ][i];
            let name = if width < short.len() as f32 * 7. + 6. {
                &label[..1]
            } else if width < label.len() as f32 * 9. + 12. {
                short
            } else {
                label
            };
            if width >= 18. {
                cx.frame.labels.push((
                    Vec2::new(x + 4., b.y + 7.),
                    name.into(),
                    if hover {
                        [1.; 4]
                    } else if active {
                        [0.35, 0.85, 1., 1.]
                    } else {
                        [0.74, 0.78, 0.85, 1.]
                    },
                ));
            }
            x += width;
        }
        if o.panel {
            let time = o
                .hour
                .map_or_else(|| "Light".to_owned(), |h| format!("{h:02}:00"));
            let labels = [
                "Reload", "Neutral", "Gradient", "Physical", "HDR", "-1h", &time, "+1h",
            ];
            let w = b.width / 8.;
            for (i, label) in labels.iter().enumerate() {
                let x = b.x + w * i as f32;
                let hover = cx.cursor.is_some_and(|p| {
                    p.y >= b.y + 36. && p.y < b.y + 72. && p.x >= x && p.x < x + w
                });
                let enabled = !o.blocked && (i < 5 || o.sky >= 2);
                if enabled && hover && cx.pressed {
                    o.dirty = true;
                    o.saved = false;
                    match i {
                        5 => o.hour = Some((o.hour.or(o.linked_hour).unwrap_or(12) + 23) % 24),
                        6 => o.hour = None,
                        7 => o.hour = Some((o.hour.or(o.linked_hour).unwrap_or(12) + 1) % 24),
                        _ => {
                            o.revert = i == 0;
                            o.sky = i;
                            o.restore = i >= 2;
                            o.a = 4.;
                            o.b = 4.;
                            o.file = 0;
                            o.rescan = i == 4;
                            if i < 2 {
                                o.hour = None;
                            }
                            o.neutral = i == 1;
                        }
                    }
                }
                let active = o.sky == i || i == 6;
                let label = if w < label.len() as f32 * 9. + 4. {
                    &label[..(w / 9.) as usize]
                } else {
                    label
                };
                cx.frame.labels.push((
                    Vec2::new(x + 3., b.y + 42.),
                    label.to_string(),
                    if !enabled {
                        [0.39, 0.42, 0.48, 1.]
                    } else if hover {
                        [1.; 4]
                    } else if active {
                        [0.35, 0.85, 1., 1.]
                    } else {
                        [0.74, 0.78, 0.85, 1.]
                    },
                ));
            }
        }
        if o.panel
            && let Some(bounds) = cx.resource_bounds
        {
            environment::controls(cx, bounds, &mut o, &self.1.borrow());
        }
        self.0.set(o);
    }
}

// The second instance row carries selection and display mode. Keep one upload
// per path, including when selected and unselected instances share a model.
// Shift selected coverage in screen space. Unlike an inverted hull, this also
// outlines open sheets and transparent regions in cutout textures. Mark interiors first.
fn selection_passes(m: &mut MaterialModule, textured: bool) {
    use amper_render::{
        MaterialPass,
        wgpu::{ColorWrites, CompareFunction, StencilFaceState, StencilOperation, StencilState},
    };
    use std::fmt::Write;
    let Some(surface) = m
        .passes
        .iter()
        .find(|p| matches!(p.phase, MaterialPhase::Opaque | MaterialPhase::Transparent))
    else {
        return;
    };
    let cull = surface.cull;
    let blend = surface.phase == MaterialPhase::Transparent;
    let filter = textured.then_some(InstanceFilter::AtLeast {
        row: 1,
        component: 0,
        threshold: 1,
    });
    let mut mark = MaterialPass::new(
        MaterialPhase::Outline,
        "mesh_vertex",
        Some("selection_color"),
    );
    mark.cull = cull;
    mark.instance_filter = filter;
    mark.color_write = ColorWrites::empty();
    let write = StencilFaceState {
        pass_op: StencilOperation::Replace,
        ..StencilFaceState::IGNORE
    };
    mark.stencil = StencilState {
        front: write,
        back: write,
        read_mask: 0,
        write_mask: 0x80,
    };
    mark.stencil_reference = 0x80;
    m.passes.push(mark);
    let src = m.source.to_mut();
    if textured {
        writeln!(src, "const is_blended_selection = {blend};").unwrap();
        src.push_str(r#"
@fragment fn selection_color(v: Fragment) -> @location(0) vec4<f32> {
    let alpha = textureSample(base_map, surface_sampler, material_uv(v, 1u)).a * surface.color.a;
    if alpha < surface.params.x || (is_blended_selection && alpha * v.payload_a.a <= 0.0) { discard; }
    return vec4(1.0, 0.68, 0.12, 1.0);
}
"#);
    } else {
        src.push_str("@fragment fn selection_color() -> @location(0) vec4<f32> { return vec4(1.0,0.68,0.12,1.0); }");
    }
    let outside = StencilFaceState {
        compare: CompareFunction::Equal,
        ..StencilFaceState::IGNORE
    };
    for (entry, x, y) in [
        ("edge_left", -2, 0),
        ("edge_right", 2, 0),
        ("edge_up", 0, 2),
        ("edge_down", 0, -2),
    ] {
        writeln!(
            src,
            r#"
@vertex fn {entry}(v: Vertex) -> Fragment {{
    var out = world_vertex(v);
    let p = out.clip;
    out.clip = vec4(p.xy + vec2({x}.0, {y}.0) * 2.0 * p.w / frame.size_time.xy, p.zw);
    return out;
}}"#
        )
        .unwrap();
        let mut pass = MaterialPass::new(MaterialPhase::Outline, entry, Some("selection_color"));
        pass.cull = cull;
        pass.instance_filter = filter;
        pass.stencil = StencilState {
            front: outside,
            back: outside,
            read_mask: 0x80,
            write_mask: 0,
        };
        m.passes.push(pass);
    }
}

fn material(mut m: MaterialModule) -> MaterialModule {
    selection_passes(&mut m, true);
    m.source.to_mut().push_str(r#"
@fragment fn editor_forward(v: Fragment, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    if v.payload_b.y > 0.0 {
        let base = textureSample(base_map, surface_sampler, material_uv(v, 1u)) * surface.color;
        if base.a < surface.params.x { discard; }
        return base * v.payload_a;
    }
    if surface.mode.x > 0.0 { return stock_forward(v, front) * v.payload_a; }
    let paint = stock_surface(v, vec4(0.0));
    if paint.albedo.a < surface.params.x { discard; }
    let n = normalize(select(-v.normal, v.normal, front));
    if !GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi_sample(v.world,n),1.);}
    let ambient = sample_sh(n) + point_illumination(v.world, n) + baked_diffuse(v);
    let gi = gi_sample(v.world,n);
    if GI_SHARED_CALL && frame.gi[1].w>0. {return vec4(gi,1.);}
    var light = ambient + gi;
    light += frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0) * shadow_visibility(v.world);
    for (var i = 0u; i < 4u; i++) {
        light += frame.extra_color[i].rgb * max(dot(n, frame.extra_direction[i].xyz), 0.0);
    }
    return vec4(paint.albedo.rgb * light + paint.edge + paint.emission, paint.albedo.a) * v.payload_a;
}
"#);
    for pass in &mut m.passes {
        if pass.fragment == Some("forward") {
            pass.fragment = Some("editor_forward");
        }
    }
    m
}
pub(super) mod cinematic;
mod coverage;
mod monitor;
struct Asset {
    id: ModelId,
    loading: bool,
    shape: Option<(u64, [PickMesh; 2])>,
}
#[derive(Default)]
pub(super) struct Viewport {
    pub(super) playback: cinematic::Playback,
    physics: physics::Preview,
    bake: Rc<std::cell::RefCell<bake::Bake>>,
    assets: BTreeMap<PathBuf, Asset>,
    scatter_cache: BTreeMap<u32, super::scatter::Layer>,
    aliases: BTreeMap<PathBuf, PathBuf>,
    imports: Option<workspace::Monitor>,
    missing: BTreeMap<PathBuf, std::time::Instant>,
    spare: Vec<ModelId>,
    fitted: bool,
    pending_frame: bool,
    drag: Option<Vec2>,
    gi_capture: Option<amper_render::gi::BakeRequest>,
    gi_saved: bool,
    pub(super) warning: Option<String>,
    options: Rc<Cell<Options>>,
    geometry_revision: u64,
    lamp: Option<PickMesh>,
    environment: environment::Environment,
}
impl Viewport {
    pub(super) fn navigation_shot(&self) {
        let mut o = self.options.get();
        o.nav_shot = true;
        o.bake = true;
        o.route = true;
        self.options.set(o);
    }
    pub(super) fn refresh_imports(&mut self, root: &Path) {
        self.imports = Some(workspace::Monitor::new(root));
        self.aliases.clear();
    }
    pub(super) fn preview_sky(&self) {
        self.options.set(Options {
            panel: true,
            sky: 3,
            a: 4.,
            b: 4.,
            hour: Some(16),
            ..self.options.get()
        });
    }
    pub(super) fn new(
        cx: &mut InitCx<'_>,
        project: &EditorProject,
        scene: &dyn SceneAdapter,
        panels: &mut Vec<Panel>,
    ) -> Self {
        let mut v = Self::default();
        v.options.set(Options {
            grid: true,
            ..Default::default()
        });
        v.environment = environment::Environment::open(scene, &project.asset_roots);
        let mut options = v.options.get();
        v.environment.restore(&mut options);
        v.environment.select(&mut options, scene, None);
        v.options.set(options);
        panels.push(Box::new(Toolbar(
            v.options.clone(),
            v.environment.display_path.clone(),
            v.bake.clone(),
        )));
        for root in &project.asset_roots {
            if let Ok(path) = root.canonicalize()
                && let Err(e) = cx.assets.watch(path)
            {
                eprintln!("Asset watcher: {e}");
            }
        }
        cx.render.stock_material = Some(material);
        cx.render.preset = match std::env::var("AMPER_EDITOR_PRESET").as_deref() {
            Ok("low") => Preset::Mobile,
            Ok("medium") => Preset::Medium,
            _ => Preset::High,
        };
        let grid = amper_client::editor::grid_material(cx.render.preset);
        cx.render
            .register_model(ModelId(GRID), primitives::cuboid());
        cx.render.set_material_module(ModelId(GRID), grid);
        let mut glass = anim::transparent_material();
        selection_passes(&mut glass, false);
        cx.render
            .register_model(ModelId(u32::MAX - 9), primitives::cuboid());
        cx.render.set_material_module(ModelId(u32::MAX - 9), glass);
        let marker = primitives::sphere_radius(0.09, 16, 8);
        v.lamp = Some(pick_mesh(&marker));
        for n in 0..2 {
            let id = ModelId(LAMP + n);
            cx.render.register_model(id, marker.clone());
            let m = primitives::unlit_material([1.; 3]);
            cx.render.set_material_module(
                id,
                if n == 1 {
                    m.with_screen_outline(3., [1., 0.68, 0.12])
                } else {
                    m
                },
            );
        }
        cx.render.fog = Some(amper_render::FogSettings {
            density: 0.,
            ..Default::default()
        });
        if let Some(env) = scene.environment() {
            cx.render.fog = Some(amper_render::FogSettings {
                density: env.fog_density,
                ambient: env.sky.into(),
                ..Default::default()
            });
        }
        if v.environment.saved.is_some() {
            v.options.get().effects.configure(cx.render);
        }
        for n in 0..4 {
            let id = ModelId(BOX + n);
            cx.render.register_model(id, primitives::cuboid());
            let mut m = if n >= 2 {
                primitives::unlit_material([1.; 3])
            } else {
                primitives::lit_material_shadowed([1.; 3])
            };
            if n < 2 {
                m.source.to_mut().push_str(r#"
@fragment fn floor_lit(v: Fragment) -> @location(0) vec4<f32> {
    let n = normalize(v.normal);
    var light = sample_sh(n) + point_illumination(v.world, n);
    light += frame.sun_color.rgb * max(dot(n, frame.sun_direction.xyz), 0.0) * shadow_visibility(v.world);
    for (var i = 0u; i < 4u; i++) {
        light += frame.extra_color[i].rgb * max(dot(n, frame.extra_direction[i].xyz), 0.0);
    }
    return vec4(v.payload_a.rgb * light, v.payload_a.a);
}
"#);
                for pass in &mut m.passes {
                    if pass.phase == MaterialPhase::Opaque {
                        pass.fragment = Some("floor_lit");
                    }
                }
            }
            cx.render.set_material_module(
                id,
                if n % 2 == 1 {
                    m.with_screen_outline(3., [1., 0.68, 0.12])
                } else {
                    m
                },
            );
        }
        v.sync(cx.assets, project, scene);
        v
    }
    fn sync(
        &mut self,
        assets: &mut amper_assets::Assets,
        project: &EditorProject,
        scene: &dyn SceneAdapter,
    ) -> BTreeMap<String, RenderDescription> {
        let mut paths = BTreeSet::new();
        self.warning = None;
        let mut descriptions = BTreeMap::new();
        let candidates = scene.component_ids(&[]);
        for id in candidates {
            let Some(mut d) = scene.render(&id) else {
                continue;
            };
            // A terrain or decal may supply its own baked geometry.
            if d.model.is_none() {
                d.model = [d.terrain.as_ref(), d.decal.as_ref()]
                    .into_iter()
                    .flatten()
                    .find(|path| {
                        path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                            matches!(e.to_ascii_lowercase().as_str(), "gltf" | "glb" | "zpak")
                        })
                    })
                    .cloned();
            }
            if let Some(path) = &d.model {
                paths.insert(path.clone());
            }
            descriptions.insert(id, d);
        }
        self.aliases.retain(|path, _| paths.contains(path));
        self.missing.retain(|path, _| paths.contains(path));
        for path in paths {
            if self.aliases.contains_key(&path) {
                continue;
            }
            if self
                .missing
                .get(&path)
                .is_none_or(|when| when.elapsed().as_secs() >= 1)
            {
                let resolved = project.asset_roots.iter().find_map(|root| {
                    let root = root.canonicalize().ok()?;
                    let relative = path
                        .strip_prefix(root.file_name().unwrap_or_default())
                        .unwrap_or(&path);
                    let file = root
                        .join(&path)
                        .canonicalize()
                        .or_else(|_| root.join(relative).canonicalize())
                        .ok()?;
                    (file.starts_with(&root) && file.is_file()).then_some(file)
                });
                if let Some(file) = resolved {
                    self.missing.remove(&path);
                    self.aliases.insert(path, file);
                    continue;
                }
                self.missing.insert(path.clone(), std::time::Instant::now());
            }
            self.warning = Some(format!("Missing model {}", path.display()));
        }
        if let Some(monitor) = &mut self.imports {
            monitor.update(&mut self.aliases);
        }
        let needed: BTreeSet<_> = self.aliases.values().collect();
        self.assets.retain(|file, asset| {
            if needed.contains(file) {
                return true;
            }
            assets.unload(asset.id);
            self.spare.push(asset.id);
            false
        });
        for file in needed {
            if !self.assets.contains_key(file) {
                let source = DataPath::new(file);
                let slot = if let Some(&id) = self.spare.last() {
                    assets
                        .replace_source(id, source, None, false)
                        .map(|()| self.spare.pop().unwrap())
                } else {
                    assets.reserve_path(source, None, false)
                };
                match slot {
                    Ok(id) => {
                        self.assets.insert(
                            file.clone(),
                            Asset {
                                id,
                                loading: true,
                                shape: None,
                            },
                        );
                    }
                    Err(err) => {
                        self.warning = Some(err.to_string());
                        continue;
                    }
                }
            }
            let asset = self.assets.get_mut(file).unwrap();
            asset.loading = false;
            if let Err(err) = assets.load(asset.id) {
                self.warning = Some(err.to_string());
                continue;
            }
            if let Some(err) = assets.error(asset.id) {
                self.warning = Some(format!("{}: {}", file.display(), err));
            }
            asset.loading = assets.error(asset.id).is_none() && assets.model(asset.id).is_none();
            if let Some(rev) = assets.revision(asset.id)
                && asset.shape.as_ref().is_none_or(|(r, _)| *r != rev)
                && let Some(model) = assets.model(asset.id)
            {
                self.geometry_revision = self.geometry_revision.wrapping_add(1);
                let mesh = coverage::visible_mesh(model);
                // Positive opacity always leaves a blended fragment visible. Only
                // zero opacity needs a second view, sharing the same mesh buffers.
                asset.shape = Some((rev, [mesh.clone().with_opacity(0.), mesh]));
            }
        }
        descriptions
    }
    fn loaded(&self, d: Option<&RenderDescription>) -> Option<(ModelId, &PickMesh)> {
        let d = d?;
        if d.model.is_none() && d.light.is_some() && d.tint.is_none() {
            return Some((ModelId(LAMP), self.lamp.as_ref()?));
        }
        let asset = self.assets.get(self.aliases.get(d.model.as_ref()?)?)?;
        let mesh = &asset.shape.as_ref()?.1[usize::from(d.tint.is_none_or(|c| c[3] > 0.))];
        mesh.bounds()?;
        Some((asset.id, mesh))
    }
}

/// Show the shot while the artist navigates independently. Reuse CPU pick
/// geometry and depth-test the shot without a second GPU render target.
fn camera_inset<'a>(
    editor: &mut Editor,
    scene: &dyn SceneAdapter,
    pose: [f32; 6],
    area: Bounds,
    budget: usize,
    shape: impl std::ops::Fn(&str, &amper_edit::Entity) -> &'a PickMesh,
) {
    if area.width < 360. || area.height < 225. {
        return;
    }
    let [x, y, z, d, yaw, pitch] = pose;
    let target = Vec3::new(x, y, z);
    let q = Quat::from_rotation_y(yaw) * Quat::from_rotation_x(-pitch);
    let view = rh::view::look_at_mat4(target + q * Vec3::Z * d, target, q * Vec3::Y);
    let aspect = area.width / area.height;
    let width = (area.width * 0.32).min(280.);
    let height = width / aspect;
    let size = Vec2::new(width, height);
    let origin = Vec2::new(
        area.x + area.width - width - 14.,
        area.y + area.height - height - 14.,
    );
    let mut film = monitor::Film::new(size, budget);
    let vp = rh::proj::directx::perspective(0.8, aspect, 0.02, 5000.) * view;
    let lines = &mut editor.viewport_lines;
    for y in (0..height as usize).step_by(4) {
        let a = origin + Vec2::Y * (y as f32 + 2.);
        lines.push((a, a + Vec2::X * width, 5., [0.035, 0.055, 0.095, 1.]));
    }
    let border = [
        origin,
        origin + Vec2::X * width,
        origin + size,
        origin + Vec2::Y * height,
    ];
    for i in 0..4 {
        lines.push((border[i], border[(i + 1) % 4], 1.5, [0.24, 0.9, 0.78, 1.]));
    }
    let ids = scene.ids();
    let budget = budget * 48;
    let quota = (budget / ids.len().max(1)).max(1);
    let mut remaining = budget;
    for id in ids {
        if !editor.visible(&id) {
            continue;
        }
        let Some(e) = scene.read(&id) else { continue };
        if e.hidden {
            continue;
        }
        let field = |k: &str| e.components.get("Appearance")?.get(k).map(|f| &f.value);
        if matches!(field("visible"), Some(amper_edit::Value::Bool(false))) {
            continue;
        }
        let copies = match field("copies") {
            Some(amper_edit::Value::Int { value, .. }) => (*value).clamp(0, 128) as usize,
            _ => 1,
        };
        let offset = match field("offset") {
            Some(amper_edit::Value::Vec3(v)) => Vec3::from(*v),
            _ => Vec3::ZERO,
        };
        let tris = shape(&id, &e).triangles();
        let stride = tris.len().div_ceil((quota / copies.max(1)).max(1)).max(1);
        for i in 0..copies {
            let mut t = scene.world_transform(&id, &e);
            t.translation += offset * i as f32;
            let m = vp * glam::Mat4::from(t.affine());
            for tri in tris.iter().step_by(stride).take(remaining) {
                remaining -= 1;
                film.triangle(tri.map(|v| m * v.extend(1.)));
            }
        }
    }
    film.draw(editor, origin, size);
}

// Clip in homogeneous coordinates before dividing by w. This preserves edges
// crossing a dock or the near plane even when neither endpoint is on screen.
pub(super) fn clip_edge(
    mut a: glam::Vec4,
    mut b: glam::Vec4,
    size: Vec2,
    area: Bounds,
) -> Option<(Vec2, Vec2)> {
    let min = Vec2::new(area.x, area.y);
    let max = min + Vec2::new(area.width, area.height);
    let planes = |p: glam::Vec4| {
        let screen = (Vec2::new(p.x, -p.y) + Vec2::splat(p.w)) * 0.5 * size;
        [
            p.z,
            p.w - p.z,
            screen.x - min.x * p.w,
            max.x * p.w - screen.x,
            screen.y - min.y * p.w,
            max.y * p.w - screen.y,
        ]
    };
    let (mut start, mut end) = (0_f32, 1_f32);
    for (u, v) in planes(a).into_iter().zip(planes(b)) {
        if u < 0. && v < 0. {
            return None;
        }
        if u < 0. {
            start = start.max(u / (u - v));
        }
        if v < 0. {
            end = end.min(u / (u - v));
        }
    }
    if start > end {
        return None;
    }
    (a, b) = (a.lerp(b, start), a.lerp(b, end));
    if a.w <= 0. || b.w <= 0. {
        return None;
    }
    let pixel =
        |p: glam::Vec4| ((Vec2::new(p.x, -p.y) / p.w + Vec2::ONE) * size * 0.5).clamp(min, max);
    Some((pixel(a), pixel(b)))
}

#[test]
fn wire_edges_are_clipped_at_both_docks() {
    let edge = clip_edge(
        glam::vec4(-2., 0., 0.5, 1.),
        glam::vec4(2., 0., 0.5, 1.),
        Vec2::splat(100.),
        Bounds {
            x: 20.,
            y: 0.,
            width: 60.,
            height: 100.,
        },
    )
    .unwrap();
    assert!((edge.0.x - 20.).abs() < 0.001 && (edge.1.x - 80.).abs() < 0.001);
}

fn surface_only(e: &amper_edit::Entity) -> bool {
    e.components.contains_key("Decal") || e.components.contains_key("Terrain")
}
impl Desktop {
    fn fit(
        &mut self,
        descriptions: &BTreeMap<String, RenderDescription>,
        area: Bounds,
        selection: bool,
    ) {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = -lo;
        let mut pending = false;
        let mut corners = Vec::new();
        for id in self.scene.ids() {
            if !self.editor.visible(&id) || (selection && !self.editor.selected(&id)) {
                continue;
            }
            let Some(e) = self.scene.inspect(&id) else {
                continue;
            };
            if e.components.contains_key("Terrain") {
                continue;
            }
            let d = descriptions.get(&id);
            let loaded = self.viewport.loaded(d);
            pending |= d
                .and_then(|d| d.model.as_ref())
                .and_then(|path| self.viewport.aliases.get(path))
                .and_then(|file| self.viewport.assets.get(file))
                .is_some_and(|a| a.loading);
            if loaded.is_none() && surface_only(&e) {
                continue;
            }
            let Some((a, b)) = loaded.map_or(&self.mesh, |(_, m)| m).bounds() else {
                continue;
            };
            let t = self
                .script
                .transform(&id)
                .unwrap_or_else(|| self.viewport.physics.resolved(self.scene.as_ref(), &id, &e));
            let xf = t.affine();
            let span = if let Some(fields) = e
                .components
                .get("Appearance")
                .filter(|_| self.backup.is_some())
            {
                use amper_edit::Value;
                match (
                    fields.get("copies").map(|f| &f.value),
                    fields.get("offset").map(|f| &f.value),
                ) {
                    (Some(Value::Int { value, .. }), Some(Value::Vec3(v))) => {
                        Vec3::from(*v) * ((*value).clamp(1, 128) - 1) as f32
                    }
                    _ => Vec3::ZERO,
                }
            } else {
                Vec3::ZERO
            };
            for x in [a.x, b.x] {
                for y in [a.y, b.y] {
                    for z in [a.z, b.z] {
                        let point = xf.transform_point3(Vec3::new(x, y, z));
                        corners.push(point);
                        if span != Vec3::ZERO {
                            corners.push(point + span);
                        }
                        lo = lo.min(point).min(point + span);
                        hi = hi.max(point).max(point + span);
                    }
                }
            }
        }
        if lo.is_finite() {
            self.camera
                .fit_corners(lo, hi, corners, area, self.viewport.options.get().ortho);
        }
        self.viewport.pending_frame = selection && pending;
        self.viewport.fitted = !pending;
    }

    pub(super) fn pending_bake(&self) -> bool {
        self.viewport.bake.borrow().pending(self.editor.scene_saves)
    }

    pub(super) fn close_bake_result(&self) -> Result<(), String> {
        self.viewport.bake.borrow().closing_result()
    }

    pub(super) fn viewport(&mut self, cx: &mut PresentCx<'_>) {
        let descriptions = self.viewport.sync(
            cx.assets,
            self.editor.project.as_ref().unwrap(),
            self.scene.as_ref(),
        );
        let mut empty = cinematic::Requests::default();
        let mut requests = self.backup.as_ref().map(|b| b.shot.requests.borrow_mut());
        let request = requests.as_deref_mut().unwrap_or(&mut empty);
        let models = request
            .animations
            .keys()
            .filter_map(|id| Some((id.clone(), self.viewport.loaded(descriptions.get(id))?.0)))
            .collect();
        let path = self
            .backup
            .as_ref()
            .map_or_else(|| self.scene.path(), |b| b.scene.path());
        if let Err(err) = self.viewport.playback.present(
            cx,
            request,
            &models,
            path.parent().unwrap_or(Path::new(".")),
        ) {
            self.viewport.warning = Some(err.to_string())
        }
        drop(requests);
        if self.backup.is_none() {
            self.viewport
                .bake
                .borrow_mut()
                .update(self, cx, &descriptions);
        }
        let area = self.editor.viewport_bounds(cx.size);
        let selection = self.editor.frame_request.take().is_some() || self.viewport.pending_frame;
        let transforming = self.editor.transforming();
        // present_by_id refreshes visibility before the normal draw. Only
        // framing and wireframe need it before processing input.
        if (!transforming && (selection || !self.viewport.fitted))
            || self.viewport.options.get().display == Display::Wire
        {
            self.editor.sync_visibility(self.scene.as_ref());
        }
        if !transforming && (selection || !self.viewport.fitted) {
            let old = (self.camera.target, self.camera.distance);
            self.fit(&descriptions, area, selection);
            if selection && !cx.reduce_motion {
                self.navigation
                    .focus(self.camera.target, self.camera.distance);
                (self.camera.target, self.camera.distance) = old;
            }
        }
        let mut o = self.viewport.options.get();
        let camera = &mut self.camera;
        let (cursor, wheel, drag) = self.editor.viewport_input(cx, self.orbit);
        let inside = cursor.filter(|p| {
            !transforming
                && p.x >= area.x
                && p.y >= area.y
                && p.x < area.x + area.width
                && p.y < area.y + area.height
        });
        let right = self
            .editor
            .context_action
            .is_some_and(|id| self.editor.viewport_input(cx, id).2);
        let was_flying = self.navigation.speed().is_some();
        let look = self.navigation.look(
            right && !transforming && !self.editor.editing_text(),
            inside,
            cursor,
            wheel,
        );
        let orbit = self.editor.take_compass_orbit();
        if orbit != Vec2::ZERO {
            o.aligned = None;
            camera.yaw -= orbit.x * 0.007;
            camera.pitch = (camera.pitch + orbit.y * 0.007)
                .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
        }
        let view_request = self
            .editor
            .orientation_widget(camera.orientation(), self.navigation.speed());
        let dt = cx.time.real_dt.min(0.1);
        self.editor
            .consume_flight_keys(cx, was_flying || look.is_some(), inside.is_some());
        let cancel = camera.keys.iter().any(|k| {
            matches!(
                k,
                ArrowUp
                    | ArrowDown
                    | ArrowLeft
                    | ArrowRight
                    | KeyI
                    | KeyJ
                    | KeyK
                    | KeyH
                    | KeyU
                    | KeyO
            )
        }) || drag
            || look.is_some()
            || orbit != Vec2::ZERO
            || view_request.is_some()
            || o.axis.is_some()
            || inside.is_some() && wheel != 0.;
        if cancel && self.viewport.pending_frame {
            self.viewport.pending_frame = false;
            self.viewport.fitted = true;
        }
        self.navigation.update_focus(
            &mut camera.target,
            &mut camera.distance,
            dt,
            cx.reduce_motion || cancel || transforming,
        );
        if let Some(delta) = look {
            // Forward flight needs perspective after snapping to an axis.
            o.ortho = false;
            let eye = camera.target + camera.offset();
            camera.yaw -= delta.x * 0.005;
            camera.pitch = (camera.pitch + delta.y * 0.005)
                .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
            camera.target = eye - camera.offset()
                + camera.orientation() * self.navigation.flight(&camera.keys, dt);
            o.aligned = None;
        } else if inside.is_some() && wheel != 0. {
            camera.distance = (camera.distance * (-wheel * 0.0015).exp()).clamp(0.08, 3000.);
        }
        if !self.editor.tree_keys()
            && camera
                .keys
                .iter()
                .any(|k| matches!(k, ArrowLeft | ArrowRight | ArrowUp | ArrowDown))
        {
            o.aligned = None;
        }
        if let Some(p) = inside.filter(|_| drag) {
            if let Some(prev) = self.viewport.drag.replace(p) {
                let delta = p - prev;
                if held(Action::Extend, &camera.keys) {
                    camera.target += camera.orientation()
                        * Vec3::new(-delta.x, delta.y, 0.)
                        * (2. * camera.distance * 0.4_f32.tan() / area.height.max(1.));
                } else {
                    o.aligned = None;
                    camera.yaw -= delta.x * 0.007;
                    camera.pitch = (camera.pitch + delta.y * 0.007)
                        .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
                }
            }
        } else {
            self.viewport.drag = None;
        }
        self.viewport.options.set(o);
        if let Some(axis) = o.axis.take() {
            o.aligned = Some(axis);
            (camera.yaw, camera.pitch) = match axis {
                1 => (0., std::f32::consts::FRAC_PI_2),
                2 => (0., 0.),
                _ => (std::f32::consts::FRAC_PI_2, 0.),
            };
            self.viewport.options.set(o);
        }
        if let Some(axis) = view_request {
            if axis == Vec3::ZERO {
                o.ortho = !o.ortho;
            } else {
                camera.yaw = if axis.y != 0. {
                    0.
                } else {
                    axis.x.atan2(axis.z)
                };
                camera.pitch = axis.y * std::f32::consts::FRAC_PI_2;
                o.aligned = Some(if axis.y != 0. {
                    1
                } else if axis.z != 0. {
                    2
                } else {
                    3
                });
                o.ortho = true;
            }
            self.viewport.options.set(o);
        }
        let view = rh::view::look_at_mat4(
            camera.target + camera.offset(),
            camera.target,
            camera.orientation() * Vec3::Y,
        );
        let aspect = area.width.max(1.) / area.height.max(1.);
        let h = camera.distance * 0.4_f32.tan();
        let w = h * aspect;
        let proj = if o.ortho {
            rh::proj::directx::orthographic(-w, w, -h, h, 0.02, 5000.)
        } else {
            rh::proj::directx::perspective(0.8, aspect, 0.02, 5000.)
        };
        // Map the dock-free viewport into the full render target. Unprojection
        // uses this same matrix, including its off-axis translation.
        let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
        cx.scene.viewport_clip = Some([
            area.x / size.x,
            area.y / size.y,
            (area.x + area.width) / size.x,
            (area.y + area.height) / size.y,
        ]);
        let extent = Vec2::new(area.width.max(1.), area.height.max(1.));
        let offset =
            ((Vec2::new(area.x, area.y) * 2. + extent) / size - Vec2::ONE) * Vec2::new(1., -1.);
        let proj = glam::Mat4::from_translation(offset.extend(0.))
            * glam::Mat4::from_scale((extent / size).extend(1.))
            * proj;
        cx.camera.set_matrices(view, proj);
        let vp = proj * view;
        self.editor.plugin_handle = None;
        self.editor.plugin_gizmo = None;
        if self.backup.is_none()
            && self.plugins.ready()
            && let Some(id) = &self.editor.selected
            && self.editor.visible(id)
            && let Some(e) = self.scene.read(id)
        {
            let m = vp * glam::Mat4::from(self.scene.world_transform(id, &e).affine());
            let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
            for (ext, gizmo) in self
                .plugins
                .registry
                .active
                .values()
                .flat_map(|ext| ext.gizmos.iter().map(move |g| (ext, g)))
            {
                if gizmo
                    .component
                    .as_ref()
                    .is_some_and(|k| !e.components.contains_key(k))
                {
                    continue;
                }
                for (index, line) in gizmo.lines.iter().enumerate() {
                    let [a, b] = line.map(|v| m * Vec3::from(v).extend(1.));
                    if let Some((x, y)) = clip_edge(a, b, size, area) {
                        let mut width = 2.;
                        if let Some(key) = &gizmo.handle {
                            let center = (x + y) * 0.5;
                            let hover = inside.is_some_and(|p| p.distance_squared(center) < 64.);
                            let half = Vec2::new(if hover { 6. } else { 4. }, 0.);
                            self.editor.viewport_lines.push((
                                center - half,
                                center + half,
                                half.x * 2.,
                                gizmo.color,
                            ));
                            if hover {
                                self.editor.plugin_handle = Some((key.clone(), Vec2::X));
                            }
                        }
                        for h in gizmo.handles.iter().filter(|h| h.segment == index) {
                            let center = if h.secondary { x } else { y };
                            let hover = inside.is_some_and(|p| p.distance_squared(center) < 64.);
                            let radius = if hover {
                                6.
                            } else if h.secondary {
                                3.
                            } else {
                                4.
                            };
                            self.editor.viewport_lines.push((
                                center,
                                center + Vec2::X * 0.01,
                                2. * radius,
                                gizmo.color,
                            ));
                            if hover {
                                self.editor.plugin_handle = Some((
                                    h.property.clone(),
                                    (y - x).try_normalize().unwrap_or(Vec2::X),
                                ));
                            }
                        }
                        if let Some(label) = &gizmo.click
                            && let Some(point) = inside
                        {
                            let edge = y - x;
                            let nearest = x + edge
                                * ((point - x).dot(edge) / edge.length_squared().max(0.001))
                                    .clamp(0., 1.);
                            if point.distance_squared(nearest) < 36.
                                && let Some(tool) = ext.tools.iter().find(|t| &t.label == label)
                            {
                                width = 4.;
                                self.editor.plugin_gizmo =
                                    Some(self.plugins.gizmo_action(tool.clone()));
                            }
                        }
                        self.editor.viewport_lines.push((x, y, width, gizmo.color));
                    }
                }
            }
        }
        // Unbaked surfaces cannot supply pick triangles. Never draw or pick a solid proxy.
        let empty = PickMesh::new(Vec::new());
        // Live gameplay already steps its own physics world.
        if self.playing && o.simulate {
            o.simulate = false;
            self.viewport.options.set(o);
            self.viewport.warning = Some("Stop gameplay before simulating physics".into());
        }
        if let Some(convex) = o.generate.take() {
            self.viewport.options.set(o);
            self.viewport.physics.warning = None;
            if o.simulate {
                self.viewport.physics.warning =
                    Some("Reset simulation before generating a collider".into());
            } else if let Err(e) =
                physics::generate(&mut self.editor, self.scene.as_mut(), convex, |id| {
                    self.viewport.loaded(descriptions.get(id)).map(|(_, m)| m)
                })
            {
                self.viewport.physics.warning = Some(e);
            }
        }
        let pressed = self.editor.viewport_pressed(cx, self.pointer);
        let held = self.editor.viewport_input(cx, self.pointer).2;
        let frame = physics::Frame {
            vp,
            size,
            area,
            cursor,
            held,
            pressed,
            dt,
            debug: o.debug,
            simulate: o.simulate,
            limit: match cx.render.preset().unwrap_or_default() {
                Preset::Medium => 24000,
                Preset::High => 96000,
                _ => 6000,
            },
        };
        if let Err(e) = self
            .viewport
            .physics
            .update(&mut self.editor, self.scene.as_mut(), frame)
        {
            self.viewport.physics.warning = Some(e);
            o.simulate = false;
            self.viewport.options.set(o);
        }
        if let Some(error) = &self.viewport.physics.warning {
            self.viewport.warning = Some(error.clone());
        }
        let shape = |id: &str, entity: &amper_edit::Entity| {
            self.viewport.loaded(descriptions.get(id)).map_or_else(
                || {
                    if surface_only(entity) {
                        &empty
                    } else {
                        &self.mesh
                    }
                },
                |(_, m)| m,
            )
        };
        let mut candidates = self.scene.component_ids(&["NavigationRegion"]);
        candidates.sort_by_key(|id| !self.editor.selected(id));
        let region = candidates.into_iter().find_map(|id| {
            self.scene
                .inspect(&id)?
                .components
                .get("NavigationRegion")
                .cloned()
                .map(|fields| (id, fields))
        });
        o.nav = region.is_some();
        if let Some((owner, _)) = region {
            let revision = (
                self.scene.edit_revision(),
                self.scene.asset_revision(),
                self.viewport.geometry_revision,
            );
            if (revision != self.nav_mesh.revision || owner != self.nav_mesh.owner)
                && !self.nav_mesh.edges.is_empty()
            {
                self.nav_mesh = Default::default();
                if !o.route && !o.bake {
                    self.editor.property_error("Scene changed. Bake again.");
                }
            }
            if self.nav_job.as_ref().is_some_and(|j| {
                j.owner != owner || j.revision != revision || j.file != self.scene.path() || o.bake
            }) {
                self.nav_job = None;
                o.route = false;
                o.bake = false;
                self.editor.property_error("Navigation bake cancelled.");
            }
            if self.nav_job.is_none() && (o.bake || (o.route && self.nav_mesh.edges.is_empty())) {
                self.nav_job = Some(navigation::bake(
                    self.scene.as_ref(),
                    shape,
                    owner,
                    revision,
                    o.bake && !o.nav_shot,
                    |id| {
                        let d = descriptions.get(id);
                        d.is_none_or(|v| v.model.is_none()) || self.viewport.loaded(d).is_some()
                    },
                ));
                o.bake = false;
            }
            if let Some(result) = self.nav_job.as_mut().and_then(navigation::Bake::poll) {
                self.nav_job = None;
                match result {
                    Ok(mesh) => self.nav_mesh = mesh,
                    Err(e) => {
                        o.route = false;
                        self.nav_mesh = Default::default();
                        self.editor.property_error(&e);
                    }
                }
            }
            let mesh = &mut self.nav_mesh;
            if self.nav_job.is_none() && o.route && mesh.path.is_empty() {
                o.route = false;
                self.editor
                    .property_error(mesh.route_error.unwrap_or("No route. Check endpoints."));
            }
            if !o.route {
                mesh.reset();
            } else {
                mesh.playing = true;
            }
            let mut line = |a: Vec3, b: Vec3, w, color| {
                if let Some((x, y)) = clip_edge(vp * a.extend(1.), vp * b.extend(1.), size, area) {
                    self.editor.viewport_lines.push((x, y, w, color))
                }
            };
            let limit = match cx.render.preset().unwrap_or_default() {
                Preset::Medium => 24000,
                Preset::High => 96000,
                _ => 6000,
            };
            for &[a, b] in mesh.edges.iter().take(limit) {
                line(a, b, 1.5, [0.13, 0.95, 0.72, 0.85]);
            }
            if o.route {
                for pair in mesh.path.windows(2) {
                    line(pair[0], pair[1], 3., [1., 0.75, 0.16, 1.]);
                }
                if let Some(p) = mesh.marker() {
                    line(p, p + Vec3::Y * 0.35, 6., [1., 0.86, 0.35, 1.]);
                }
            }
        } else {
            self.nav_job = None;
            self.nav_mesh = Default::default();
            o.route = false;
        }
        o.progress = self.nav_job.as_ref().map(navigation::Bake::percent);
        self.viewport.options.set(o);
        if let Some((pose, false)) = self.backup.as_ref().and_then(|b| b.shot.output.get()) {
            let budget = match cx.render.preset().unwrap_or_default() {
                Preset::High => 4096,
                Preset::Medium => 1536,
                _ => 512,
            };
            camera_inset(
                &mut self.editor,
                self.scene.as_ref(),
                pose,
                area,
                budget,
                shape,
            );
        }
        for id in self.scene.component_ids(&["OccluderBox", "OccluderQuad"]) {
            if !self.editor.visible(&id) {
                continue;
            }
            let Some(e) = self.scene.inspect(&id) else {
                continue;
            };
            if surface_only(&e) && self.viewport.loaded(descriptions.get(&id)).is_none() {
                continue;
            }
            if descriptions
                .get(&id)
                .and_then(|d| d.tint)
                .is_some_and(|t| t[3] < 1.)
            {
                continue;
            }
            if self.backup.is_some()
                && let Some(fields) = e.components.get("Appearance")
            {
                use amper_edit::Value;
                let value = |k: &str| fields.get(k).map(|f| &f.value);
                if matches!(value("visible"), Some(Value::Bool(false)))
                    || matches!(value("copies"),Some(Value::Int{value,..}) if *value<=0)
                    || matches!(value("tint"),Some(Value::Color(v)) if v[3]<1.)
                {
                    continue;
                }
            }
            let first = cx.scene.occluders.faces().len();
            for name in ["OccluderBox", "OccluderQuad"] {
                use amper_edit::Value;
                let Some(fields) = e.components.get(name) else {
                    continue;
                };
                if !matches!(
                    fields.get("enabled").map(|f| &f.value),
                    Some(Value::Bool(true))
                ) {
                    continue;
                }
                if let Some(Value::Vec3(size)) = fields.get("size").map(|f| &f.value) {
                    let offset = match fields.get("offset").map(|f| &f.value) {
                        Some(Value::Vec3(v)) => Vec3::from(*v),
                        _ => Vec3::Y * 0.5,
                    };
                    cx.scene.occluders.authored(
                        self.scene.world_transform(&id, &e).affine().into(),
                        offset,
                        (*size).into(),
                        name == "OccluderBox",
                    );
                }
            }

            if self.editor.selected(&id) || o.display == Display::Occlusion {
                for face in &cx.scene.occluders.faces()[first..] {
                    let v = face.vertices();
                    for (a, b) in v.iter().zip(v.iter().cycle().skip(1)) {
                        if let Some((x, y)) =
                            clip_edge(vp * a.extend(1.), vp * b.extend(1.), size, area)
                        {
                            self.editor
                                .viewport_lines
                                .push((x, y, 2., [0.2, 1., 0.66, 1.]));
                        }
                    }
                }
            }
        }
        // GI extents are world aligned, independent of the model transform.
        for id in self.editor.selection().cloned().collect::<Vec<_>>() {
            if !self.editor.visible(&id) {
                continue;
            }
            let Some(e) = self.scene.inspect(&id) else {
                continue;
            };
            for (name, color) in [
                ("GI Volume", [0.3, 0.88, 1., 1.]),
                ("GI Box", [1., 0.72, 0.18, 1.]),
            ] {
                let Some(amper_edit::Value::Vec3(extent)) = e
                    .components
                    .get(name)
                    .and_then(|c| c.get("half_size"))
                    .map(|f| &f.value)
                else {
                    continue;
                };
                let corner = |i: usize| {
                    let mut point = self.scene.world_transform(&id, &e).translation;
                    for axis in 0..3 {
                        point[axis] += if i & (1 << axis) == 0 {
                            -extent[axis]
                        } else {
                            extent[axis]
                        };
                    }
                    vp * point.extend(1.)
                };
                let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
                for i in 0..8 {
                    for bit in [1, 2, 4] {
                        if i & bit == 0
                            && let Some((a, b)) = clip_edge(corner(i), corner(i | bit), size, area)
                        {
                            self.editor.viewport_lines.push((a, b, 1.5, color));
                        }
                    }
                }
            }
        }
        if self.backup.is_none()
            && let Some(walls) = self.viewport.bake.borrow().valid()
        {
            cx.scene.occluders.clone_from(walls);
        }
        if o.display == Display::Occlusion {
            let mut buffer = amper_render::occlusion::DepthBuffer::default();
            buffer.rasterize(
                &cx.scene.occluders,
                vp,
                cx.render.preset().unwrap_or_default(),
            );
            let (w, h, pixels) = buffer.debug_view();
            if w > 0 {
                let cell = size / Vec2::new(w as f32, h as f32);
                for (y, row) in pixels.chunks_exact(w).enumerate() {
                    let mut x = 0;
                    for run in row.chunk_by(|a, b| a == b) {
                        if run[0] > 0 {
                            let a = Vec2::new(x as f32, y as f32 + 0.5) * cell;
                            self.editor.viewport_lines.push((
                                a,
                                a + Vec2::X * cell.x * run.len() as f32,
                                cell.y,
                                [0., 0.65 + run[0] as f32 / 800., 0.5, 0.45],
                            ));
                        }
                        x += run.len();
                    }
                }
            }
        }
        if camera.keys.contains(&KeyB) || self.scatter.active() {
            let held = camera.keys.contains(&KeyB)
                && !self.editor.editing_text()
                && !self.editor.terrain_edit;
            let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
            let cursor = inside.filter(|_| held);
            if let Err(e) = self.scatter.update(
                &mut self.editor,
                self.scene.as_mut(),
                self.terrain.as_ref(),
                |id, entity| {
                    if descriptions.get(id).is_some_and(|d| d.model.is_some())
                        && self.viewport.loaded(descriptions.get(id)).is_none()
                    {
                        &empty
                    } else {
                        shape(id, entity)
                    }
                },
                scatter::Pointer {
                    cursor,
                    held,
                    vp,
                    size,
                },
            ) {
                self.editor.property_error(&e.to_string());
            }
        }
        let mut reduced = false;
        if o.display == Display::Wire {
            let size = Vec2::new(cx.size[0] as f32, cx.size[1] as f32);
            let limit = match cx.render.preset().unwrap_or_default() {
                Preset::Medium => 24000,
                Preset::High => 96000,
                _ => 6000,
            };
            // Reject bounds outside any of the six dock-free clipping planes
            // before sharing the line budget. Selected models are processed first.
            let mut ids: Vec<_> = self
                .scene
                .ids()
                .into_iter()
                .filter_map(|id| {
                    if !self.editor.visible(&id) {
                        return None;
                    }
                    let entity = self.scene.inspect(&id)?;
                    let mut transform =
                        self.viewport
                            .physics
                            .resolved(self.scene.as_ref(), &id, &entity);
                    if self.playing
                        && let Some(i) = self.hot.as_ref().and_then(|g| g.instance(&id))
                    {
                        transform.translation += Vec3::from(i.offset);
                        if let Some(q) = self.hot.as_ref().and_then(|g| g.rotation(i.id_hash)) {
                            transform.rotation = glam::Quat::from_array(q);
                        }
                    }
                    let m = vp * glam::Mat4::from(transform.affine());
                    let (a, b) = shape(&id, &entity).bounds()?;
                    let mut outside = 0x3fu8;
                    for x in [a.x, b.x] {
                        for y in [a.y, b.y] {
                            for z in [a.z, b.z] {
                                let p = m * glam::vec4(x, y, z, 1.);
                                let xy = (Vec2::new(p.x, -p.y) + Vec2::splat(p.w)) * size * 0.5;
                                let tests = [
                                    p.z < 0.,
                                    p.z > p.w,
                                    xy.x < area.x * p.w,
                                    xy.x > (area.x + area.width) * p.w,
                                    xy.y < area.y * p.w,
                                    xy.y > (area.y + area.height) * p.w,
                                ];
                                outside &=
                                    tests.into_iter().fold(0, |bits, v| bits * 2 + u8::from(v));
                            }
                        }
                    }
                    (outside == 0).then_some((id, m))
                })
                .collect();
            ids.sort_by_key(|(id, _)| !self.editor.selected(id));
            let weights = ids
                .iter()
                .map(|(id, _)| if self.editor.selected(id) { 2 } else { 1 })
                .sum::<usize>()
                .max(1);
            for (id, m) in ids {
                if self.editor.viewport_lines.len() + 3 > limit {
                    reduced = true;
                    break;
                }
                let color = if self.editor.selected(&id) {
                    [1., 0.68, 0.12, 1.]
                } else {
                    [0.45, 0.78, 1., 0.65]
                };
                let Some(entity) = self.scene.inspect(&id) else {
                    continue;
                };
                let tris = shape(&id, &entity).triangles();
                let weight = if self.editor.selected(&id) { 2 } else { 1 };
                let quota = (limit * weight / (3 * weights)).max(1);
                let stride = tris.len().div_ceil(quota).max(1);
                reduced |= stride > 1;
                for tri in tris.iter().step_by(stride) {
                    if self.editor.viewport_lines.len() + 3 > limit {
                        reduced = true;
                        break;
                    }
                    let [a, b, c] = tri.map(|v| m * v.extend(1.));
                    for (p, q) in [(a, b), (b, c), (c, a)] {
                        if let Some((x, y)) = clip_edge(p, q, size, area) {
                            self.editor.viewport_lines.push((x, y, 1., color));
                        }
                    }
                }
            }
        }
        if o.simulate {
            let mut playback = physics::Playback(&self.viewport.physics, self.scene.as_ref());
            self.editor
                .present_by_id(cx, &mut playback, vp, self.pointer, shape);
        } else if let Some(game) = &mut self.hot {
            let mut live = game.editor_scene(self.scene.as_mut(), self.playing);
            // Live history can contain runtime-only fields and must never replay on disk.
            if self.playing {
                std::mem::swap(&mut self.editor.history, &mut self.live_history);
            }
            self.editor
                .present_by_id(cx, &mut live, vp, self.pointer, shape);
            if self.playing {
                std::mem::swap(&mut self.editor.history, &mut self.live_history);
            }
        } else {
            self.editor
                .present_by_id(cx, self.scene.as_mut(), vp, self.pointer, shape);
        }
        if let Some(terrain) = &self.terrain {
            terrain.region(cx, camera.target);
            terrain.viewport(cx, &mut self.editor, vp);
            let voxelize = o.display == Display::Lit
                && self.scene.ids().into_iter().any(|id| {
                    self.editor.visible(&id)
                        && self
                            .scene
                            .read(&id)
                            .is_some_and(|e| e.components.contains_key("GI Volume"))
                });
            terrain.draw(cx, vp, voxelize);
            if let Some(point) = terrain.take_focus() {
                camera.target = point;
            }
        }
        if reduced {
            self.viewport
                .warning
                .get_or_insert_with(|| "Wireframe simplified for this quality preset".into());
        }
        let mut lighting = LightingFrame::default();
        lighting.sun.direction = Vec3::new(0.5, 1., 0.6).normalize();
        lighting.sun.color = Vec3::splat(1.1);
        lighting.sh[0] = Vec3::splat(0.36);
        let mut hour = None;
        self.viewport.environment.select(
            &mut o,
            self.scene.as_ref(),
            self.editor.selected.as_deref(),
        );
        if let Some(warning) = self.viewport.environment.warning() {
            self.viewport.warning = Some(warning.to_owned());
        }
        let preview = self.viewport.environment.preview(&mut o);
        o.save = false;
        self.viewport.options.set(o);
        if o.display == Display::Lit && !matches!(preview, Ok(None)) {
            match preview {
                Ok(Some((source, time))) => {
                    hour = time;
                    cx.scene.set_sky(source);
                    // Inherit the scene medium independently of the camera that
                    // happened to allocate the fog pass at startup.
                    let (density, ambient) = self
                        .scene
                        .environment()
                        .map_or((0., [0.12, 0.16, 0.24]), |env| (env.fog_density, env.sky));
                    cx.scene.set_fog_medium(density, ambient);
                    o.effects.apply(cx.scene, ambient);
                }
                Err(e) => {
                    self.viewport.warning = Some(e);
                    cx.scene.skip_fog();
                }
                Ok(None) => unreachable!(),
            }
        } else if o.neutral || o.display != Display::Lit {
            cx.scene.skip_fog();
        } else if let Some(env) = self.scene.environment() {
            cx.scene.set_background(env.sky);
            if env.fog_density > 0. {
                cx.scene.set_fog_medium(env.fog_density, env.sky);
            } else {
                cx.scene.skip_fog();
            }
            lighting.sh[0] = env.ambient.into();
        } else {
            cx.scene.skip_fog();
        }
        if self.playing
            && let Some(game) = &self.hot
        {
            for v in game.visuals() {
                cx.scene.mesh(
                    ModelId(BOX),
                    glam::Affine3A::from_scale_rotation_translation(
                        v.scale.into(),
                        glam::Quat::from_array(v.rotation),
                        v.position.into(),
                    ),
                    &Look {
                        color: v.color,
                        ..Default::default()
                    },
                );
            }
        }
        use amper_render::multimesh::{MultiMesh, Placement};
        let mut scattered = BTreeMap::new();
        let mut blockers = Vec::new();
        let mut suns = 0;
        let mut submit = |id: &str, e: &amper_edit::Entity| {
            if !self.editor.visible(id) {
                return;
            }
            if o.display == Display::Lit {
                use amper_edit::Value;
                use amper_render::gi::{DebugView, MAX_SOLIDS, Solid, Volume};
                let center = self.scene.world_transform(id, e).translation;
                for name in ["GI Volume", "GI Box"] {
                    let Some(fields) = e.components.get(name) else {
                        continue;
                    };
                    let field = |k: &str| fields.get(k).map(|f| &f.value);
                    let Some(Value::Vec3(extent)) = field("half_size") else {
                        continue;
                    };
                    let half_extent = Vec3::from(*extent);
                    if !half_extent.is_finite() || half_extent.min_element() <= 0. {
                        self.viewport
                            .warning
                            .get_or_insert_with(|| "GI needs positive half extents".into());
                        continue;
                    }
                    if name == "GI Box" {
                        if cx.scene.gi_solids.len() == MAX_SOLIDS {
                            self.viewport
                                .warning
                                .get_or_insert_with(|| "GI box limit reached (24)".into());
                        } else if let Some(Value::Color(rgb)) = field("albedo") {
                            cx.scene.gi_solids.push(Solid {
                                center,
                                half_extent,
                                albedo: Vec3::from_slice(rgb).clamp(Vec3::ZERO, Vec3::ONE),
                            });
                        }
                        continue;
                    }
                    let number = |k| match field(k) {
                        Some(Value::Number(x)) => *x as f32,
                        _ => 0.,
                    };
                    let volume = Volume {
                        center,
                        half_extent,
                        spacing: number("spacing"),
                        gain: number("gain"),
                        budget_us: if field("update_budget").is_some() {
                            (number("update_budget").clamp(0., 8.) * 1000.).round() as u32
                        } else {
                            number("budget_us") as u32
                        },
                    };
                    let debug = match field("debug") {
                        Some(Value::Choice { selected, .. }) if selected == "Probes" => {
                            DebugView::Probes
                        }
                        Some(Value::Choice { selected, .. }) if selected == "Irradiance" => {
                            DebugView::Irradiance
                        }
                        _ => DebugView::Off,
                    };
                    if volume.validate().is_err() || cx.scene.gi_secondary.is_some() {
                        self.viewport.warning.get_or_insert_with(|| {
                            "Use up to two GI volumes with positive spacing".into()
                        });
                    } else {
                        if cx.scene.gi_volume.is_some() {
                            cx.scene.gi_secondary = Some(volume);
                            continue;
                        }
                        cx.scene.gi_volume = Some((volume, debug));
                        if matches!(field("bake_probes"), Some(Value::Bool(true))) {
                            if self.viewport.gi_capture.is_none() {
                                let request = amper_render::gi::BakeRequest::default();
                                cx.scene.gi_capture = Some(request.clone());
                                self.viewport.gi_capture = Some(request);
                            }
                            if !self.viewport.gi_saved
                                && let Some(result) =
                                    self.viewport.gi_capture.as_ref().and_then(|r| r.get())
                            {
                                let save = || -> Result<PathBuf, String> {
                                    let root = self
                                        .editor
                                        .project
                                        .as_ref()
                                        .and_then(|p| p.asset_roots.first())
                                        .ok_or("No project asset root")?;
                                    let scene = self
                                        .scene
                                        .path()
                                        .file_stem()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or("scene");
                                    let json = result.as_ref().map_err(Clone::clone)?.to_json();
                                    let mut temp = tempfile::NamedTempFile::new_in(root)
                                        .map_err(|e| e.to_string())?;
                                    std::io::Write::write_all(&mut temp, json.as_bytes())
                                        .map_err(|e| e.to_string())?;
                                    for version in 1..=999 {
                                        let path = root.join(format!("{scene}-{version}.gi.json"));
                                        match temp.persist_noclobber(&path) {
                                            Ok(_) => return Ok(path),
                                            Err(err)
                                                if err.error.kind()
                                                    == std::io::ErrorKind::AlreadyExists =>
                                            {
                                                temp = err.file
                                            }
                                            Err(err) => return Err(err.to_string()),
                                        }
                                    }
                                    Err("All 999 probe filenames are in use".into())
                                };
                                self.viewport.warning = Some(match save() {
                                    Ok(path) => format!("Saved {}", path.display()),
                                    Err(e) => e,
                                });
                                self.viewport.gi_saved = true;
                            }
                        } else {
                            self.viewport.gi_capture = None;
                            self.viewport.gi_saved = false;
                        }
                        cx.scene.gi_sky = Vec3::splat(number("sky"));
                        cx.scene.gi_open_world =
                            matches!(field("open_world"), Some(Value::Bool(true)));
                        if let Some(Value::Choice { selected, .. }) = field("preset") {
                            cx.scene.gi_rays = match selected.as_str() {
                                "Low" => 16,
                                "High" => 64,
                                "Ultra" => 128,
                                _ => 32,
                            };
                        }
                    }
                }
            }
            if e.components.contains_key("Terrain") {
                return;
            }
            let d = descriptions.get(id);
            if surface_only(e) && self.viewport.loaded(d).is_none() {
                return;
            }
            let mut t = self
                .script
                .transform(id)
                .unwrap_or_else(|| self.viewport.physics.resolved(self.scene.as_ref(), id, e));
            if self.playing
                && let Some(instance) = self.hot.as_ref().and_then(|game| game.instance(id))
            {
                if self
                    .hot
                    .as_ref()
                    .is_some_and(|g| g.hidden(instance.id_hash))
                {
                    return;
                }
                t.translation += Vec3::from(instance.offset);
                if let Some(q) = self.hot.as_ref().and_then(|g| g.rotation(instance.id_hash)) {
                    t.rotation = glam::Quat::from_array(q);
                }
                if let Some(rig) = self.rigs.get_mut(id)
                    && let Some(state) = self.hot.as_ref().and_then(|g| g.rig(instance.id_hash))
                {
                    match rig.draw(cx, t.affine(), state) {
                        Ok(()) => return,
                        Err(msg) => self.viewport.warning = Some(msg),
                    }
                }
            }
            if o.display == Display::Lit
                && let Some(l) = d.and_then(|d| d.light)
            {
                match l.kind {
                    LightKind::Directional => {
                        if let Some(sun) = std::iter::once(&mut lighting.sun)
                            .chain(&mut lighting.additional)
                            .nth(suns)
                        {
                            sun.direction = t.rotation * Vec3::Y;
                            sun.color = Vec3::from(l.color) * l.power.max(0.);
                            suns += 1;
                        } else {
                            self.viewport.warning.get_or_insert_with(|| {
                                "Directional light limit reached (5)".into()
                            });
                        }
                    }
                    LightKind::Point | LightKind::Spot { .. } => {
                        let light = PointLight {
                            position: t.translation,
                            color: l.color,
                            intensity: l.power,
                            radius: l.range,
                        };
                        let shadow = e.components["Light"]
                            .get("shadows")
                            .is_some_and(|f| matches!(f.value, amper_edit::Value::Bool(true)));
                        let key = || {
                            use std::hash::{DefaultHasher, Hash, Hasher};
                            let mut hash = DefaultHasher::new();
                            id.hash(&mut hash);
                            hash.finish()
                        };
                        if let LightKind::Spot { half_angle_radians } = l.kind {
                            let axis = t.rotation * -Vec3::Z;
                            if let Some(amper_edit::Value::Number(width)) =
                                e.components["Light"].get("penumbra").map(|f| &f.value)
                            {
                                cx.scene.spot_light_with_penumbra(
                                    light,
                                    axis,
                                    half_angle_radians,
                                    *width as f32,
                                    shadow.then(key),
                                );
                            } else if shadow {
                                cx.scene
                                    .shadowed_spot_light(key(), light, axis, half_angle_radians)
                            } else {
                                cx.scene.spot_light(light, axis, half_angle_radians)
                            }
                        } else if shadow {
                            cx.scene.shadowed_point_light(key(), light)
                        } else {
                            cx.scene.light(light)
                        }
                    }
                }
            }
            if self.editor.selected(id)
                && let Some(l) = d.and_then(|d| d.light)
                && let LightKind::Spot { half_angle_radians } = l.kind
            {
                spot_gizmo(
                    cx.scene,
                    t.translation,
                    t.rotation,
                    l.range,
                    half_angle_radians,
                );
            }
            if o.display == Display::Wire
                || (self.backup.is_none() && self.viewport.bake.borrow().only(id))
            {
                return;
            }
            if self.backup.is_some() && e.components.contains_key("Appearance") {
                use amper_edit::Value;
                let field = |k: &str| e.components.get("Appearance")?.get(k).map(|f| &f.value);
                if matches!(field("visible"), Some(Value::Bool(false))) {
                    return;
                }
                let [r, g, b, opacity] = match field("tint") {
                    Some(Value::Color(v)) => *v,
                    _ => [0.22, 0.68, 0.83, 1.],
                };
                let copies = match field("copies") {
                    Some(Value::Int { value, .. }) => (*value).clamp(0, 128),
                    _ => 1,
                };
                let offset = match field("offset") {
                    Some(Value::Vec3(v)) => Vec3::from(*v),
                    _ => Vec3::ZERO,
                };
                let power = match e
                    .components
                    .get("Light")
                    .and_then(|c| c.get("power"))
                    .map(|f| &f.value)
                    .or_else(|| field("light.power"))
                {
                    Some(Value::Number(n)) => *n as f32,
                    _ => 1.,
                };
                if opacity <= 0. {
                    return;
                }
                let model = if opacity < 1. {
                    ModelId(u32::MAX - 8 - u32::from(self.editor.selected(id)))
                } else {
                    ModelId(BOX + u32::from(self.editor.selected(id)))
                };
                let look = Look {
                    color: [r * power, g * power, b * power],
                    opacity,
                    rim: f32::from(opacity < 1. && o.display == Display::Unlit),
                    ..Default::default()
                };
                for n in 0..copies {
                    let mut t = t;
                    t.translation += offset * n as f32;
                    if let Some((asset, _)) = self.viewport.loaded(d) {
                        if let Some(rig) = self.viewport.playback.rig(id) {
                            cx.anim.rig(rig).set_root(t.affine());
                            cx.scene.skinned(asset, Lod::Lod0, rig, &Look::default());
                            break;
                        }
                        cx.scene.mesh_with_payload(
                            asset,
                            Lod::Lod0,
                            t.affine(),
                            &Look::default(),
                            [
                                [r * power, g * power, b * power, opacity],
                                [
                                    f32::from(self.editor.selected(id)),
                                    f32::from(o.display == Display::Unlit),
                                    0.,
                                    0.,
                                ],
                            ],
                        );
                    } else {
                        cx.scene.mesh(model, t.affine(), &look);
                    }
                    if bake::flag(e, "ignore_occlusion") {
                        cx.scene
                            .set_last_occlusion(amper_render::OcclusionMode::Ignore);
                    }
                }
                return;
            }
            let selected = self.editor.selected(id);
            if let Some((model, _)) = self.viewport.loaded(d) {
                if model == ModelId(LAMP) {
                    cx.scene.mesh(
                        ModelId(LAMP + u32::from(selected)),
                        t.affine(),
                        &Look {
                            color: [1., 0.76, 0.26],
                            ..Default::default()
                        },
                    );
                    return;
                }
                let tint = d.and_then(|d| d.tint).unwrap_or([1.; 4]);
                if e.components.contains_key("Scatter") {
                    let radius = self
                        .viewport
                        .loaded(d)
                        .and_then(|(_, mesh)| mesh.bounds())
                        .map_or(1., |(a, b)| a.abs().max(b.abs()).length());
                    let (_, items) = scattered
                        .entry(model.0)
                        .or_insert_with(|| (radius, Vec::new()));
                    items.push(Placement::new(
                        t.affine(),
                        tint,
                        [
                            f32::from(selected),
                            f32::from(o.display == Display::Unlit),
                            0.,
                            0.,
                        ],
                    ));
                    return;
                }
                cx.scene.mesh_with_payload(
                    model,
                    Lod::Lod0,
                    t.affine(),
                    &Look::default(),
                    [
                        tint,
                        [
                            f32::from(selected),
                            f32::from(o.display == Display::Unlit),
                            0.,
                            0.,
                        ],
                    ],
                );
            } else {
                let [r, g, b, a] = d.and_then(|d| d.tint).unwrap_or([0.22, 0.68, 0.83, 1.]);
                let affine = t.affine();
                if a >= 1. && !selected && d.is_none_or(|desc| desc.model.is_none()) {
                    blockers.push(affine);
                }
                cx.scene.mesh(
                    if a < 1. {
                        if a <= 0. {
                            return;
                        }
                        ModelId(u32::MAX - 8 - u32::from(selected))
                    } else {
                        ModelId(
                            BOX + u32::from(selected) + 2 * u32::from(o.display == Display::Unlit),
                        )
                    },
                    affine,
                    &Look {
                        color: [r, g, b],
                        opacity: a,
                        rim: f32::from(a < 1. && o.display == Display::Unlit),
                        ..Default::default()
                    },
                );
            }
            if bake::flag(e, "ignore_occlusion") {
                cx.scene
                    .set_last_occlusion(amper_render::OcclusionMode::Ignore);
            }
        };
        if let Some(doc) = self.scene.reflected_document() {
            for (id, entity) in doc {
                submit(id, entity);
            }
        } else {
            for id in self.scene.ids() {
                if let Some(entity) = self.scene.inspect(&id) {
                    submit(&id, &entity);
                }
            }
        }
        o.linked_hour = Some(
            (12. - lighting.sun.direction.x.atan2(lighting.sun.direction.y) * 12.
                / std::f32::consts::PI)
                .round()
                .rem_euclid(24.) as u8,
        );
        self.viewport.options.set(o);
        if let Some(hour) = hour {
            lighting.sun.direction = amper_render::sky::sun(hour.into());
            lighting.sun.color *= ((lighting.sun.direction.y + 0.12) * 7.).clamp(0., 1.);
        }
        self.viewport
            .scatter_cache
            .retain(|model, _| scattered.contains_key(model));
        if !scattered.is_empty() {
            let mut tiles = amper_render::multimesh::DepthTiles::new([64, 36], vp);
            for xf in blockers {
                for tri in self.mesh.triangles() {
                    tiles.triangle(tri.map(|p| xf.transform_point3(p)));
                }
            }
            for (model, (radius, items)) in scattered {
                let layer = self.viewport.scatter_cache.entry(model).or_default();
                if layer.items != items || layer.radius != radius {
                    layer.batch = Some(std::sync::Arc::new(MultiMesh::new(
                        items.iter().copied(),
                        4.,
                        radius,
                        0.,
                    )));
                    layer.items = items;
                    layer.radius = radius;
                }
                layer.batch.as_ref().unwrap().submit(
                    cx.scene,
                    ModelId(model),
                    [0., radius * 0.015, radius * 0.06],
                    Some(&tiles.grid()),
                );
            }
        }
        cx.scene.set_frame_inputs(FrameInputs {
            lighting: Some(lighting),
            ..Default::default()
        });
        if o.grid {
            let spacing = (h / 4.).max(0.00001);
            let (a, b) = match o.aligned {
                Some(2) => (Vec3::X, Vec3::Y),
                Some(3) => (Vec3::Z, Vec3::Y),
                _ => (Vec3::X, Vec3::Z),
            };
            let center = (a * camera.target.dot(a) + b * camera.target.dot(b)) / spacing;
            let scale = (a + b) * 48. * spacing + a.cross(b).abs() * 0.0001 * spacing;
            let row = |axis: Vec3| (axis / spacing).extend(center.dot(axis)).to_array();
            cx.scene.mesh_with_payload(
                ModelId(GRID),
                Lod::Lod0,
                glam::Affine3A::from_scale_rotation_translation(
                    scale,
                    Quat::IDENTITY,
                    center * spacing,
                ),
                &Look::default(),
                [row(a), row(b)],
            );
        }
    }
}

/// Headless frames can outrun the asset worker. Allow uploads to settle before readback.
pub(super) fn settle(host: &mut amper_client::headless::Headless<Desktop>) -> Result<(), Error> {
    let ids: Vec<_> = host.game().viewport.assets.values().map(|a| a.id).collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    for _ in 0..500 {
        if ids
            .iter()
            .all(|&id| host.assets().model_complete(id) || host.assets().error(id).is_some())
        {
            host.step(2);
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        host.try_step()?;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err("Timed out loading editor screenshot models".into())
}

impl Viewport {
    pub(super) fn capture_occlusion(&self) {
        self.options.set(Options {
            display: Display::Occlusion,
            ..self.options.get()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::{TexturePacking, write_zpak};
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};
    use amper_edit::{Entity, Transform};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    #[test]
    fn transparent_copy_does_not_intercept_picking_or_placement() {
        let mut model = primitives::cuboid();
        model.materials = vec![amper_assets::Material {
            alpha: amper_assets::AlphaMode::Blend,
            ..Default::default()
        }];
        model.meshes[0].primitives[0].material = Some(0);
        let mesh = coverage::visible_mesh(&model);
        let mut viewport = Viewport::default();
        let path = PathBuf::from("glass.glb");
        viewport.aliases.insert(path.clone(), path.clone());
        viewport.assets.insert(
            path.clone(),
            Asset {
                id: ModelId(0),
                loading: false,
                shape: Some((1, [mesh.clone().with_opacity(0.), mesh])),
            },
        );
        let copy = |alpha| RenderDescription {
            model: Some(path.clone()),
            tint: Some([1., 1., 1., alpha]),
            ..Default::default()
        };
        let (_, front) = viewport.loaded(Some(&copy(0.))).unwrap();
        let (_, back) = viewport.loaded(Some(&copy(0.5))).unwrap();
        assert!(std::ptr::eq(front.triangles(), back.triangles()));
        let origin = Vec3::new(0., 0.5, 4.);
        let dir = -Vec3::Z;
        let items = [
            (
                "front",
                Transform {
                    translation: Vec3::Z,
                    ..Default::default()
                },
                front,
            ),
            ("back", Transform::default(), back),
        ];
        assert_eq!(amper_edit::viewport::pick(origin, dir, items), Some("back"));
        let hits = items
            .into_iter()
            .filter_map(|(_, t, m)| m.surface(t, origin, dir, 0.));
        let point = amper_edit::selection::placement(origin, dir, hits, true).unwrap();
        assert!((point.z - 0.5).abs() < 1e-4);
    }

    fn triangle(width: f32) -> Vec<u8> {
        [
            -width, 0., 0., width, 0., 0., 0., 1., 0., 0., 0., 1., 0., 0., 1., 0., 0., 1., 0., 0.,
            1., 0., 0.5, 1.,
        ]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect()
    }

    fn paint(rgb: [u8; 3]) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::new();
        let mut png = png::Encoder::new(&mut bytes, 1, 1);
        png.set_color(png::ColorType::Rgb);
        png.write_header()?.write_image_data(&rgb)?;
        Ok(bytes)
    }

    fn material(tint: [f32; 4]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "asset":{"version":"2.0"},
            "scene":0,"scenes":[{"nodes":[0]}],"nodes":[{"mesh":0}],
            "buffers":[{"uri":"shape.bin","byteLength":96}],
            "bufferViews":[{"buffer":0,"byteLength":36},{"buffer":0,"byteOffset":36,"byteLength":36},{"buffer":0,"byteOffset":72,"byteLength":24}],
            "accessors":[
                {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[-0.5,0,0],"max":[0.5,1,0]},
                {"bufferView":1,"componentType":5126,"count":3,"type":"VEC3"},
                {"bufferView":2,"componentType":5126,"count":3,"type":"VEC2"}
            ],
            "images":[{"uri":"paint.png"}],"textures":[{"source":0}],
            "materials":[{"doubleSided":true,"pbrMetallicRoughness":{"metallicFactor":0,"baseColorFactor":tint,"baseColorTexture":{"index":0}}}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2},"material":0}]}]
        })).unwrap()
    }

    fn source_pixels(kind: &str) -> Result<(), Error> {
        let (temp, mut host) = model_fixture(Gpu::Any, Preset::Mobile, Some(kind))?;
        let revision = wait_shape(&mut host, 0)?;
        host.step(3);
        let before = host.try_screenshot()?;
        let (file, bytes) = match kind {
            "mesh" => ("shape.bin", triangle(0.1)),
            "material" => ("shape.gltf", material([0., 1., 0., 1.])),
            _ => ("paint.png", paint([0, 255, 0])?),
        };
        // wall-clock: real time through source import and viewport readback.
        let start = Instant::now();
        fs::write(temp.path().join(file), bytes)?;
        wait_shape(&mut host, revision)?;
        let after = host.try_screenshot()?;
        let elapsed = start.elapsed();
        let changed = before
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(after.rgba.as_chunks::<4>().0)
            .enumerate()
            .filter(|(i, (a, b))| {
                (420..660).contains(&(i % 960))
                    && a[0] > a[1].saturating_add(20)
                    && if kind == "mesh" {
                        b[0] <= b[1].saturating_add(20)
                    } else {
                        b[1] > b[0].saturating_add(20)
                    }
            })
            .count();
        eprintln!("{kind} save to pixels {elapsed:?}, {changed} changed pixels");
        assert!(changed > 100);
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn mesh_save_to_pixels() -> Result<(), Error> {
        source_pixels("mesh")
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn material_save_to_pixels() -> Result<(), Error> {
        source_pixels("material")
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn texture_save_to_pixels() -> Result<(), Error> {
        source_pixels("texture")
    }

    #[test]
    #[ignore = "interactive frame timing"]
    fn desktop_drag_budget() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let size = [1440, 840];
        let draw = std::env::var_os("AMPER_DRAG_GPU").is_some();
        for (entities, components) in [(10_000, 0), (1, 200)] {
            let project = EditorProject::load(
                &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
            )?;
            let browser = AssetBrowser::new(project.scene_roots[0].parent().unwrap(), &project)?;
            let mut scene = JsonScene::new(
                Default::default(),
                (0..entities)
                    .map(|i| {
                        let mut entity = Entity::default();
                        entity.transform.translation =
                            Vec3::new((i % 100) as f32 * 2., 0., -((i / 100) as f32) * 2.);
                        (format!("item{i}"), entity)
                    })
                    .collect(),
            );
            for i in 0..components {
                scene
                    .entities
                    .get_mut("item0")
                    .unwrap()
                    .components
                    .insert(format!("Lamp{i}"), Light { power: 1. }.fields());
            }
            let mut host = Headless::new(
                HeadlessConfig {
                    size,
                    gpu: if draw { Gpu::Any } else { Gpu::None },
                    ..Default::default()
                },
                |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
            )?;
            host.step(3);
            host.game().camera.target = Vec3::ZERO;
            host.game().camera.distance = 9.;
            let area = host.game().editor.viewport_bounds(size);
            let action = host.game().pointer;
            let mut times = vec![];
            let mut submissions = vec![];
            let mut waits = vec![];
            for frame in 3..=34 {
                // wall-clock: real time for complete headless editor updates.
                let start = Instant::now();
                if components > 0 {
                    let game = host.game();
                    let mut item = game.scene.read("item0").unwrap();
                    item.components.insert(
                        "Lamp0".into(),
                        Light {
                            power: (frame - 3) as f32 / 32.,
                        }
                        .fields(),
                    );
                    game.editor
                        .history
                        .set(game.scene.as_mut(), "item0", Some(item))?;
                } else {
                    let cursor = Vec2::new(
                        area.x + area.width * 0.5,
                        area.y + area.height * 0.5 - 40. - (frame - 3) as f32 * 2.,
                    );
                    host.input().set_cursor_pixels(frame, cursor);
                    host.input().set_frame(
                        frame,
                        ScriptFrame {
                            actions: vec![ScriptAction {
                                action,
                                held: frame < 34,
                                axis: Vec2::ZERO,
                            }],
                            ..Default::default()
                        },
                    );
                }
                host.try_step()?;
                let submitted = start.elapsed();
                if draw {
                    host.wait_gpu()?;
                }
                let elapsed = start.elapsed();
                submissions.push(submitted);
                waits.push(elapsed - submitted);
                times.push(elapsed);
                if components == 0 && (4..34).contains(&frame) {
                    assert!(
                        host.game().editor.transforming(),
                        "gizmo drag ended on frame {frame}"
                    );
                }
            }
            if draw {
                assert!(host.frame_stats().draws > 0);
                eprintln!(
                    "GPU bytes {:?}",
                    host.gpu_memory(0).map(|m| m.allocated_bytes)
                );
            }
            times.sort();
            submissions.sort();
            waits.sort();
            eprintln!(
                "median through submission {:?}, remaining fence wait {:?}",
                submissions[16], waits[16]
            );
            eprintln!(
                "{entities} entities {components} components median {:?}, worst {:?}",
                times[16], times[31]
            );
            if !draw {
                assert!(
                    times[16] <= std::time::Duration::from_millis(16),
                    "{entities} entities, {components} components over budget: {:?}",
                    times[16]
                );
            }
            let encoded = host.game().scene.encode()?;
            let final_item = host.game().scene.read("item0").unwrap();
            if components == 0 {
                assert_ne!(final_item.transform.translation, Vec3::ZERO);
            } else {
                assert_eq!(
                    final_item.components["Lamp0"],
                    Light { power: 31. / 32. }.fields()
                );
            }
            host.key(&KeyStroke::text(ControlLeft, "", true));
            host.key(&KeyStroke::text(KeyZ, "", true));
            host.try_step()?;
            let previous = host.game().scene.read("item0").unwrap();
            if components == 0 {
                assert_eq!(previous.transform.translation, Vec3::ZERO);
            } else {
                assert_eq!(
                    previous.components["Lamp0"],
                    Light { power: 30. / 32. }.fields()
                );
            }
            host.key(&KeyStroke::text(KeyY, "", true));
            host.try_step()?;
            assert_eq!(host.game().scene.read("item0").unwrap(), final_item);
            assert_eq!(host.game().scene.encode()?, encoded);
            let dir = tempfile::tempdir()?;
            let path = dir.path().join("edit.json");
            std::fs::write(&path, &encoded)?;
            let loaded = JsonScene::load(path)?;
            assert_eq!(loaded.entities.len(), entities);
            assert_eq!(loaded.entities["item0"], final_item);
            assert_eq!(loaded.encode()?, encoded);
        }
        Ok(())
    }

    fn fixture(gpu: Gpu, preset: Preset) -> Result<(tempfile::TempDir, Headless<Desktop>), Error> {
        model_fixture(gpu, preset, None)
    }

    fn model_fixture(
        gpu: Gpu,
        preset: Preset,
        source: Option<&str>,
    ) -> Result<(tempfile::TempDir, Headless<Desktop>), Error> {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        fs::create_dir_all(&base)?;
        let temp = tempfile::tempdir_in(base)?;
        let root = temp.path().canonicalize()?;
        let project = EditorProject {
            asset_roots: vec![root.clone()],
            scene_roots: vec![],
            prefab_dirs: vec![],
        };
        let mut scene = JsonScene::new(root.join("test.json"), Default::default());
        scene.spawn("box", Entity::default())?;
        let mut entity = Entity::default();
        entity.components.insert(
            "Mesh".into(),
            Appearance {
                visible: true,
                asset: if source.is_some() {
                    "shape.gltf"
                } else {
                    "shape.zpak"
                }
                .into(),
                copies: 1,
                light: Light { power: 0. },
                offset: Vec3::ZERO,
                tint: [1.; 4],
            }
            .fields(),
        );
        entity.transform.translation.x = 1.5;
        scene.spawn("model", entity)?;
        if let Some(kind) = source {
            fs::write(root.join("shape.bin"), triangle(0.5))?;
            fs::write(
                root.join("shape.gltf"),
                material(if kind == "material" {
                    [1., 0., 0., 1.]
                } else {
                    [1.; 4]
                }),
            )?;
            fs::write(
                root.join("paint.png"),
                paint(if kind == "material" {
                    [255; 3]
                } else {
                    [255, 0, 0]
                })?,
            )?;
        } else {
            fs::write(
                root.join("shape.zpak"),
                write_zpak(&primitives::sphere(16, 12), 1, &TexturePacking::default())?,
            )?;
        }
        let host = Headless::new(
            HeadlessConfig {
                size: [960, 540],
                gpu,
                ..Default::default()
            },
            |cx| {
                let desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
                cx.render.preset = preset;
                cx.render.set_material_module(
                    ModelId(GRID),
                    amper_client::editor::grid_material(preset),
                );
                Ok(desktop)
            },
        )?;
        Ok((temp, host))
    }
    fn wait_shape(host: &mut Headless<Desktop>, previous: u64) -> Result<u64, Error> {
        // wall-clock: hang guard for asynchronous file notifications.
        let deadline = Instant::now() + Duration::from_secs(10);
        for _ in 0..500 {
            host.try_step()?;
            if let Some((revision, _)) = &host.game().viewport.assets.values().next().unwrap().shape
                && *revision > previous
            {
                return Ok(*revision);
            }
            // wall-clock: hang guard for the loader worker.
            if Instant::now() >= deadline {
                break;
            }
            // wall-clock: poll backoff while the asset worker publishes a revision.
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("Timed out waiting for the viewport model revision".into())
    }
    #[test]
    fn flying_from_an_axis_view_uses_perspective() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let (_temp, mut host) = fixture(Gpu::None, Preset::Medium)?;
        let options = host.game().viewport.options.clone();
        options.set(Options {
            ortho: true,
            aligned: Some(2),
            ..options.get()
        });
        let action = host.game().editor.context_action.unwrap();
        host.input().set_cursor_pixels(1, Vec2::new(450., 200.));
        host.input().set_frame(
            1,
            ScriptFrame {
                actions: vec![ScriptAction {
                    action,
                    held: true,
                    axis: Vec2::ZERO,
                }],
                ..Default::default()
            },
        );
        host.step(2); // Frame zero initializes the scene. The press is on frame one.
        assert!(host.game().dev_freelook());
        assert!(!options.get().ortho);
        assert!(options.get().aligned.is_none());
        Ok(())
    }

    #[test]
    fn fallback_and_watched_mesh_pick() -> Result<(), Error> {
        let (temp, mut host) = fixture(Gpu::None, Preset::Medium)?;
        let revision = wait_shape(&mut host, 0)?;
        let game = host.game();
        assert!(game.scene.render("box").is_none());
        let origin = Vec3::new(0.45, 0.95, 2.);
        let hit = |m: &PickMesh, p| m.hit(Transform::default(), p, -Vec3::Z).is_some();
        assert!(hit(&game.mesh, origin));
        let data = game.scene.render("model");
        let (id, m) = game.viewport.loaded(data.as_ref()).unwrap();
        assert!(!hit(m, origin));
        assert!(hit(m, Vec3::new(0., 0.5, 2.)));
        fs::write(
            temp.path().join("shape.zpak"),
            write_zpak(&primitives::cuboid(), 1, &TexturePacking::default())?,
        )?;
        wait_shape(&mut host, revision)?;
        let (next, m) = host.game().viewport.loaded(data.as_ref()).unwrap();
        assert_eq!(id, next);
        assert!(hit(m, origin));
        let entity = host.game().scene.read("model").unwrap();
        host.game().scene.remove("model")?;
        host.try_step()?;
        assert!(host.assets().model(id).is_none());
        assert!(host.game().viewport.assets.is_empty());
        host.game().scene.spawn("model", entity)?;
        wait_shape(&mut host, 0)?;
        assert_eq!(host.game().viewport.loaded(data.as_ref()).unwrap().0, id);
        Ok(())
    }

    #[test]
    #[ignore = "requires a GPU adapter"]
    fn rendered_reload_and_budget() -> Result<(), Error> {
        for preset in [Preset::Mobile, Preset::Medium, Preset::High] {
            let (temp, mut host) = fixture(Gpu::Any, preset)?;
            let rev = wait_shape(&mut host, 0)?;
            host.step(4);
            let before = host.try_screenshot()?;
            host.game().editor.hidden.insert("box".into());
            host.step(2);
            let hidden = host.try_screenshot()?;
            assert!(
                before
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(hidden.rgba.as_chunks::<4>().0)
                    .filter(|(a, b)| a != b)
                    .count()
                    > 100,
                "fallback box should be visible"
            );
            host.game().editor.hidden.remove("box");
            fs::write(
                temp.path().join("shape.zpak"),
                write_zpak(&primitives::cuboid(), 1, &TexturePacking::default())?,
            )?;
            wait_shape(&mut host, rev)?;
            host.step(4);
            let after = host.try_screenshot()?;
            let changed = before
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(after.rgba.as_chunks::<4>().0)
                .filter(|(a, b)| a != b)
                .count();
            assert!(
                changed > 100,
                "expected changed geometry, got {changed} pixels"
            );
            host.wait_gpu()?;
            let memory = host.gpu_memory(0);
            // wall-clock: real time for the opt-in viewport GPU budget.
            let start = Instant::now();
            host.step(12);
            host.wait_gpu()?;
            // wall-clock: real time per rendered frame including GPU completion.
            let ms = start.elapsed().as_secs_f64() * 1000. / 12.;
            eprintln!(
                "{preset:?} {ms:.2} ms/frame, {changed} pixels changed, bytes {:?}",
                memory.as_ref().map(|m| m.allocated_bytes)
            );
            assert!(ms < 100.);
            assert!(host.frame_stats().draws > 0);
            if let (Some(a), Some(b)) = (memory, host.gpu_memory(0)) {
                assert!(b.allocated_bytes <= a.allocated_bytes + 8 * 1024 * 1024);
            }
        }
        Ok(())
    }
}
