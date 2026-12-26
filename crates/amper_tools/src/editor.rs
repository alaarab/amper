//! Desktop host for the same scene adapter and overlay used in live editing.
#![allow(
    clippy::disallowed_methods,
    reason = "editor UI runs outside deterministic simulation"
)]
use amper_client::editor::shortcuts::{Action, held, lookup};
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    editor::{AssetBrowser, Editor, Panel, PanelCx, pick_mesh},
    input::ActionId,
    render::{Look, ModelId, primitives},
    ui::{KeyStroke, Rect},
};
use amper_edit::{
    JsonScene, SceneAdapter,
    panels::{Bounds, Dock, EditorPanel},
    viewport::PickMesh,
};
use glam::{Quat, Vec2, Vec3, camera::rh};
use std::{collections::BTreeSet, path::Path};
use winit::keyboard::{
    KeyCode::{self, *},
    PhysicalKey,
};

mod anim;
mod audio;
mod crashes;
mod debugger;
mod help;
pub use help::script_help;
mod blockout;
mod hot_rig;
mod localization;
mod physics;
mod scatter;
mod script;
mod shader;
mod terrain;
mod tilemap;
mod viewport;

mod plugin_widget;
mod plugins;
mod plugins_import;
mod preview;
mod workspace;
pub use amper_edit::project::EditorProject;
use preview::{Kind, Preview};

use amper_edit::Edit;
#[derive(Edit)]
struct Light {
    #[edit(range(0, 1))]
    /// Light intensity. Set to zero to disable illumination.
    power: f32,
}
#[derive(Edit)]
struct Occlusion {
    static_mesh: bool,
    ignore_occlusion: bool,
    occluder_only: bool,
}
#[derive(Edit)]
struct Occluder {
    enabled: bool,
    /// Centre relative to the node pivot, before node scaling.
    #[edit(unit = "m")]
    offset: Vec3,
    /// Local dimensions before the node transform. A quad ignores Z.
    #[edit(unit = "m")]
    size: Vec3,
}
#[derive(Edit)]
struct CanvasItem {
    visible: bool,
    z_index: i32,
    y_sort: bool,
    #[edit(color)]
    modulate: [f32; 4],
}
#[derive(Edit)]
struct SpriteFields {
    #[edit(asset("png"))]
    texture: String,
    region_origin: Vec2,
    /// Leave both values at zero to use the whole PNG.
    region_size: Vec2,
    size: Vec2,
    pivot: Vec2,
    flip_h: bool,
    flip_v: bool,
    #[edit(color)]
    tint: [f32; 4],
}
#[derive(Edit)]
struct SceneLamp {
    /// Type of light source.
    kind: String,
    #[edit(color)]
    /// Light color in red, green, blue and alpha channels.
    color: [f32; 4],
    #[edit(range(0, 100))]
    /// Light intensity. Set to zero to disable illumination.
    power: f32,
    #[edit(range(0, 1000))]
    /// Maximum distance lit by this source.
    range: f32,
    #[edit(range(0, 3.15))]
    /// Spotlight cone angle in radians.
    cone: f32,
}
#[derive(Edit)]
enum GiDisplay {
    Off,
    Irradiance,
    Probes,
}
#[derive(Edit)]
enum GiQuality {
    Low,
    Medium,
    High,
    Ultra,
}
#[derive(Edit)]
struct GiVolume {
    bake_probes: bool,
    preset: GiQuality,
    open_world: bool,
    #[edit(range(0, 4))]
    sky: f32,
    #[edit(unit = "m")]
    half_size: Vec3,
    #[edit(range(0.01, 100))]
    spacing: f32,
    #[edit(range(0, 8))]
    gain: f32,
    #[edit(unit = "ms", range(0, 8))]
    update_budget: f32,
    debug: GiDisplay,
}
fn gi_volume() -> amper_edit::Component {
    let _ = (GiQuality::Low, GiQuality::High, GiQuality::Ultra);
    let _ = (GiDisplay::Irradiance, GiDisplay::Probes);
    let v = amper_render::gi::Volume::default();
    GiVolume {
        half_size: v.half_extent,
        spacing: v.spacing,
        gain: v.gain,
        update_budget: v.budget_us as f32 / 1000.,
        bake_probes: false,
        preset: GiQuality::Medium,
        open_world: false,
        sky: 0.1,
        debug: GiDisplay::Off,
    }
    .fields()
}

#[derive(Edit)]
struct GiBox {
    #[edit(unit = "m")]
    half_size: Vec3,
    #[edit(color)]
    albedo: [f32; 4],
}

#[derive(Edit)]
struct Appearance {
    #[edit(asset("glb", "png"))]
    /// Model or texture path relative to the project.
    asset: String,
    /// Number of copies to display. Drag the label to adjust.
    copies: i64,
    light: Light,
    /// Local offset in world units.
    #[edit(unit = "m")]
    offset: Vec3,
    #[edit(color)]
    /// Color multiplied into the appearance.
    tint: [f32; 4],
    /// Show this object in the scene.
    visible: bool,
}

fn appearance() -> amper_edit::Component {
    Appearance {
        asset: "bobbin.glb".into(),
        copies: 3,
        light: Light { power: 0.8 },
        offset: Vec3::new(0.5, 1., 0.),
        tint: [0.96, 0.48, 0.16, 1.],
        visible: true,
    }
    .fields()
}

const SHOTS: &str = "occlusion|scatter|gi|sky|debugger|passes|monitors|stack|vram|debug-errors|material-lobes|tilemap|tileset|rich-text|translations|focus|inspector-2x|inspector-4k|tracks|curve|terrain|terrain-create|terrain-map|terrain-tiles|material-small|material-picker|material-maps|plane|rotate|scale|tree|tree-drop|tree-menu|tree-deep|tree-duplicate|tree-paste|tree-range|tree-order|children|drop|filters|warning|frame|planes|rings|uniform|export|owners|anim|vfx|ui|ui-desktop|ui-4k|ui-native|prefab|prefab-small|material|asset|history|visits|resource|selection|inspector|errors|mixed|choices|property-menu|changed|filter|picker|xy|workspace|palette|settings|help|shader|sequence|sequence-inset|script|script-enemy|paused|physics|physics-joint|audio|bones|navigation|crashes";
/// Launch the desktop editor with the supplied command-line arguments.
///
/// # Errors
///
/// Reports invalid arguments, project or scene loading failures and application startup errors.
pub fn command(args: &[String]) -> Result<(), Error> {
    launch(args, None)
}

/// Launch the editor with native hot reload for a trusted game crate, JSON project and scene.
///
/// # Errors
///
/// Requires those three arguments and propagates watcher and editor startup errors.
#[allow(unsafe_code)]
pub fn hot(args: &[String]) -> Result<(), Error> {
    let [root, project, scene] = args else {
        return Err("usage: amper hot GAME_DIR PROJECT SCENE".into());
    };
    if !Path::new(root).join("Cargo.toml").is_file() || project.ends_with(".glb") {
        return Err("Expected a game crate and JSON editor project".into());
    }
    launch(
        &[project.clone(), scene.clone()],
        // SAFETY: explicit CLI opt-in to a trusted native project implementing v2.
        Some(unsafe { amper_hot::Reload::watch(Path::new(root)) }?),
    )
}

fn launch(args: &[String], hot: Option<amper_hot::Reload>) -> Result<(), Error> {
    let (manifest, name, capture) = match args {
        [manifest, name] => (manifest, name, None),
        [manifest, name, flag, shot, path] if flag == "--screenshot" => {
            (manifest, name, Some((shot.as_str(), Path::new(path))))
        }
        _ => {
            return Err(
                format!("usage: amper editor PROJECT SCENE [--screenshot {SHOTS} PNG]").into(),
            );
        }
    };
    if name.ends_with(".shader.json") {
        return shader::run(Path::new(manifest).with_file_name(name), capture);
    }
    if manifest == "blockout" {
        return blockout::run(Path::new(name), capture);
    }
    if manifest.ends_with(".glb") {
        return anim::run(Path::new(manifest), Path::new(name), capture);
    }
    let project = EditorProject::load(Path::new(manifest))?;
    if matches!(capture, Some(("anim" | "bones", _))) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        return anim::run(
            &root.join("tests/art/bobbin/export/bobbin.glb"),
            &root.join("examples/editor/bobbin.graph.json"),
            capture,
        );
    }
    let scene_path = project.scene(Path::new(name))?;
    if matches!(capture, None | Some(("tilemap" | "tileset" | "xy", _)))
        && let Ok(native) =
            serde_json::from_slice::<amper_2d::Scene2D>(&std::fs::read(&scene_path)?)
    {
        return tilemap::scene::native(
            scene_path,
            project,
            Path::new(manifest).with_file_name("tilemap.json"),
            native,
            capture,
        );
    }
    // Overlap scene parsing and prefab expansion with the asset catalogue walk.
    let path = scene_path;
    let (send, scene_ready) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("editor scene".into())
        .spawn(move || {
            let _ = send.send(JsonScene::load_checked(path));
        })?;
    let manifest = Path::new(manifest).canonicalize()?;
    let mut browser = if capture.is_some() {
        AssetBrowser::new(manifest.parent().unwrap(), &project)?
    } else {
        AssetBrowser::lazy(manifest.parent().unwrap(), &project)?
    };
    let scene = scene_ready.recv_timeout(std::time::Duration::from_secs(120))??;
    let terrain_path = manifest.parent().unwrap().join("terrain.json");
    let mut panels: Vec<Panel> = vec![];
    let terrain = Some(terrain::Shared::new(terrain_path));
    let tiles = manifest.with_file_name("tilemap.json");
    if (capture.is_none() && tiles.exists()) || matches!(capture, Some(("tilemap" | "tileset", _)))
    {
        match tilemap::open(tiles, matches!(capture, Some(("tileset", _)))) {
            Ok(panel) => panels.push(panel),
            Err(error) if capture.is_none() => eprintln!("Could not load tilemap.json: {error}"),
            Err(error) => return Err(error),
        }
    }
    if let Some((shot, path)) = capture {
        return match shot {
            "crashes" => {
                use amper_client::headless::{Gpu, Headless, HeadlessConfig};
                let mut host = Headless::new(
                    HeadlessConfig {
                        size: [1440, 900],
                        gpu: Gpu::Any,
                        ..Default::default()
                    },
                    |cx| {
                        let mut desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
                        desktop.crash_view = Some(crashes::View::open());
                        Ok(desktop)
                    },
                )?;
                host.step(3);
                Ok(host.try_screenshot()?.save_png(path)?)
            }
            "rich-text" => localization::sample(path),
            "ui" | "ui-desktop" | "ui-4k" | "ui-native" | "vfx" => {
                use amper_client::headless::{Gpu, Headless, HeadlessConfig};
                let kind = if shot.starts_with("ui") {
                    Kind::Ui
                } else {
                    Kind::Vfx
                };
                let mut host = Headless::new(
                    HeadlessConfig {
                        size: if shot == "ui-native" {
                            [3840, 2160]
                        } else {
                            [1600, 900]
                        },
                        gpu: Gpu::Any,
                        ..Default::default()
                    },
                    |cx| {
                        let mut desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
                        desktop.open_preview(kind);
                        Ok(desktop)
                    },
                )?;
                host.step(3);
                let preview = host.game().preview.as_mut().unwrap();
                preview.capture_age();
                preview.enlarged = match shot {
                    "ui-desktop" => Some(2),
                    "ui-4k" => Some(3),
                    _ => None,
                };
                host.step(2);
                if let Some(error) = &host.game().preview.as_ref().unwrap().error {
                    return Err(error.clone().into());
                }
                Ok(host.try_screenshot()?.save_png(path)?)
            }
            "navigation" | "audio" | "gi" | "scatter" | "occlusion" | "physics"
            | "physics-joint" | "sequence" | "sequence-inset" | "debugger" | "passes"
            | "monitors" | "stack" | "vram" | "debug-errors" | "tracks" | "curve" | "terrain"
            | "xy" | "workspace" | "palette" | "settings" | "terrain-create" | "terrain-map"
            | "terrain-tiles" | "history" | "visits" | "asset" | "resource" | "selection"
            | "inspector" | "focus" | "inspector-2x" | "inspector-4k" | "errors" | "mixed"
            | "choices" | "help" | "property-menu" | "changed" | "filter" | "picker" | "prefab"
            | "prefab-small" | "material" | "material-small" | "material-picker"
            | "material-maps" | "material-lobes" | "tilemap" | "tileset" | "translations"
            | "plane" => {
                let translations = shot == "translations";
                let shot = if translations { "inspector" } else { shot };
                let material_picker = shot == "material-picker";
                let material_maps = shot == "material-maps";
                let lobes = shot == "material-lobes";
                let hires = match shot {
                    "inspector-2x" => Some([2880, 1800]),
                    "inspector-4k" => Some([3840, 2160]),
                    _ => None,
                };
                let focus_shot = shot == "focus";
                let shot = if hires.is_some() || focus_shot {
                    "inspector"
                } else {
                    shot
                };
                let compact_prefab = shot == "prefab-small";
                let small = shot == "material-small" || compact_prefab;
                let shot = if compact_prefab {
                    "prefab"
                } else if small || material_picker || material_maps || lobes {
                    "material"
                } else {
                    shot
                };
                use amper_client::headless::{Gpu, Headless, HeadlessConfig};
                let scratch = tempfile::tempdir()?;
                let terrain = if shot == "terrain-create" {
                    Some(terrain::Shared::new(scratch.path().join("terrain.json")))
                } else {
                    terrain
                };
                let mut scene = scene;
                if shot == "navigation" {
                    let stage = scene
                        .entities
                        .get_mut("stage")
                        .ok_or("Navigation capture requires stage")?;
                    stage.transform.scale = Vec3::new(6., 0.2, 5.);
                    stage
                        .components
                        .insert("NavigationRegion".into(), viewport::navigation::fields());
                    use amper_physics::scene::{PhysicsComponent, RigidBody};
                    let body = RigidBody::Static.fields();
                    stage.components.insert("RigidBody".into(), body.clone());
                    let collider = viewport::navigation::box_fields(stage.transform.scale);
                    stage.components.insert("Collider".into(), collider);
                    for (id, entity) in &mut scene.entities {
                        if id != "stage" {
                            entity
                                .components
                                .insert("NavigationExclude".into(), Default::default());
                        }
                    }
                    let mut obstacle = amper_edit::Entity::default();
                    obstacle
                        .components
                        .insert("Mesh".into(), Default::default());
                    obstacle.components.insert("RigidBody".into(), body);
                    obstacle.components.insert(
                        "Collider".into(),
                        viewport::navigation::box_fields(Vec3::splat(0.6)),
                    );
                    obstacle.transform.translation = Vec3::new(0.8, 0.2, 1.5);
                    obstacle.transform.scale = Vec3::new(0.6, 0.6, 0.6);
                    scene.entities.insert("stage/step".into(), obstacle);
                }
                let mut ids = scene.ids();
                if matches!(shot, "prefab" | "material" | "plane") {
                    browser.capture_preview(if compact_prefab { "prefab-small" } else { shot })?;
                    ids.clear();
                }
                ids.retain(|id| scene.render(id).is_some_and(|r| r.model.is_some()));
                if ids.len() > 2 {
                    ids.remove(1);
                }
                ids.reverse();
                ids.truncate(if shot == "gi" { 1 } else { 2 });
                if shot == "occlusion" {
                    ids = scene
                        .ids()
                        .into_iter()
                        .filter(|id| {
                            scene.inspect(id).is_some_and(|e| {
                                e.components.contains_key("OccluderBox")
                                    || e.components.contains_key("OccluderQuad")
                            })
                        })
                        .collect();
                }
                for (index, id) in ids.iter().enumerate() {
                    if matches!(
                        shot,
                        "scatter" | "occlusion" | "selection" | "physics" | "physics-joint"
                    ) {
                        break;
                    }
                    let e = scene.entities.get_mut(id).unwrap();
                    if shot == "gi" {
                        e.components.insert("GI Volume".into(), gi_volume());
                        continue;
                    }
                    if matches!(shot, "choices" | "mixed") {
                        #[derive(Edit)]
                        enum Blend {
                            Normal,
                            Multiply,
                            Screen,
                        }
                        #[derive(Edit)]
                        struct Display {
                            blend: Blend,
                            visible: bool,
                        }
                        let visible = id == &ids[0];
                        e.components.insert(
                            "Display".into(),
                            Display {
                                blend: if visible {
                                    Blend::Normal
                                } else {
                                    Blend::Screen
                                },
                                visible,
                            }
                            .fields(),
                        );
                        let _ = Blend::Multiply;
                    }
                    e.components
                        .entry("Appearance".into())
                        .or_insert_with(appearance);
                    if shot == "errors" && id == &ids[0] {
                        // Deliberately violate a range in this in-memory fixture only.
                        let fields = e.components.get_mut("Appearance").unwrap();
                        fields.get_mut("light.power").unwrap().range = Some([0., 0.5]);
                    }
                    if shot == "mixed"
                        && index == 0
                        && let Some(amper_edit::Value::Int { value, .. }) = e
                            .components
                            .get_mut("Appearance")
                            .and_then(|c| c.get_mut("copies"))
                            .map(|field| &mut field.value)
                    {
                        *value = 12;
                    }
                }
                if matches!(shot, "physics" | "physics-joint") {
                    ids = vec!["stage/block".into()];
                    physics::sample(&mut scene);
                    if shot == "physics-joint" {
                        physics::sample_joint(&mut scene);
                    }
                }
                let mut menu = None;
                if shot == "audio" {
                    panels.push(Box::new(audio::AudioDock::new(
                        browser,
                        manifest.parent().unwrap(),
                        true,
                    )));
                } else {
                    panels.push(Box::new(browser));
                }
                if matches!(
                    shot,
                    "debugger" | "passes" | "monitors" | "stack" | "vram" | "debug-errors"
                ) {
                    panels.push(Box::new(debugger::Debugger::sample(shot)));
                }
                if translations {
                    let path = scratch.path().join("strings.json");
                    std::fs::write(
                        &path,
                        r#"{"menu.continue":{"en":"Continue","fr":"Continuer"},"menu.options":{"en":"Settings"},"menu.quit":{"en":"Quit"},"menu.start":{"en":"New game"},"welcome":{"en":"Hello, {name}!"}}"#,
                    )?;
                    panels.push(Box::new(localization::Localization::open(path)?));
                }
                let narrow = matches!(shot, "terrain-map" | "terrain-tiles");
                let mut host = Headless::new(
                    HeadlessConfig {
                        size: if let Some(size) = hires {
                            size
                        } else if small {
                            [900, 500]
                        } else {
                            [if narrow { 960 } else { 1440 }, 900]
                        },
                        gpu: Gpu::Any,
                        ..Default::default()
                    },
                    |cx| {
                        let mut desktop =
                            Desktop::with_terrain(cx, project, Box::new(scene), panels, terrain)?;
                        desktop.load_plugins(manifest.parent().unwrap());
                        if shot == "help" {
                            desktop.help.open("Transform");
                        }
                        if shot == "occlusion" {
                            desktop.viewport.capture_occlusion();
                        }
                        if hires.is_some() || narrow {
                            desktop.capture_scale = Some(2.);
                        }
                        if matches!(shot, "sequence" | "sequence-inset" | "tracks" | "curve") {
                            desktop.editor.select_many(["stage/block".into()]);
                            desktop.toggle_tracks(Some(shot))?;
                        } else if shot == "terrain" || narrow {
                            let tools = desktop.terrain.as_ref().unwrap();
                            tools.attach(&mut desktop.editor, desktop.scene.as_mut())?;
                        } else if shot == "scatter" {
                            desktop.editor.select_many(["stage/mini".into()]);
                            scatter::configure(&mut desktop.editor, desktop.scene.as_mut())?;
                            let mut prop = desktop.scene.read("stage/mini").unwrap();
                            let settings = prop.components.get_mut("Scatter brush").unwrap();
                            settings.get_mut("scale").unwrap().value =
                                amper_edit::Value::Vec2([0.22, 0.45]);
                            settings.get_mut("radius").unwrap().value =
                                amper_edit::Value::Number(0.85);
                            settings.get_mut("density").unwrap().value =
                                amper_edit::Value::Number(6.);
                            desktop.editor.history.set(
                                desktop.scene.as_mut(),
                                "stage/mini",
                                Some(prop),
                            )?;
                        } else {
                            desktop.editor.select_many(ids);
                        }
                        if matches!(shot, "xy" | "workspace" | "palette" | "settings") {
                            desktop.attach_workspace(manifest.clone(), shot)?;
                        }
                        menu = Some(cx.input.action("context"));
                        Ok(desktop)
                    },
                )?;
                use amper_client::headless::{ScriptAction, ScriptFrame};
                let action = host.game().pointer;
                let mut sample = |frame, x, y, held| {
                    let factor = if hires.is_some() { 2. } else { 1. };
                    let x = if hires == Some([3840, 2160]) {
                        x + 480.
                    } else {
                        x
                    };
                    host.input()
                        .set_cursor_pixels(frame, Vec2::new(x, y) * factor);
                    host.input().set_frame(
                        frame,
                        ScriptFrame {
                            actions: vec![ScriptAction {
                                action,
                                held,
                                axis: Vec2::ZERO,
                            }],
                            ..Default::default()
                        },
                    );
                };
                // Expand Appearance's Light group before capturing its range.
                if shot == "xy" {
                    host.step(4);
                } else if matches!(
                    shot,
                    "sequence"
                        | "sequence-inset"
                        | "tracks"
                        | "curve"
                        | "debugger"
                        | "passes"
                        | "monitors"
                        | "stack"
                        | "vram"
                        | "debug-errors"
                ) {
                    host.step(6);
                    viewport::settle(&mut host)?;
                } else if shot.starts_with("terrain") {
                    if shot == "terrain" {
                        for i in 1..=6 {
                            sample(i, 710., 300., false);
                        }
                    }
                    if narrow {
                        let y = if shot == "terrain-map" { 830. } else { 738. };
                        sample(2, 550., y, true);
                        sample(3, 550., y, false);
                    }
                    if shot == "terrain-create" {
                        // Exercise the actual tree, creation panel and viewport pointer routing.
                        for (frame, x, y) in [
                            (1, 35., 68.),
                            (3, 84., 488.),
                            (5, 84., 466.),
                            (7, 667., 843.),
                        ] {
                            sample(frame, x, y, true);
                            sample(frame + 1, x, y, false);
                        }
                        for i in 10..=22 {
                            sample(i, 570. + (i - 9) as f32 * 14., 290., i < 21);
                        }
                        host.step(22);
                        if !host.game().editor.terrain_edit {
                            return Err("Terrain creation did not enter edit mode".into());
                        }
                    } else {
                        host.step(6);
                    }
                } else {
                    if lobes {
                        // Collapse base and surface, then expand the three PBR sections.
                        for (frame, y) in [(1, 118.), (3, 150.), (5, 310.), (7, 502.), (9, 598.)] {
                            sample(frame, 1170., y, true);
                            sample(frame + 1, 1170., y, false);
                        }
                        for (frame, y) in [(11, 310.), (13, 502.), (15, 598.)] {
                            sample(frame, 1370., y, true);
                            sample(frame + 1, 1370., y, false);
                        }
                        sample(17, 760., 545., true);
                        sample(18, 760., 545., false);
                    }
                    let mut sample_x = |frame, y, held| {
                        sample(
                            frame,
                            if shot == "resource" { 1150. } else { 1300. },
                            y,
                            held,
                        )
                    };
                    if material_picker {
                        sample_x(1, 118., true);
                        sample_x(2, 118., false);
                    }
                    if material_maps {
                        sample_x(1, 404., true);
                        sample_x(2, 404., false);
                    }
                    if !matches!(
                        shot,
                        "physics"
                            | "physics-joint"
                            | "prefab"
                            | "material"
                            | "scatter"
                            | "gi"
                            | "selection"
                    ) {
                        sample_x(1, 347., true);
                        sample_x(2, 347., false);
                    }
                    if shot == "choices" {
                        sample_x(3, 427., true);
                        sample_x(4, 427., false);
                    }
                    if shot == "asset" || shot == "resource" {
                        sample_x(3, 239., true);
                        sample_x(4, 239., false);
                    } else if shot == "picker" {
                        sample_x(3, 320., true);
                        sample_x(4, 320., false);
                    }
                    if shot == "filter" {
                        sample_x(3, 65., true);
                        sample_x(4, 65., false);
                        host.step(5);
                        host.key(&KeyStroke::text(KeyA, "Appearance/light", true));
                    }
                    if shot == "changed" {
                        host.input().set_cursor_pixels(3, Vec2::new(1358., 65.));
                        host.input().set_frame(
                            3,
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
                    if shot == "property-menu" {
                        let action = menu.unwrap();
                        host.input().set_cursor_pixels(3, Vec2::new(1300., 130.));
                        host.input().set_frame(
                            3,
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
                    if shot == "scatter" {
                        host.key(&KeyStroke::text(KeyB, "", true));
                        for frame in 1..=64 {
                            host.input().set_cursor_pixels(frame, Vec2::new(800., 495.));
                        }
                    }
                    host.step(if lobes { 21 } else { 6 });
                    if matches!(shot, "history" | "visits") {
                        let game = host.game();
                        let id = game.editor.selection().next().unwrap().clone();
                        game.editor.select_many([id]);
                        if shot == "visits" {
                            host.input().set_cursor_pixels(7, Vec2::new(1370., 36.));
                            host.input().set_frame(
                                7,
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
                        host.step(3);
                    }
                    viewport::settle(&mut host)?;
                }
                if shot == "navigation" {
                    let game = host.game();
                    game.editor.select_many(["stage".into()]);
                    game.viewport.navigation_shot();
                    host.step(4);
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                    while host.game().nav_job.is_some() {
                        if std::time::Instant::now() >= deadline {
                            return Err(
                                "Navigation screenshot bake timed out after 30 seconds".into()
                            );
                        }
                        host.step(1);
                    }
                }
                if shot == "scatter" {
                    host.key(&KeyStroke::text(KeyB, "", false));
                    host.step(2);
                    if !host
                        .game()
                        .scene
                        .ids()
                        .iter()
                        .any(|id| id.starts_with("scatter-"))
                    {
                        return Err("Scatter produced no placements".into());
                    }
                    host.key(&KeyStroke::text(KeyB, "", true));
                    host.step(2);
                }
                if focus_shot {
                    for _ in 0..3 {
                        host.key(&KeyStroke::text(Tab, "", true));
                        host.step(1);
                        host.key(&KeyStroke::text(Tab, "", false));
                    }
                }
                host.try_screenshot()?.save_png(path)?;
                Ok(())
            }
            "sky" | "script-enemy" | "paused" | "script" | "rotate" | "scale" | "tree"
            | "children" | "drop" | "filters" | "warning" | "frame" | "planes" | "rings"
            | "uniform" | "export" | "owners" | "tree-drop" | "tree-order" | "tree-range"
            | "tree-paste" | "tree-duplicate" | "tree-deep" | "tree-menu" => {
                use amper_client::headless::{Gpu, Headless, HeadlessConfig};
                use amper_edit::{Entity, Prefab};
                let mut scene = scene;
                let mut block = scene.read("stage/block").unwrap_or_default();
                if shot == "script-enemy" {
                    amper_script::Program::compile(amper_script::ENEMY)?
                        .named("enemy")
                        .attach(&mut block);
                } else if matches!(shot, "script" | "paused") {
                    amper_script::Program::compile(amper_script::SAMPLE)?.attach(&mut block);
                }
                block.components.entry("Mesh".into()).or_default();
                scene.entities.insert("stage/block".into(), block.clone());
                if shot == "tree-deep" {
                    scene.entities.insert(
                        "stage/set/building/floor/room/shelf/props/box".into(),
                        block.clone(),
                    );
                }
                let mut crate_prop = block.clone();
                crate_prop.transform.translation = Vec3::new(0., 0., -1.5);
                crate_prop.prefab = Some(Prefab {
                    source_axes: Default::default(),
                    child: None,
                    file: "crate.prefab.json".into(),
                    base: Box::new(block),
                });
                scene.entities.insert("props/crate".into(), crate_prop);
                for (id, power) in [("rig/fill", 1.), ("rig/key", -1.)] {
                    let mut light = Entity::default();
                    light
                        .components
                        .insert("Light".into(), Light { power }.fields());
                    scene.entities.insert(id.into(), light);
                }
                if matches!(shot, "export" | "owners") {
                    scene.path = path.with_extension("scene.json");
                    let file = amper_edit::tree::export_instance(
                        &mut scene,
                        &mut Default::default(),
                        "stage",
                    )?;
                    std::fs::remove_file(scene.path.with_file_name(file))?;
                }
                let mut host = Headless::new(
                    HeadlessConfig {
                        size: [1440, 900],
                        gpu: Gpu::Any,
                        ..Default::default()
                    },
                    |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
                )?;
                if shot == "sky" {
                    host.game().viewport.preview_sky();
                }
                if matches!(shot, "tree-range" | "tree-paste" | "tree-order") {
                    use amper_client::headless::{ScriptAction, ScriptFrame};
                    let action = host.game().pointer;
                    for (frame, held) in [(0, true), (1, false)] {
                        host.input().set_cursor_pixels(frame, Vec2::new(100., 106.));
                        host.input().set_frame(
                            frame,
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
                    host.step(2);
                }
                let editor = &mut host.game().editor;
                editor.select_many(["stage/block".into()]);
                if matches!(shot, "rotate" | "scale") {
                    host.key(&KeyStroke::text(
                        if shot == "rotate" { KeyE } else { KeyR },
                        "",
                        true,
                    ));
                } else {
                    editor.hidden.insert("rig/fill".into());
                    editor.locked.insert("stage/upright".into());
                    editor.accept = Some(|e| {
                        let power = e.components.get("Light").and_then(|c| c.get("power"));
                        !matches!(power.map(|field| &field.value), Some(amper_edit::Value::Number(n)) if *n < 0.)
                    });
                    editor.rejection_reason = Some(|_| "Negative light power".into());
                    editor.select_many(["props/crate".into(), "stage/block".into()]);
                    if matches!(shot, "tree-order" | "tree-drop") {
                        use amper_client::headless::{ScriptAction, ScriptFrame};
                        if shot == "tree-order" {
                            host.game().editor.select_many(["stage/upright".into()]);
                            host.input().set_cursor_pixels(0, Vec2::new(114., 274.));
                            for key in [ControlLeft, ArrowUp] {
                                host.key(&KeyStroke::text(key, "", true));
                            }
                            host.key(&KeyStroke::text(ControlLeft, "", false));
                        }
                        let destination = if shot == "tree-order" { 283. } else { 274. };
                        let action = host.game().pointer;
                        for (frame, y) in [(1, 250.), (2, destination), (3, destination)] {
                            host.input().set_cursor_pixels(frame, Vec2::new(114., y));
                            host.input().set_frame(
                                frame,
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
                    }
                    if shot == "tree-range" {
                        host.game().editor.select_many(["rig/fill".into()]);
                        host.input().set_cursor_pixels(0, Vec2::new(120., 250.));
                        for key in [ShiftLeft, ArrowDown, ArrowDown, ArrowDown] {
                            host.key(&KeyStroke::text(key, "", true));
                        }
                    }
                    if shot == "tree-paste" {
                        host.game().editor.select_many(["stage/block".into()]);
                        host.input().set_cursor_pixels(0, Vec2::new(120., 250.));
                        for key in [ControlLeft, KeyC, ShiftLeft, KeyV] {
                            host.key(&KeyStroke::text(key, "", true));
                        }
                    }
                    if shot == "tree-duplicate" {
                        host.game().editor.select_many(["props".into()]);
                        host.key(&KeyStroke::text(ControlLeft, "", true));
                        host.key(&KeyStroke::text(KeyD, "", true));
                    }
                    if shot == "tree-menu" {
                        use amper_client::headless::{ScriptAction, ScriptFrame};
                        let action = host.game().editor.context_action.unwrap();
                        host.input().set_cursor_pixels(1, Vec2::new(120., 106.));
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
                    }
                    if !shot.starts_with("tree") {
                        host.game().camera.target = Vec3::new(0., -0.8, 0.);
                        host.game().camera.distance = 9.;
                        if shot == "sky" {
                            host.game().camera.pitch = 0.12;
                            host.game().camera.target.y = 0.3;
                        }
                        let game = host.game();
                        let editor = &mut game.editor;
                        editor.hidden.insert("rig/fill".into());
                        editor.locked.insert("stage/upright".into());
                        editor.select_many(["stage/block".into()]);
                        if shot == "export" {
                            editor.select_many(["stage".into()]);
                        }
                        if shot == "filters" {
                            editor.filter_tree("component:Light");
                        }
                        if matches!(shot, "rings" | "uniform") {
                            editor.key(&KeyStroke::text(
                                if shot == "rings" { KeyE } else { KeyR },
                                "",
                                true,
                            ));
                        }
                        if shot == "frame" {
                            editor.select_many(["stage/upright".into(), "stage/block".into()]);
                            editor.frame_request = Some(Default::default());
                        }
                        if shot == "warning" {
                            editor.focus_warning(game.scene.as_ref(), "rig/key");
                        }
                        if shot == "drop" {
                            editor.preview_parent(
                                game.scene.as_ref(),
                                "stage",
                                Path::new("crate.prefab.json"),
                            )?;
                        }
                        if shot == "children" {
                            editor.choose_child();
                        }
                    }
                }
                if matches!(shot, "script" | "script-enemy" | "paused") {
                    host.game().script.set(true);
                    if shot == "script-enemy" {
                        host.step(2);
                        host.key(&KeyStroke::text(F6, "", true));
                        host.step(1);
                        host.key(&KeyStroke::text(F6, "", false));
                    }
                }
                host.step(4);
                if shot == "paused" {
                    host.key(&KeyStroke::text(F4, "", true));
                    host.step(2);
                    host.key(&KeyStroke::text(F4, "", false));
                }
                if shot == "tree-paste" {
                    for key in [ShiftLeft, ControlLeft] {
                        host.key(&KeyStroke::text(key, "", false));
                    }
                    host.key(&KeyStroke::text(Enter, "", true));
                    host.step(2);
                    if host.game().scene.read("stage/block_2").is_none() {
                        return Err("Paste did not create a sibling".into());
                    }
                }
                if shot == "tree-range" && host.game().editor.selection().count() != 4 {
                    return Err("Range selection failed".into());
                }
                viewport::settle(&mut host)?;
                Ok(host.try_screenshot()?.save_png(path)?)
            }
            other => Err(format!("unknown screenshot {other}, use {SHOTS}").into()),
        };
    }
    panels.insert(
        0,
        Box::new(audio::AudioDock::new(
            browser,
            manifest.parent().unwrap(),
            false,
        )),
    );
    let strings = manifest.with_file_name("strings.json");
    let mut translations = None;
    if strings.is_file() {
        match localization::Localization::open(strings) {
            Ok(panel) => {
                translations = Some(panel.input.clone());
                panels.push(Box::new(panel));
            }
            Err(e) => eprintln!("Cannot load strings.json: {e}"),
        }
    }
    let debug_index = panels.len() + 1;
    let mut debugger =
        debugger::Debugger::new(manifest.parent().unwrap(), &project.scene(Path::new(name))?);
    let layout = manifest.with_extension("editor-layout");
    app::run(editor_config(), move |cx| {
        let mut desktop = Desktop::with_terrain(cx, project, Box::new(scene), panels, terrain)?;
        debugger.script = desktop.script.clone();
        let _ = desktop
            .script
            .project
            .set(manifest.parent().unwrap().to_owned());
        desktop
            .editor
            .panels
            .insert(debug_index, Box::new(debugger));
        desktop.load_plugins(manifest.parent().unwrap());
        desktop
            .editor
            .load_snap_settings(manifest.with_extension("snap.json"));
        if let Some(game) = &hot {
            let path = game.root().join("actions.json");
            if path.is_file() {
                let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
                let editor: serde_json::Value = serde_json::from_slice(EDITOR_ACTIONS)?;
                let contexts = data["contexts"]
                    .as_object_mut()
                    .ok_or("Missing action contexts")?;
                let names: Vec<_> = contexts
                    .values()
                    .filter_map(|c| c["actions"].as_object())
                    .flat_map(|a| a.keys().cloned())
                    .collect();
                if contexts
                    .insert("menu".into(), editor["contexts"]["menu"].clone())
                    .is_some()
                {
                    return Err("The menu context is reserved for the editor".into());
                }
                cx.input.load_actions(&DataPath::from_bytes(
                    path,
                    serde_json::to_vec(&data)?,
                    0,
                ))?;
                desktop.pointer = cx.input.action("pick");
                desktop.orbit = cx.input.action("orbit");
                desktop.editor.context_action = Some(cx.input.action("context"));
                desktop.hot_actions = names
                    .iter()
                    .map(|name| (amper_hot::api::key(name), cx.input.action(name)))
                    .collect();
                for &(_, action) in &desktop.hot_actions {
                    for binding in cx.input.bindings(action).unwrap_or_default() {
                        let chord = binding.control.split(':').next().unwrap_or_default();
                        if let Some(key) = chord.rsplit('+').next() {
                            desktop.hot_keys.insert(key.to_owned());
                        }
                    }
                }
            }
            desktop.rigs = hot_rig::load(cx, game.root())?;
            let bank = game.root().join("audio.json");
            if bank.is_file() {
                cx.audio.load_bank(&DataPath::new(bank))?;
            }
        }
        desktop.hot = hot;
        if translations.is_some() {
            cx.ui.load_editor_fonts();
        }
        desktop.translations = translations;
        desktop.editor.load_layout(layout);
        desktop.attach_workspace(manifest, "")?;
        #[cfg(debug_assertions)]
        desktop.follow_scene(cx.assets)?;
        Ok(desktop)
    });
    Ok(())
}

/// Hosts with a custom format can pass a loaded adapter and project-specific panels.
pub fn run(project: EditorProject, scene: Box<dyn SceneAdapter>, panels: Vec<Panel>) {
    app::run(editor_config(), move |cx| {
        Desktop::new(cx, project, scene, panels)
    });
}
const EDITOR_ACTIONS: &[u8] = br#"{"contexts":{"menu":{"actions":{"orbit":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseMiddle"}]},"context":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseRight"}]},"pick":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#;
fn editor_config() -> AppConfig {
    AppConfig {
        title: "Amper Editor",
        settings_key: "amper-editor",
        ..Default::default()
    }
}

struct Controls(
    std::rc::Rc<std::cell::RefCell<Option<String>>>,
    script::Toggle,
);
impl EditorPanel<PanelCx<'_>> for Controls {
    fn dock(&self) -> Dock {
        Dock::Bottom
    }
    fn extent(&self) -> f32 {
        44.
    }
    fn show(&mut self, cx: &mut PanelCx<'_>, b: Bounds) {
        let origin = Vec2::new(b.x, b.y);
        cx.frame
            .panels
            .push(Rect::new(origin, Vec2::new(b.width, b.height)));
        let warning = self.0.borrow();
        if b.width > 550. {
            let x = b.width - 310.;
            if cx.pressed
                && cx
                    .cursor
                    .is_some_and(|p| p.x >= b.x + x && p.x < b.x + x + 120.)
            {
                self.1.set(!self.1.get());
            }
            cx.frame.labels.push((
                origin + Vec2::new(x, 12.),
                if self.1.get() {
                    "3D  [Script]"
                } else {
                    "[3D]  Script"
                }
                .into(),
                [0.31, 0.83, 1., 1.],
            ));
        }
        let hint = if let Some(text) = warning.as_deref() {
            text
        } else if cx.editor.tree_keys() && b.width > 570. {
            "Arrows Navigate    Enter Frame    F2 Rename    Ctrl+N Add child"
        } else if cx.editor.tree_keys() {
            "Arrows Navigate    F2 Rename"
        } else if cx.editor.terrain_edit {
            "Sculpt   [ ] Radius   F8 Assets"
        } else if b.width > 980. {
            "B Paint   Shift+B Erase   F1 Help   F3 Script   MMB Orbit   Shift+MMB Pan   RMB + WASD Fly   F Focus   F6 VFX   F7 UI   F8 Tracks   F9 Sequencer   F4 Brush"
        } else {
            "MMB Orbit    Shift+MMB Pan    F Focus"
        };
        if b.width > 196. {
            let x = b.width - 176.;
            if cx.pressed && cx.cursor.is_some_and(|p| p.x >= b.x + x) {
                cx.editor.cycle_scale();
            }
            cx.frame.labels.push((
                origin + Vec2::new(x, 12.),
                cx.editor.scale_label(),
                [0.5, 0.8, 1., 1.],
            ));
        }
        let (hint, detail) = hint.split_once('\n').unwrap_or((hint, ""));
        let error = if hint.starts_with("Reload failed") {
            hint
        } else {
            detail
        };
        if !error.is_empty() {
            let pos = origin + Vec2::new(0., -76.);
            cx.frame
                .panels
                .push(Rect::new(pos, Vec2::new(b.width, 76.)));
            let mut rest = error;
            for i in 0..3 {
                if rest.is_empty() {
                    break;
                }
                let max = rest.floor_char_boundary(76.min(rest.len()));
                let end = if max == rest.len() {
                    max
                } else {
                    rest[..max].rfind(' ').filter(|&n| n > 0).unwrap_or(max)
                };
                cx.frame.fitted_values.push((
                    pos + Vec2::new(14., 4. + i as f32 * 22.),
                    rest[..end].to_owned(),
                    [1., 0.55, 0.45, 1.],
                    (b.width - 28.).max(1.),
                ));
                rest = rest[end..].trim_start();
            }
        }
        let hint = if hint.starts_with("Reload failed") {
            "F5 Play    Reload failed"
        } else {
            hint
        };
        if b.width > 230. {
            cx.frame.fitted_values.push((
                origin + Vec2::new(14., 12.),
                hint.into(),
                [0.7, 0.85, 1., 1.],
                b.width - 200.,
            ));
        }
    }
}

struct Camera {
    target: Vec3,
    distance: f32,
    yaw: f32,
    pitch: f32,
    keys: BTreeSet<KeyCode>,
}
impl Camera {
    fn offset(&self) -> Vec3 {
        self.orientation() * Vec3::Z * self.distance
    }
    fn orientation(&self) -> Quat {
        Quat::from_rotation_y(self.yaw) * Quat::from_rotation_x(-self.pitch)
    }
    fn advance(&mut self, dt: f32) {
        let axis = |a, b| f32::from(held(a, &self.keys)) - f32::from(held(b, &self.keys));
        let old = self.offset();
        self.yaw += axis(Action::Left, Action::Right) * dt * 1.6;
        self.pitch = (self.pitch + axis(Action::Down, Action::Up) * dt * 1.6)
            .clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
        if held(Action::Extend, &self.keys) {
            self.target += old - self.offset();
        }
        let movement = Vec3::new(
            axis(Action::StrafeRight, Action::StrafeLeft),
            axis(Action::Rise, Action::Fall),
            axis(Action::Backward, Action::Forward),
        );
        self.target += self.orientation() * movement.normalize_or_zero() * dt * 5.;
    }
}

#[derive(Default)]
struct Monitor {
    requests: std::cell::RefCell<viewport::cinematic::Requests>,
    output: std::cell::Cell<Option<([f32; 6], bool)>>,
    view: std::cell::Cell<[f32; 6]>,
    dirty: std::cell::Cell<bool>,
}
type Shot = std::rc::Rc<Monitor>;
struct SceneBackup {
    cinematic: bool,
    shot: Shot,
    scene: Box<dyn SceneAdapter>,
    history: amper_edit::History,
    panels: Vec<Panel>,
    dt: std::rc::Rc<std::cell::Cell<f32>>,
}
#[cfg(debug_assertions)]
#[derive(Default)]
struct SceneWatch {
    roots: BTreeSet<std::path::PathBuf>,
    retried: bool,
    rearm: bool,
    assets: u64,
    pending: bool,
    failed_at: Option<u64>,
}

struct Desktop {
    rigs: std::collections::BTreeMap<String, hot_rig::Rig>,
    hot: Option<amper_hot::Reload>,
    live_history: amper_edit::History,
    hot_keys: BTreeSet<String>,
    hot_actions: Vec<(u64, ActionId)>,
    playing: bool,
    tap: bool,
    buttons: i32,
    nav_job: Option<viewport::navigation::Bake>,
    nav_mesh: viewport::navigation::DebugMesh,
    crash_watch: Option<crashes::Watch>,
    crash_view: Option<crashes::View>,
    workspace: Option<workspace::Workspace>,
    plugins: plugins::Plugins,
    help: help::Help,
    script: script::Toggle,
    scatter: scatter::Stroke,
    close_prompt: Option<String>,
    track_request: Option<bool>,
    translations: Option<localization::Input>,
    #[cfg(debug_assertions)]
    scene_watch: Option<SceneWatch>,
    closing_bake: bool,
    quit: bool,
    terrain: Option<terrain::Shared>,
    hidden_browser: Option<Panel>,
    backup: Option<SceneBackup>,
    preview: Option<Preview>,
    closing: Option<Preview>,
    scene: Box<dyn SceneAdapter>,
    capture_scale: Option<f32>,
    editor: Editor,
    pointer: ActionId,
    orbit: ActionId,
    mesh: PickMesh,
    viewport: viewport::Viewport,
    warning: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    camera: Camera,
    navigation: amper_client::editor::Navigation,
}
impl Desktop {
    fn toggle_tracks(&mut self, shot: Option<&str>) -> Result<(), Error> {
        let selected = self.editor.selected.clone();
        let cinematic = matches!(shot, Some("sequence" | "sequence-inset" | "cinematic"));
        if let Some(base) = &self.backup
            && base.shot.dirty.get()
        {
            self.track_request = Some(cinematic);
            self.close_prompt = Some("Unsaved sequence".into());
            return Ok(());
        }
        self.change_tracks(shot, cinematic, selected)
    }

    fn finish_tracks(&mut self, save: bool, cinematic: bool) -> Result<(), Error> {
        if save {
            for panel in &mut self.editor.panels {
                if panel.unsaved() {
                    panel.save_resource(self.scene.as_mut(), &mut self.editor.history)?;
                }
            }
        }
        self.close_prompt = None;
        self.track_request = None;
        // The decision is complete. A failure to open another timeline belongs
        // to the restored editor, never to the application close prompt.
        if let Err(error) = self.change_tracks(
            cinematic.then_some("cinematic"),
            cinematic,
            self.editor.selected.clone(),
        ) {
            self.editor.property_error(&error.to_string());
        }
        Ok(())
    }

    fn change_tracks(
        &mut self,
        shot: Option<&str>,
        cinematic: bool,
        selected: Option<String>,
    ) -> Result<(), Error> {
        if let Some(base) = self.backup.take() {
            self.editor.property_keys(false);
            self.editor.reloaded();
            self.scene = base.scene;
            self.editor.history = base.history;
            self.editor.panels = base.panels;
            self.editor.selected.clone_from(&selected);
            if base.cinematic != cinematic {
                return self.toggle_tracks(shot);
            }
        } else {
            let mut tracks = anim::Timeline::open(self.scene.as_ref())?;
            if let Some(shot) = shot.filter(|_| !cinematic) {
                tracks.capture(shot == "curve")?;
            }
            let dt = tracks.dt.clone();
            let preview = tracks.preview();
            let inset = shot == Some("sequence-inset");
            let shot = Default::default();
            let panel: Panel = if cinematic {
                let mut panel = anim::Sequencer::open(
                    tracks,
                    self.scene.path().with_extension("sequence.json"),
                    std::rc::Rc::clone(&shot),
                )?;
                if inset {
                    panel.inset()
                }
                Box::new(panel)
            } else {
                Box::new(tracks)
            };
            self.suspend_plugins();
            self.editor.property_keys(true);
            let scene = std::mem::replace(&mut self.scene, Box::new(preview));
            let history = std::mem::take(&mut self.editor.history);
            self.editor.reloaded();
            let panels = std::mem::replace(&mut self.editor.panels, vec![panel]);
            self.backup = Some(SceneBackup {
                cinematic,
                shot,
                scene,
                history,
                panels,
                dt,
            });
        }
        self.editor.selected = selected;
        self.camera.keys.clear();
        Ok(())
    }

    fn open_preview(&mut self, kind: Kind) {
        self.suspend_plugins();
        self.editor.release_keys();
        self.camera.keys.clear();
        if let Some(previous) = self.preview.take() {
            self.closing = Some(previous);
        }
        self.preview = Some(Preview::new(self.editor.project.as_ref().unwrap(), kind));
    }
    fn with_terrain(
        cx: &mut InitCx<'_>,
        project: EditorProject,
        scene: Box<dyn SceneAdapter>,
        mut panels: Vec<Panel>,
        terrain: Option<terrain::Shared>,
    ) -> Result<Self, Error> {
        if let Some(panel) = &terrain {
            panels.insert(0, Box::new(panel.clone()));
            let vertices = [Vec3::ZERO, Vec3::Z, Vec3::X].map(|p| primitives::vertex(p, Vec3::Y));
            cx.render.register_model(
                ModelId(3),
                primitives::model(vertices.to_vec(), vec![0, 1, 2]),
            );
            panel.register_material(cx);
        }
        let mut desktop = Self::new(cx, project, scene, panels)?;
        desktop.editor.terrain_menu = terrain.is_some();
        desktop.terrain = terrain;
        Ok(desktop)
    }
    fn new(
        cx: &mut InitCx<'_>,
        project: EditorProject,
        scene: Box<dyn SceneAdapter>,
        mut panels: Vec<Panel>,
    ) -> Result<Self, Error> {
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("../../amper_client/examples/assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        cx.input
            .load_actions(&DataPath::from_bytes("actions.json", EDITOR_ACTIONS, 0))?;
        let model = primitives::cuboid();
        let mesh = pick_mesh(&model);
        cx.render.set_clear_color([0.035, 0.05, 0.08, 1.]);
        let viewport = viewport::Viewport::new(cx, &project, scene.as_ref(), &mut panels);
        cx.render.register_model(ModelId(u32::MAX - 8), model);
        cx.render
            .set_material_module(ModelId(u32::MAX - 8), anim::transparent_material());
        let mut editor = Editor::default();
        editor.field_documentation(help::field_doc);
        editor.register_component(
            "Light",
            SceneLamp {
                kind: "point".into(),
                color: [1.; 4],
                power: 1.,
                range: 8.,
                cone: 0.5,
            }
            .fields(),
        );
        editor.accept = Some(|e| {
            let power = e.components.get("Light").and_then(|c| c.get("power"));
            !matches!(power.map(|field| &field.value), Some(amper_edit::Value::Number(n)) if *n < 0.)
        });
        editor.rejection_reason = Some(|_| "Negative light power".into());
        editor.rejected_field = Some(|_| Some(("Light".into(), "power".into())));
        physics::register(&mut editor);
        viewport::navigation::register(&mut editor);
        editor.register_component("NavigationExclude", Default::default());
        editor.register_component("NavigationRegion", viewport::navigation::fields());
        for name in ["OccluderBox", "OccluderQuad"] {
            editor.register_component(
                name,
                Occluder {
                    enabled: true,
                    offset: Vec3::Y * 0.5,
                    size: Vec3::ONE,
                }
                .fields(),
            );
        }
        editor.register_component(
            "Occlusion",
            Occlusion {
                static_mesh: true,
                ignore_occlusion: false,
                occluder_only: false,
            }
            .fields(),
        );
        let canvas = CanvasItem {
            visible: true,
            z_index: 0,
            y_sort: false,
            modulate: [1.; 4],
        }
        .fields();
        let mut sprite = SpriteFields {
            texture: String::new(),
            region_origin: Vec2::ZERO,
            region_size: Vec2::ZERO,
            size: Vec2::splat(2.),
            pivot: Vec2::splat(0.5),
            flip_h: false,
            flip_v: false,
            tint: [1.; 4],
        }
        .fields();
        sprite.extend(canvas.clone());
        editor.register_component("CanvasItem", canvas);
        editor.register_component("Sprite2D", sprite);
        editor.register_component("Appearance", appearance());
        editor.register_component("GI Volume", gi_volume());
        editor.register_component(
            "GI Box",
            GiBox {
                half_size: Vec3::splat(0.5),
                albedo: [0.8, 0.8, 0.8, 1.],
            }
            .fields(),
        );
        viewport::register_environments(&mut editor, scene.path());
        editor.active = true;
        editor.fit_docks = true;
        editor.pan_action = Some(cx.input.action("orbit"));
        editor.context_action = Some(cx.input.action("context"));
        editor.icon_kind = Some(|_, e| {
            use amper_client::editor::IconKind;
            if e.components.contains_key("Light") {
                IconKind::Light
            } else if e.components.contains_key("Mesh") {
                IconKind::Mesh
            } else {
                IconKind::Entity
            }
        });
        editor.project = Some(project);
        let warning = std::rc::Rc::default();
        let script = script::Toggle::default();
        panels.push(Box::new(Controls(
            std::rc::Rc::clone(&warning),
            script.clone(),
        )));
        panels.push(Box::new(script::Script::new(script.clone(), scene.path())));
        editor.panels = panels;
        editor.selected = scene.ids().first().cloned();
        let target = initial_target(scene.as_ref(), editor.selected.as_deref());
        Ok(Self {
            hot: None,
            live_history: Default::default(),
            hot_keys: Default::default(),
            hot_actions: Vec::new(),
            rigs: Default::default(),
            playing: false,
            tap: false,
            buttons: 0,
            workspace: None,
            script,
            #[cfg(debug_assertions)]
            scene_watch: None,
            terrain: None,
            scatter: scatter::Stroke::default(),
            hidden_browser: None,
            crash_watch: crashes::Watch::new(),
            crash_view: None,
            plugins: Default::default(),
            help: Default::default(),
            close_prompt: None,
            track_request: None,
            closing_bake: false,
            quit: false,
            backup: None,
            preview: None,
            closing: None,
            scene,
            editor,
            mesh,
            translations: None,
            capture_scale: None,
            viewport,
            warning,
            pointer: cx.input.action("pick"),
            orbit: cx.input.action("orbit"),
            navigation: Default::default(),
            nav_job: None,
            nav_mesh: Default::default(),
            camera: Camera {
                target,
                distance: 9.,
                yaw: 0.4,
                pitch: 0.42,
                keys: BTreeSet::new(),
            },
        })
    }
}
impl Desktop {
    #[cfg(debug_assertions)]
    fn follow_scene(&mut self, assets: &mut amper_assets::Assets) -> Result<(), Error> {
        let project = self.editor.project.as_ref().unwrap();
        for root in project.scene_roots.iter().chain(&project.prefab_dirs) {
            let root = root.canonicalize()?;
            assets.watch_assets(&root)?;
            self.scene_watch
                .get_or_insert_with(SceneWatch::default)
                .roots
                .insert(root);
        }
        self.subscribe_scene(assets)?;
        // Reconcile once on the first safe frame, after installing all watches.
        self.scene_watch.as_mut().unwrap().pending = true;
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn subscribe_scene(&mut self, assets: &mut amper_assets::Assets) -> Result<(), Error> {
        self.subscribe_with(assets, || Ok(()))
    }

    #[cfg(debug_assertions)]
    fn subscribe_with(
        &mut self,
        assets: &mut amper_assets::Assets,
        mut before_install: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        let path = self.scene.path();
        let unresolved = if self
            .scene_watch
            .as_ref()
            .is_some_and(|w| w.failed_at.is_some())
        {
            JsonScene::prefab_inputs(path).unwrap_or_default()
        } else {
            Vec::new()
        };
        let inputs = self
            .scene
            .ids()
            .into_iter()
            .filter_map(|id| {
                let entity = self.scene.inspect(&id)?;
                amper_edit::prefab_source(path, &entity.prefab.as_ref()?.file).ok()
            })
            .chain(unresolved)
            .collect::<BTreeSet<_>>();
        let watch = self.scene_watch.get_or_insert_with(SceneWatch::default);
        // A nonrecursive watch cannot see files in a child created before
        // installation. Check the first missing component after installation.
        watch.rearm = true;
        for _ in 0..3 {
            let mut missing = BTreeSet::new();
            let mut dirs = BTreeSet::new();
            let mut dependencies = BTreeSet::new();
            for input in &inputs {
                // Resolve ".." even if several trailing components are missing.
                let Some((ancestor, base)) = input
                    .ancestors()
                    .skip(1)
                    .find_map(|p| p.canonicalize().ok().map(|base| (p, base)))
                else {
                    continue;
                };
                if input.parent() != Some(ancestor)
                    && let Some(first) = input.strip_prefix(ancestor)?.iter().next()
                {
                    missing.insert(base.join(first));
                }
                let mut target = base.clone();
                for component in input.strip_prefix(ancestor)?.iter() {
                    target.push(component);
                    dependencies.insert(target.clone());
                }
                if !watch.roots.iter().any(|root| base.starts_with(root)) {
                    // A parent reports atomic replacement of the watched directory.
                    if let Some(parent) = base.parent() {
                        dirs.insert(parent.to_owned());
                    }
                    dependencies.insert(base.clone());
                    dirs.insert(base);
                }
                if let Ok(real) = input.canonicalize() {
                    if let Some(parent) = real.parent()
                        && real != target
                        && !watch.roots.iter().any(|root| parent.starts_with(root))
                    {
                        dirs.insert(parent.to_owned());
                    }
                    dependencies.insert(real);
                }
            }
            before_install()?;
            assets.replace_input_directories(&dirs)?;
            if missing.iter().any(|p| p.is_dir()) {
                watch.pending = true;
                continue;
            }
            if !dirs.is_empty() && watch.failed_at.is_none() {
                watch.pending = true;
            }
            assets.watch_data_inputs(path, dependencies)?;
            watch.rearm = false;
            break;
        }
        self.scene_watch
            .get_or_insert_with(SceneWatch::default)
            .assets = self.scene.asset_revision();
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn refresh_scene(&mut self, assets: &mut amper_assets::Assets) -> Result<(), Error> {
        let Some(watch) = &mut self.scene_watch else {
            return Ok(());
        };
        if self.backup.is_some()
            || self.editor.pending_field()
            || self.editor.transforming()
            || self.editor.tree_pressed()
            || self.editor.editing_text()
            || self.editor.terrain_edit
        {
            return Ok(());
        }
        if watch.pending && watch.failed_at != self.scene.edit_revision() {
            // Retry a conflict on the next local edit (including Undo), or a
            // new disk notification. Never parse a bad file every frame.
            watch.failed_at = self.scene.edit_revision();
            let replaced = match self.scene.reload_if_clean() {
                Ok(replaced) => replaced,
                Err(error) => {
                    // A file can arrive between the failed parse and registration.
                    // Retry exactly once, then wait for an edit or notification.
                    if !watch.retried {
                        watch.retried = true;
                        self.subscribe_scene(assets)?;
                        self.scene_watch.as_mut().unwrap().failed_at = None;
                    }
                    return Err(error.into());
                }
            };
            if replaced {
                self.editor.reloaded_selection(self.scene.as_ref());
            }
            watch.retried = false;
            watch.pending = false;
            watch.failed_at = None;
        }
        if watch.rearm || self.scene.asset_revision() != watch.assets {
            self.subscribe_scene(assets)?;
        }
        Ok(())
    }

    fn pending_sidecars(scene: &dyn SceneAdapter) -> bool {
        [scene.animation_draft(), scene.sequence_draft()]
            .into_iter()
            .flatten()
            .any(amper_edit::tree::AnimationDraft::is_pending)
    }
    fn scene_changed(&self) -> bool {
        let scene = self
            .backup
            .as_ref()
            .map_or(self.scene.as_ref(), |base| base.scene.as_ref());
        if Self::pending_sidecars(scene) {
            return true;
        }
        match (scene.encode(), std::fs::read(scene.path())) {
            (Ok(current), Ok(saved)) => current != saved,
            _ => true,
        }
    }
    fn wait_for_bake(&mut self) -> Result<(), Error> {
        if self.backup.is_some() {
            self.toggle_tracks(None)?;
        }
        if self.preview.is_some() {
            self.closing = self.preview.take();
        }
        self.closing_bake = true;
        self.close_prompt = Some("Finishing occlusion bake".into());
        Ok(())
    }

    fn finish_close(&mut self, save: bool) -> Result<(), Error> {
        if save {
            if self.editor.pending_field() {
                return Err("Cancel close and finish the active field first".into());
            }
            if let Some(w) = &mut self.workspace {
                w.save_others()?;
            }
            if self.backup.is_some() {
                for panel in &mut self.editor.panels {
                    if panel.unsaved() {
                        panel.save_resource(self.scene.as_mut(), &mut self.editor.history)?;
                    }
                }
            }
            let (scene, panels, history) = match &mut self.backup {
                Some(base) => (&mut base.scene, &mut base.panels, &mut base.history),
                None => (
                    &mut self.scene,
                    &mut self.editor.panels,
                    &mut self.editor.history,
                ),
            };
            for panel in panels.iter_mut().chain(self.hidden_browser.iter_mut()) {
                panel.save_resource(scene.as_mut(), history)?;
            }
            if Self::pending_sidecars(scene.as_ref())
                || scene.encode()? != std::fs::read(scene.path()).unwrap_or_default()
            {
                scene.save()?;
                self.editor.scene_saves += 1;
            }
        }
        if let Some(t) = &self.terrain {
            t.finish_close(save)?;
        }
        if save && self.pending_bake() {
            self.wait_for_bake()?;
        } else {
            self.quit = true;
        }
        Ok(())
    }
}
impl Game for Desktop {
    fn pose_hooks(&mut self) -> Option<&mut dyn amper_anim::PoseHooks> {
        Some(&mut self.viewport.playback)
    }
    #[cfg(debug_assertions)]
    fn reload_data(&mut self, _: &Path, _: &[u8]) -> Result<(), Error> {
        if let Some(watch) = &mut self.scene_watch {
            // A directory can be replaced with identical contents.
            watch.rearm = true;
            watch.pending = true;
            watch.retried = false;
            watch.failed_at = None;
        }
        Ok(())
    }

    fn allow_close(&mut self) -> bool {
        let panels = self
            .backup
            .as_ref()
            .map_or(&self.editor.panels, |base| &base.panels);
        if self.editor.pending_field()
            || self
                .workspace
                .as_ref()
                .is_some_and(workspace::Workspace::dirty)
            || self.editor.panels.iter().any(|p| p.unsaved())
            || self.scene_changed()
            || self.terrain.as_ref().is_some_and(terrain::Shared::unsaved)
            || panels
                .iter()
                .chain(self.hidden_browser.iter())
                .any(|p| p.unsaved())
        {
            self.track_request = None;
            self.close_prompt = Some("Unsaved changes".into());
            self.camera.keys.clear();
            return false;
        }
        if self.pending_bake() {
            if let Err(e) = self.wait_for_bake() {
                self.close_prompt = Some(e.to_string());
            }
            return false;
        }
        true
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {
        self.nav_mesh.advance();
    }
    fn dev_capture(&self) -> bool {
        self.crash_view.is_some() || !self.playing || self.hot_actions.is_empty()
    }
    fn dev_motion(&mut self, delta: Vec2) {
        if self.crash_view.is_none() && !self.help.visible {
            self.navigation.motion(delta);
        }
    }
    fn dev_freelook(&self) -> bool {
        self.crash_view.is_none()
            && !self.help.visible
            && self.preview.is_none()
            && self.navigation.speed().is_some()
    }
    fn dev_key(&mut self, key: &KeyStroke) -> bool {
        if self.close_prompt.is_none()
            && self.crash_view.is_none()
            && let Some(panel) = self
                .translations
                .as_ref()
                .and_then(|input| input.route(key.physical))
        {
            return panel && self.editor.key(key);
        }
        if self.close_prompt.is_some() {
            if key.pressed && !key.repeat {
                match key.physical {
                    PhysicalKey::Code(Escape) => {
                        self.track_request = None;
                        self.close_prompt = None;
                        self.closing_bake = false;
                    }
                    PhysicalKey::Code(KeyS) if self.closing_bake => {}
                    PhysicalKey::Code(code @ (KeyS | KeyD)) => {
                        let result = match self.track_request {
                            Some(next) => self.finish_tracks(code == KeyS, next),
                            None => self.finish_close(code == KeyS),
                        };
                        if let Err(e) = result {
                            self.close_prompt = Some(e.to_string());
                        }
                    }
                    _ => {}
                }
            }
            return true;
        }
        if let Some(view) = &mut self.crash_view {
            if key.pressed && !key.repeat {
                match key.physical {
                    PhysicalKey::Code(F12) => self.refresh_reports(),
                    PhysicalKey::Code(Escape) => self.crash_view = None,
                    PhysicalKey::Code(code) => view.navigate(code),
                    _ => {}
                }
            }
            return true;
        }
        if !self.help.visible
            && key.pressed
            && key.physical == PhysicalKey::Code(F1)
            && let Some((component, field)) = self.editor.hovered_field()
            && let Some(path) = help::field_path(component, field)
        {
            self.help.open(path);
            self.camera.keys.clear();
            self.editor.release_keys();
            return true;
        }
        if self.help.key(key) {
            self.camera.keys.clear();
            self.editor.release_keys();
            return true;
        }
        if self.workspace_key(key) {
            return true;
        }
        if let PhysicalKey::Code(code) = key.physical {
            // Script stepping takes precedence over hot reset and panel cycling.
            if code == F4
                && self.script.focused.get()
                && self.preview.is_none()
                && (key.repeat || self.editor.focused_panel_key(key))
            {
                return true;
            }
            if self.hot.is_some() && self.preview.is_none() && self.backup.is_none() {
                if code == F5 {
                    if key.pressed && !key.repeat {
                        self.playing = !self.playing;
                        self.camera.keys.clear();
                        self.tap = false;
                        self.buttons = 0;
                    }
                    return true;
                }
                if code == F4
                    && key.pressed
                    && !key.repeat
                    && let Some(game) = &mut self.hot
                {
                    self.playing = false;
                    game.reset();
                    self.live_history = Default::default();
                    self.tap = false;
                    self.buttons = 0;
                    return true;
                }
                if self.playing
                    && !self.editor.editing_text()
                    && !self.camera.keys.contains(&ControlLeft)
                    && !self.camera.keys.contains(&ControlRight)
                    && self.hot_keys.contains(&format!("{code:?}"))
                {
                    return false;
                }
                if self.playing
                    && self.hot_actions.is_empty()
                    && (!key.pressed || !self.editor.editing_text())
                {
                    let bit = match code {
                        KeyW => 2,
                        KeyA => 4,
                        KeyS => 8,
                        KeyD => 16,
                        _ => 0,
                    };
                    if key.pressed {
                        self.buttons |= bit
                    } else {
                        self.buttons &= !bit
                    }
                    if bit != 0 {
                        return true;
                    }
                }
                if self.playing
                    && self.hot_actions.is_empty()
                    && code == Space
                    && !self.editor.editing_text()
                {
                    self.tap |= key.pressed && !key.repeat;
                    return true;
                }
            }

            if code == F3 && self.preview.is_none() && self.backup.is_none() {
                if key.pressed && !key.repeat {
                    if !self.editor.editing_text() && self.plugin_key(code) {
                        return true;
                    }
                    self.script.set(!self.script.get());
                    self.editor.release_keys();
                }
                return true;
            }
            if code == F4
                && !self.script.get()
                && key.pressed
                && !key.repeat
                && !self.editor.editing_text()
                && self.preview.is_none()
            {
                if let Err(e) = scatter::configure(&mut self.editor, self.scene.as_mut()) {
                    self.editor.property_error(&e.to_string());
                }
                return true;
            }
            if self.scatter.active() && key.pressed && self.scatter.adjust(code) {
                if code == Escape {
                    self.camera.keys.remove(&KeyB);
                }
                return true;
            }
            if matches!(code, BracketLeft | BracketRight)
                && self.editor.terrain_edit
                && self.editor.terrain_shortcuts()
                && self.preview.is_none()
            {
                if key.pressed {
                    self.terrain.as_ref().unwrap().resize(code == BracketRight);
                }
                return true;
            }
            if code == F8 && self.editor.terrain_edit && self.preview.is_none() {
                if key.pressed && !key.repeat {
                    self.editor.clear_panel_focus();
                    if let Some(browser) = self.hidden_browser.take() {
                        self.editor.panels.insert(1, browser);
                    } else {
                        self.hidden_browser = Some(self.editor.panels.remove(1));
                    }
                }
                return true;
            }
            if matches!(code, F8 | F9)
                && !self.editor.terrain_edit
                && key.pressed
                && !key.repeat
                && self.preview.is_none()
            {
                if let Err(e) = self.toggle_tracks((code == F9).then_some("cinematic")) {
                    self.editor.property_error(&e.to_string());
                }
                return true;
            }
            if key.pressed
                && !key.repeat
                && !self.script.get()
                && !self.editor.editing_text()
                && matches!(code, F6 | F7)
            {
                self.open_preview(if code == F6 { Kind::Vfx } else { Kind::Ui });
                return true;
            }
            if let Some(preview) = &mut self.preview {
                if key.pressed && code == Escape {
                    self.editor.release_keys();
                    self.closing = self.preview.take();
                } else if key.pressed
                    && (!key.repeat
                        || matches!(
                            code,
                            ArrowUp | ArrowDown | PageUp | PageDown | Minus | Equal
                        ))
                {
                    preview.key(code);
                }
                return true;
            }
            if key.pressed && !key.repeat && !self.editor.editing_text() && self.plugin_key(code) {
                return true;
            }
            if code == F12 {
                if self.script.get() {
                    return self.editor.key(key);
                }
                if key.pressed && !key.repeat {
                    self.refresh_reports();
                }
                return true;
            }
            if lookup(key.physical, false) == Some(Action::Toggle) {
                return true;
            }
            if key.pressed
                && (!self.editor.editing_text()
                    || (self.editor.terrain_edit && self.editor.terrain_shortcuts()))
            {
                self.camera.keys.insert(code);
            } else {
                self.camera.keys.remove(&code);
            }
        }
        self.editor.key(key)
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        self.script.dt.set(cx.time.real_dt);
        if self.closing_bake && !self.quit && !cx.size.contains(&0) {
            self.viewport(cx);
            if !self.pending_bake() {
                self.closing_bake = false;
                match self.close_bake_result() {
                    Ok(()) => self.quit = true,
                    Err(e) => self.close_prompt = Some(e),
                }
            }
        }
        if self.close_prompt.is_some() {
            cx.shell.quit = self.quit;
            return;
        }
        if cx.size.contains(&0) {
            return;
        }
        if let Some(report) = self.crash_watch.as_mut().and_then(crashes::Watch::changed) {
            self.open_reports(report);
        }
        if self.crash_view.is_some() {
            return;
        }
        self.help.pending();
        if self.help.visible {
            self.help.present(cx, self.pointer);
            return;
        }
        #[cfg(debug_assertions)]
        if let Err(error) = self.refresh_scene(cx.assets) {
            self.editor.property_error(&error.to_string());
        }
        if self.preview.is_some() || self.backup.is_some() {
            self.playing = false;
            self.tap = false;
        }
        if let Some(game) = &mut self.hot
            && self.backup.is_none()
        {
            if let Err(error) = game.sync_scene(self.scene.as_ref()) {
                game.error = Some(error);
                self.playing = false;
            }
            for &(key, action) in &self.hot_actions {
                let value = if self.playing && !self.editor.editing_text() {
                    cx.input.state().get(action)
                } else {
                    Default::default()
                };
                game.binding(
                    key,
                    value.held,
                    value.axis.to_array(),
                    value.edges.pressed,
                    value.edges.released,
                );
            }
            game.frame_checked(
                if self.playing {
                    cx.time.real_dt.min(0.1)
                } else {
                    0.
                },
                i32::from(std::mem::take(&mut self.tap)) | self.buttons,
                &|staged| {
                    staged.validate_rigs(self.rigs.keys().map(|name| amper_hot::api::key(name)))?;
                    for (name, rig) in &self.rigs {
                        if let Some(state) = staged.rig(amper_hot::api::key(name)) {
                            rig.validate(cx.anim, state)?;
                        }
                    }
                    Ok(())
                },
            );
            for key in game.sounds() {
                if let Some(sound) = cx.audio.sound(&key.to_string()) {
                    cx.audio
                        .play(sound, amper_audio::Emit::Ui, &Default::default());
                }
            }
        }
        if let Some(mut previous) = self.closing.take() {
            previous.stop(cx.vfx);
        }
        if let Some(preview) = &mut self.preview {
            if cx.input.state().get(self.pointer).edges.pressed > 0 {
                preview.click = cx.input.cursor_pixels();
            }
            return preview.present(cx);
        }
        if self.workspace_frame(cx) {
            return;
        }
        if let Some(base) = &self.backup {
            base.dt.set(cx.time.real_dt);
        }
        if self.backup.is_none()
            && let Some(t) = &self.terrain
        {
            let was = self.editor.terrain_edit;
            t.sync(&mut self.editor, self.scene.as_mut());
            if was != self.editor.terrain_edit {
                self.editor.clear_panel_focus();
            }
            if !was && self.editor.terrain_edit {
                self.hidden_browser = Some(self.editor.panels.remove(1));
                self.camera.pitch = 0.78;
                (self.camera.target, self.camera.distance) = t.frame();
            } else if was
                && !self.editor.terrain_edit
                && let Some(browser) = self.hidden_browser.take()
            {
                self.editor.panels.insert(1, browser);
            }
        }
        let camera = &mut self.camera;
        if self.editor.editing_text()
            || self.editor.transforming()
            || (self.editor.terrain_edit && self.editor.terrain_shortcuts())
        {
            camera.keys.clear();
        } else {
            if self.editor.tree_keys() || self.editor.inspector_navigation() {
                camera.keys.retain(|k| {
                    !matches!(
                        lookup((*k).into(), false),
                        Some(Action::Left | Action::Right | Action::Up | Action::Down)
                    )
                });
            }
            camera.advance(cx.time.real_dt.min(0.1));
        }
        self.editor
            .display_scale(self.capture_scale.unwrap_or(cx.display_scale()));
        self.refresh_plugins();
        self.editor.prepare_docks(cx, self.pointer);
        if self.editor.panels.iter().any(|p| p.owns_viewport()) {
            let empty = PickMesh::new(Vec::new());
            self.editor.present(
                cx,
                self.scene.as_mut(),
                glam::Mat4::IDENTITY,
                self.pointer,
                |_| &empty,
            );
            *self.warning.borrow_mut() = Some("2D    MMB Pan    Wheel Zoom    RMB Erase".into());
            return;
        }
        if let Some(b) = &self.backup {
            let cam = &self.camera;
            b.shot.view.set([
                cam.target.x,
                cam.target.y,
                cam.target.z,
                cam.distance,
                cam.yaw,
                cam.pitch,
            ]);
        }
        let saved = (
            self.camera.target,
            self.camera.distance,
            self.camera.yaw,
            self.camera.pitch,
        );
        let shot = self
            .backup
            .as_ref()
            .and_then(|b| b.shot.output.get())
            .and_then(|(pose, full)| full.then_some(pose));
        if let Some([x, y, z, d, yaw, pitch]) = shot {
            self.camera.target = Vec3::new(x, y, z);
            self.camera.distance = d;
            self.camera.yaw = yaw;
            self.camera.pitch = pitch;
        }
        self.viewport(cx);
        if shot.is_some() {
            (
                self.camera.target,
                self.camera.distance,
                self.camera.yaw,
                self.camera.pitch,
            ) = saved;
        }
        if self.scatter.active() {
            self.viewport.warning = Some(self.scatter.hint());
        }
        self.warning.borrow_mut().clone_from(&self.viewport.warning);
        if let Some(game) = &self.hot {
            let hint = if let Some(e) = &game.error {
                format!("Reload failed    {e}")
            } else if game.generation == 0 {
                "Building game...".into()
            } else {
                format!("F5 Play    Game loaded    Revision {}", game.generation)
            };
            let hint = if self.playing {
                format!(
                    "F5 Pause    Rev {}    {}\n{}",
                    game.generation,
                    game.hud,
                    game.error.as_deref().unwrap_or("")
                )
            } else {
                hint
            };
            if self.playing || game.error.is_some() || self.viewport.warning.is_none() {
                *self.warning.borrow_mut() = Some(hint);
            }
        }
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        use amper_ui::accessibility::CloseDecision;
        if let Some(action) = cx.ui.accessible_close_dialog(self.close_prompt.as_deref()) {
            match action {
                CloseDecision::Cancel => self.close_prompt = None,
                _ => {
                    if let Err(e) = self.finish_close(action == CloseDecision::Save) {
                        self.close_prompt = Some(e.to_string());
                    }
                }
            }
            cx.ui.accessible_close_dialog(self.close_prompt.as_deref());
        }
        if let Some(message) = &self.close_prompt {
            let mut overlay = amper_client::ui::DevOverlay::default();
            overlay
                .panels
                .push(Rect::new(Vec2::splat(24.), Vec2::new(560., 110.)));
            overlay.labels.push((
                Vec2::new(44., 44.),
                message.chars().take(58).collect(),
                [1.; 4],
            ));
            overlay.labels.push((
                Vec2::new(44., 86.),
                if self.track_request.is_some() {
                    "S   Save sequence      D   Discard      Esc   Cancel"
                } else if self.closing_bake {
                    "D   Close without bake       Esc   Return to scene"
                } else {
                    "S   Save all       D   Discard       Esc   Cancel"
                }
                .into(),
                [0.25, 0.86, 1., 1.],
            ));
            cx.ui.dev_overlay(overlay);
            return;
        }
        if let Some(report) = &self.crash_view {
            let mut overlay = amper_client::ui::DevOverlay::default();
            overlay
                .panels
                .push(Rect::new(Vec2::splat(24.), Vec2::new(840., 462.)));
            overlay.labels.push((
                Vec2::new(44., 44.),
                "Playtest crashes    Left / Right   PgUp / PgDn   F12  Refresh   Esc  Close".into(),
                [0.25, 0.86, 1., 1.],
            ));
            for (i, line) in report.visible().take(16).enumerate() {
                overlay.labels.push((
                    Vec2::new(44., 80. + 24. * i as f32),
                    line.chars().take(86).collect(),
                    [1.; 4],
                ));
            }
            cx.ui.dev_overlay(overlay);
            return;
        } else if self.help.visible {
            cx.ui
                .dev_overlay_scaled(std::mem::take(&mut self.help.frame), self.help.scale);
            return;
        }
        if let Some(preview) = &mut self.preview {
            return preview.draw(cx);
        }
        if let Some(w) = &mut self.workspace
            && let Some((overlay, scale, _)) = w.overlay.take()
        {
            w.upload_plane(cx);
            cx.ui.dev_overlay_scaled(overlay, scale);
            return;
        }
        if let Some(t) = &self.terrain {
            t.upload(cx);
        }
        if let Some(input) = &self.translations {
            input.sync(cx.ui);
        }
        self.editor.ui(cx.ui)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    #[cfg(debug_assertions)]
    #[test]
    fn scene_save_reaches_the_next_editor_frame() -> Result<(), Error> {
        saved_frame(false)
    }

    #[cfg(debug_assertions)]
    #[test]
    fn prefab_save_reaches_the_next_editor_frame() -> Result<(), Error> {
        saved_frame(true)
    }

    #[cfg(debug_assertions)]
    fn saved_frame(prefab: bool) -> Result<(), Error> {
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch)?;
        let dir = tempfile::tempdir_in(scratch)?;
        let root = dir.path().canonicalize()?;
        let path = root.join("scene.json");
        let project = EditorProject {
            asset_roots: vec![root.clone()],
            scene_roots: vec![root],
            prefab_dirs: vec![],
        };
        let mut disk = JsonScene::new(path.clone(), Default::default());
        let branch = path.with_file_name("block.prefab");
        let mut block = amper_edit::Entity::default();
        if prefab {
            std::fs::write(&branch, serde_json::to_vec(&block)?)?;
            disk.spawn(
                "block",
                amper_edit::Entity::instance(&path, "block.prefab".into())?,
            )?;
        } else {
            disk.spawn("block", block.clone())?;
        }
        disk.save()?;
        let draw = std::env::var_os("AMPER_RELOAD_GPU").is_some();
        let mut host = Headless::new(
            HeadlessConfig {
                size: [960, 540],
                gpu: if draw { Gpu::Any } else { Gpu::None },
                ..Default::default()
            },
            |cx| {
                let mut game = Desktop::new(
                    cx,
                    project,
                    Box::new(JsonScene::load_checked(&path)?),
                    vec![],
                )?;
                // Save after load but before watcher registration.
                disk.spawn("startup", Default::default())?;
                disk.save()?;
                game.follow_scene(cx.assets)?;
                Ok(game)
            },
        )?;
        host.try_step()?;
        assert!(host.game().scene.inspect("startup").is_some());
        let before = if draw {
            Some(host.try_screenshot()?.rgba)
        } else {
            None
        };
        let mut other = amper_edit::Entity::default();
        other.transform.translation.x = 0.8;
        disk.spawn("light", other)?;
        // wall-clock: hang guard and diagnostic for real filesystem events.
        let start = std::time::Instant::now();
        if prefab {
            block.transform.scale = Vec3::splat(2.);
            std::fs::write(&branch, serde_json::to_vec(&block)?)?;
        } else {
            disk.save()?;
        }
        for _ in 0..12_000 {
            host.try_step()?;
            let visible = if prefab {
                host.game()
                    .scene
                    .inspect("block")
                    .is_some_and(|e| e.transform.scale == Vec3::splat(2.))
            } else {
                host.game().scene.inspect("light").is_some()
            };
            if visible {
                if let Some(old) = &before {
                    let pixels = host.try_screenshot()?.rgba;
                    let changed = pixels
                        .chunks(960 * 4)
                        .zip(old.chunks(960 * 4))
                        .flat_map(|(a, b)| a[300 * 4..560 * 4].iter().zip(&b[300 * 4..560 * 4]))
                        .filter(|(a, b)| a.abs_diff(**b) > 30)
                        .count();
                    assert!(changed > 100, "viewport did not reflect the save");
                }
                eprintln!(
                    "{} save to editor frame {:?}",
                    if prefab { "prefab" } else { "scene" },
                    start.elapsed()
                );
                assert_eq!(host.game().editor.selected.as_deref(), Some("block"));
                return Ok(());
            }
            if start.elapsed() >= std::time::Duration::from_secs(60) {
                break;
            }
            // wall-clock: poll backoff for OS watcher delivery.
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Err("scene reload timed out after 60 seconds".into())
    }

    #[cfg(debug_assertions)]
    #[test]
    fn external_prefabs_recover_after_directory_replacement() -> Result<(), Error> {
        external_recovery(false)
    }

    #[cfg(debug_assertions)]
    #[test]
    fn prefab_arrives_after_directory_created_during_registration() -> Result<(), Error> {
        external_recovery(true)
    }

    #[cfg(debug_assertions)]
    fn external_recovery(staged: bool) -> Result<(), Error> {
        use amper_edit::Entity;
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch");
        std::fs::create_dir_all(&scratch)?;
        let dir = tempfile::tempdir_in(scratch)?;
        let root = dir.path().canonicalize()?;
        let scenes = root.join("scenes");
        let shared = root.join("shared/new");
        std::fs::create_dir_all(&scenes)?;
        std::fs::create_dir_all(&shared)?;
        let path = scenes.join("scene.json");
        let file = shared.join("tree.prefab");
        let write = |scale: f32| -> Result<(), Error> {
            let mut entity = Entity::default();
            entity.transform.scale.x = scale;
            std::fs::write(&file, serde_json::to_vec(&entity)?)?;
            Ok(())
        };
        write(1.)?;
        let project = EditorProject {
            asset_roots: vec![root.clone()],
            scene_roots: vec![scenes],
            prefab_dirs: vec![],
        };
        let mut disk = JsonScene::new(path.clone(), Default::default());
        disk.spawn(
            "tree",
            Entity::instance(&path, "../shared/new/tree.prefab".into())?,
        )?;
        disk.save()?;
        let mut host = Headless::new(HeadlessConfig::default(), |cx| {
            let mut game = Desktop::new(
                cx,
                project,
                Box::new(JsonScene::load_checked(&path)?),
                vec![],
            )?;
            std::fs::remove_dir_all(root.join("shared"))?;
            game.follow_scene(cx.assets)?;
            assert!(game.refresh_scene(cx.assets).is_err());
            assert!(game.scene_watch.as_ref().unwrap().failed_at.is_none());
            assert!(game.refresh_scene(cx.assets).is_err());
            assert!(game.scene_watch.as_ref().unwrap().failed_at.is_some());
            if staged {
                // No event from the old ancestor watch may rescue this test.
                cx.assets.replace_input_directories(&BTreeSet::new())?;
                let mut installs = 0;
                game.subscribe_with(cx.assets, || {
                    installs += 1;
                    std::fs::create_dir_all(&shared)?;
                    Ok(())
                })?;
                assert_eq!(installs, 2);
                assert!(!file.exists());
                game.refresh_scene(cx.assets)?;
            }
            Ok(game)
        })?;
        for scale in [1., 2., 3., 4.] {
            if scale == 3. {
                std::fs::remove_dir_all(&shared)?;
            }
            std::fs::create_dir_all(&shared)?;
            write(scale)?;
            // wall-clock: hang guard for real filesystem delivery.
            let start = std::time::Instant::now();
            for _ in 0..12000 {
                host.try_step()?;
                if !host.game().scene_watch.as_ref().unwrap().pending
                    && host.game().scene.inspect("tree").unwrap().transform.scale.x == scale
                    || start.elapsed() >= std::time::Duration::from_secs(60)
                {
                    break;
                }
                // wall-clock: poll backoff for OS notifications.
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!host.game().scene_watch.as_ref().unwrap().pending);
            assert_eq!(
                host.game().scene.inspect("tree").unwrap().transform.scale.x,
                scale
            );
        }
        Ok(())
    }

    #[test]
    fn inspector_menu_copies_axis_path() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut menu = None;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| {
                let desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
                menu = Some(cx.input.action("context"));
                Ok(desktop)
            },
        )?;
        let left = host.game().pointer;
        for (frame, action, y, held) in [
            (1, menu.unwrap(), 130., true),
            (2, menu.unwrap(), 130., false),
            (3, left, 220., true),
        ] {
            host.input().set_cursor_pixels(frame, Vec2::new(1300., y));
            host.input().set_frame(
                frame,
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
        assert_eq!(host.clipboard(), Some("/transform/translation/1"));
        Ok(())
    }

    fn focus_tree(host: &mut Headless<Desktop>) {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let action = host.game().pointer;
        host.input().set_cursor_pixels(0, Vec2::new(100., 106.));
        host.step(1);
        assert!(
            !host.game().editor.tree_keys(),
            "hover must not steal camera keys"
        );
        for (frame, held) in [(1, true), (2, false)] {
            host.input().set_cursor_pixels(frame, Vec2::new(100., 106.));
            host.input().set_frame(
                frame,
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
        host.step(2);
        assert!(host.game().editor.tree_keys());
    }
    #[test]
    fn script_and_sequencer_have_independent_shortcuts() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut host = Headless::new(HeadlessConfig::default(), |cx| {
            Desktop::new(cx, project, Box::new(scene), vec![])
        })?;
        for (key, script, sequence) in [(F3, true, false), (F3, false, false), (F9, false, true)] {
            host.key(&KeyStroke::text(key, "", true));
            host.step(1);
            host.key(&KeyStroke::text(key, "", false));
            assert_eq!(host.game().script.get(), script);
            assert_eq!(host.game().backup.is_some(), sequence);
        }
        let d = host.game();
        d.backup.as_ref().unwrap().shot.dirty.set(true);
        d.toggle_tracks(None)?;
        assert_eq!(d.track_request, Some(false));
        d.dev_key(&KeyStroke::text(F8, "", true));
        assert!(d.backup.as_ref().unwrap().cinematic);
        d.dev_key(&KeyStroke::text(Escape, "", true));
        assert!(d.backup.as_ref().unwrap().shot.dirty.get());
        d.toggle_tracks(None)?;
        d.dev_key(&KeyStroke::text(KeyD, "", true));
        assert!(!d.backup.as_ref().unwrap().cinematic);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("broken.json");
        std::fs::write(path.with_extension("sequence.json"), "invalid")?;
        d.backup.as_mut().unwrap().scene = Box::new(JsonScene::new(path, Default::default()));
        d.track_request = Some(true);
        d.close_prompt = Some("Unsaved sequence".into());
        d.dev_key(&KeyStroke::text(KeyD, "", true));
        assert!(d.close_prompt.is_none());
        assert!(!d.quit);
        assert!(d.backup.is_none());
        d.toggle_tracks(None)?;
        d.toggle_tracks(None)?;
        assert!(d.backup.is_none());
        Ok(())
    }

    #[test]
    fn tree_keyboard_and_subtree_delete() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let before = scene.encode()?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 840],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        focus_tree(&mut host);
        let yaw = host.game().camera.yaw;
        let press = |host: &mut Headless<Desktop>, code| {
            host.key(&KeyStroke::text(code, "", true));
            host.step(1);
            host.key(&KeyStroke::text(code, "", false));
        };
        for code in [ArrowLeft, ArrowRight, ArrowRight] {
            press(&mut host, code);
        }
        assert_eq!(host.game().camera.yaw, yaw);
        assert_eq!(host.game().editor.selected.as_deref(), Some("stage/block"));
        press(&mut host, Enter);
        assert!(host.game().editor.frame_request.is_some());
        host.key(&KeyStroke::text(ControlLeft, "", true));
        press(&mut host, KeyN);
        press(&mut host, Enter);
        host.key(&KeyStroke::text(ControlLeft, "", false));
        assert!(host.game().scene.read("stage/block/node").is_some());
        press(&mut host, F2);
        press(&mut host, Escape);
        assert!(!host.game().editor.editing_text());
        press(&mut host, ArrowLeft);
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        press(&mut host, ArrowDown);
        host.key(&KeyStroke::text(ShiftLeft, "", false));
        assert_eq!(host.game().editor.selection().count(), 2);
        press(&mut host, Delete);
        assert_eq!(
            host.game().scene.ids(),
            ["stage", "stage/key", "stage/mini", "stage/upright"]
        );
        press(&mut host, KeyZ);
        assert!(host.game().scene.read("stage/block/node").is_some());
        press(&mut host, KeyZ);
        assert_eq!(host.game().scene.encode()?, before);
        Ok(())
    }

    #[test]
    fn additive_arrows_do_not_reorder() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let before = scene.encode()?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        focus_tree(&mut host);
        host.game().editor.select_many(["stage/block".into()]);
        for code in [ControlLeft, ShiftLeft, ArrowDown] {
            host.key(&KeyStroke::text(code, "", true));
        }
        host.step(1);
        assert_eq!(host.game().editor.selection().count(), 2);
        assert_eq!(host.game().scene.encode()?, before);
        Ok(())
    }
    #[test]
    fn open_menu_consumes_keys_and_multi_selection_blocks_single_actions() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let before = scene.encode()?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 600],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        focus_tree(&mut host);
        host.game()
            .editor
            .select_many(["stage/block".into(), "stage/upright".into()]);
        for code in [
            ContextMenu,
            ArrowDown,
            Delete,
            Escape,
            ControlLeft,
            KeyN,
            F2,
        ] {
            host.key(&KeyStroke::text(code, "", true));
            host.step(1);
            host.key(&KeyStroke::text(code, "", false));
        }
        assert!(!host.game().editor.editing_text());
        assert_eq!(host.game().editor.selection().count(), 2);
        assert_eq!(host.game().scene.encode()?, before);
        Ok(())
    }
    #[test]
    fn preview_switch_releases_scene_modifiers() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let before = scene.encode()?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        for (first, second) in [(F6, F7), (F7, F6)] {
            focus_preview(&mut host, first, second);
            assert_eq!(host.game().scene.encode()?, before);
            assert_eq!(host.game().editor.selection().count(), 1);
        }
        Ok(())
    }
    fn focus_preview(
        host: &mut Headless<Desktop>,
        first: winit::keyboard::KeyCode,
        second: winit::keyboard::KeyCode,
    ) {
        host.game().editor.select_many(["stage/block".into()]);
        for (code, pressed) in [
            (ControlLeft, true),
            (ShiftLeft, true),
            (first, true),
            (ControlLeft, false),
            (second, true),
            (ShiftLeft, false),
            (Escape, true),
            (KeyX, true),
        ] {
            host.key(&KeyStroke::text(code, "", pressed));
        }
        host.step(1);
    }
    #[test]
    fn cut_paste_and_undo_subtree() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let before = scene.encode()?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        host.game().editor.select_many(["stage".into()]);
        host.key(&KeyStroke::text(ControlLeft, "", true));
        for (i, key) in [KeyX, KeyV, KeyZ, KeyZ].into_iter().enumerate() {
            host.input()
                .set_cursor_pixels(i as u64, Vec2::new(110., 110.));
            host.key(&KeyStroke::text(key, "", true));
            host.step(1);
            host.key(&KeyStroke::text(key, "", false));
            if i % 2 == 0 {
                assert!(host.game().scene.ids().is_empty());
            } else {
                assert_eq!(host.game().scene.encode()?, before);
            }
        }
        Ok(())
    }

    #[test]
    fn right_click_add_child_and_undo() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![]),
        )?;
        let right = host.game().editor.context_action.unwrap();
        let left = host.game().pointer;
        for (frame, action, held, y) in [
            (1, right, true, 130.),
            (2, right, false, 130.),
            (3, left, true, 106.),
            (4, left, false, 106.),
        ] {
            host.input().set_cursor_pixels(frame, Vec2::new(120., y));
            host.input().set_frame(
                frame,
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
        host.key(&KeyStroke::text(Enter, "", true));
        host.step(1);
        assert!(host.game().scene.read("stage/block/node").is_some());
        host.key(&KeyStroke::text(KeyZ, "", true));
        host.step(1);
        assert!(host.game().scene.read("stage/block/node").is_none());
        Ok(())
    }

    #[test]
    fn material_inspector_typed_edit_undo_redo_save() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let path = root.join("sample.material.json");
        let mut png = png::Encoder::new(std::fs::File::create(root.join("tile.png"))?, 2, 2);
        png.set_color(png::ColorType::Rgba);
        png.write_header()?.write_image_data(&[255; 16])?;
        std::fs::write(
            &path,
            include_str!("../../../examples/editor/copper.material.json"),
        )?;
        let project = EditorProject {
            asset_roots: vec![root.into()],
            scene_roots: vec![],
            prefab_dirs: vec![],
        };
        let mut browser = AssetBrowser::new(root, &project)?;
        browser.capture_preview("material")?;
        let scene = JsonScene::new(root.join("world.scene"), Default::default());
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
        )?;
        let action = host.game().pointer;
        let click = |host: &mut Headless<Desktop>, start, x, y| {
            for held in [true, false] {
                let frame = start + u64::from(!held);
                host.input().set_cursor_pixels(frame, Vec2::new(x, y));
                host.input().set_frame(
                    frame,
                    ScriptFrame {
                        actions: vec![ScriptAction {
                            action,
                            held,
                            axis: Vec2::ZERO,
                        }],
                        ..Default::default()
                    },
                );
                host.step(1);
            }
        };
        host.step(1);
        click(&mut host, 1u64, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "0.321", true));
        host.key(&KeyStroke::text(Enter, "", true));
        host.step(1);
        click(&mut host, 4u64, 1230., 35.);
        click(&mut host, 6u64, 1350., 35.);
        let red = || -> Result<f64, Error> {
            Ok(
                serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path)?)?["base_color"]
                    [0]
                .as_f64()
                .unwrap(),
            )
        };
        assert_eq!(red()?, 0.92);
        click(&mut host, 8u64, 1290., 35.);
        click(&mut host, 10u64, 1350., 35.);
        assert_eq!(red()?, 0.321);
        click(&mut host, 12, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "0.6", true));
        host.key(&KeyStroke::text(Tab, "", true));
        host.step(1);
        host.key(&KeyStroke::text(Digit0, "0.1", true));
        host.key(&KeyStroke::text(Escape, "", true));
        host.step(1);
        click(&mut host, 16, 1350., 35.);
        assert_eq!(red()?, 0.6);
        let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        assert_eq!(doc["base_color"][1], 0.38);
        click(&mut host, 18, 1330., 118.);
        click(&mut host, 20, 1200., 465.);
        host.key(&KeyStroke::text(Digit0, "#ff008080", true));
        host.key(&KeyStroke::text(Enter, "", true));
        host.step(1);
        click(&mut host, 23, 1360., 35.);
        click(&mut host, 25, 1350., 35.);
        assert_eq!(red()?, 1.);
        click(&mut host, 27, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "0.5", true));
        host.step(1);
        click(&mut host, 30, 1350., 35.);
        assert_eq!(red()?, 0.5);
        let drag = |host: &mut Headless<Desktop>, start: u64, from: Vec2, to: Vec2| {
            for (i, pos) in [from, from.lerp(to, 0.5), to, to].into_iter().enumerate() {
                let frame = start + i as u64;
                host.input().set_cursor_pixels(frame, pos);
                host.input().set_frame(
                    frame,
                    ScriptFrame {
                        actions: vec![ScriptAction {
                            action,
                            held: i < 3,
                            axis: Vec2::ZERO,
                        }],
                        ..Default::default()
                    },
                );
                host.step(1);
            }
        };
        drag(
            &mut host,
            32,
            Vec2::new(1300., 148.),
            Vec2::new(1340., 148.),
        );
        click(&mut host, 36, 1350., 35.);
        assert_eq!(red()?, 0.7);
        click(&mut host, 38, 1230., 35.);
        click(&mut host, 40, 1350., 35.);
        assert_eq!(red()?, 0.5);
        drag(&mut host, 42, Vec2::new(610., 825.), Vec2::new(1300., 278.));
        click(&mut host, 46, 1350., 35.);
        let read = || -> Result<serde_json::Value, Error> {
            Ok(serde_json::from_slice(&std::fs::read(&path)?)?)
        };
        assert_eq!(read()?["base_color_texture"], "tile.png");
        click(&mut host, 48, 1390., 278.);
        click(&mut host, 50, 1350., 35.);
        assert!(read()?["base_color_texture"].is_null());
        // Do not press Enter between typing Red and opening the picker.
        click(&mut host, 52, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "0.25", true));
        host.step(1);
        click(&mut host, 55, 1330., 118.);
        click(&mut host, 57, 1312., 496.);
        host.key(&KeyStroke::text(Digit0, "0.8", true));
        host.step(1);
        click(&mut host, 60, 1360., 35.);
        click(&mut host, 62, 1350., 35.);
        assert_eq!(red()?, 0.25);
        assert_eq!(read()?["base_color"][3], 0.8);
        host.game().scene.save()?;
        click(&mut host, 64, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "1e", true));
        host.step(1);
        click(&mut host, 67, 1312., 180.);
        assert!(host.game().editor.editing_text());
        host.key(&KeyStroke::text(Escape, "", true));
        host.step(1);
        assert!(!host.game().editor.editing_text());
        click(&mut host, 70, 1312., 148.);
        host.key(&KeyStroke::text(Digit0, "1.00000e-12", true));
        host.step(1);
        let saved = std::fs::read(&path)?;
        std::fs::write(
            &path,
            include_str!("../../../examples/editor/copper.material.json"),
        )?;
        host.step(3);
        assert!(!host.game().allow_close());
        host.key(&KeyStroke::text(KeyS, "", true));
        assert!(!host.game().quit);
        std::fs::write(&path, saved)?;
        host.key(&KeyStroke::text(Escape, "", true));
        assert!(host.game().close_prompt.is_none());
        assert!(!host.game().allow_close());
        host.key(&KeyStroke::text(KeyS, "", true));
        assert!(host.game().quit);
        assert!((red()? - 1e-12).abs() < 1e-18);
        Ok(())
    }
    #[test]
    fn preview_double_click_edit_and_save() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        use amper_edit::{Document, Entity};
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("preview-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let root = root.canonicalize()?;
        let path = root.join("block.prefab");
        let mut scene = JsonScene::new(root.join("world.scene"), Document::new());
        std::fs::write(&path, serde_json::to_vec(&Entity::default())?)?;
        scene.spawn(
            "instance",
            Entity::instance(scene.path(), "block.prefab".into())?,
        )?;
        let project = EditorProject {
            asset_roots: vec![root.clone()],
            scene_roots: vec![],
            prefab_dirs: vec![],
        };
        // Observe the actual docked panel, including the resize after the first click.
        #[derive(Default, Clone, Copy)]
        struct Targets {
            tile: Option<Vec2>,
            increment: Option<Vec2>,
            save: Option<Vec2>,
        }
        struct Browser(AssetBrowser, std::rc::Rc<std::cell::Cell<Targets>>);
        impl EditorPanel<PanelCx<'_>> for Browser {
            fn dock(&self) -> Dock {
                self.0.dock()
            }
            fn extent(&self) -> f32 {
                self.0.extent()
            }
            fn show(&mut self, cx: &mut PanelCx<'_>, bounds: Bounds) {
                let start = cx.frame.labels.len();
                self.0.show(cx, bounds);
                let labels = &cx.frame.labels[start..];
                let locate = |name: &str| {
                    labels
                        .iter()
                        .find(|(_, text, _)| text.trim() == name)
                        .map(|l| l.0)
                };
                let row = locate("scale Y");
                self.1.set(Targets {
                    tile: labels
                        .iter()
                        .find(|(_, text, _)| text.starts_with("block"))
                        .map(|l| l.0),
                    increment: row.and_then(|row| {
                        labels
                            .iter()
                            .find(|(pos, text, _)| pos.y == row.y && text == "+")
                            .map(|l| l.0)
                    }),
                    save: locate("Save"),
                });
            }
        }
        let targets = std::rc::Rc::new(std::cell::Cell::new(Targets::default()));
        let browser = Browser(AssetBrowser::new(&root, &project)?, targets.clone());
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
        )?;
        let action = host.game().pointer;
        host.try_step()?;
        let tile = targets.get().tile.expect("prefab tile");
        for index in 0..4 {
            let layout = targets.get();
            let point = match index {
                0 | 1 => {
                    assert_eq!(
                        layout.tile,
                        Some(tile),
                        "preview moved the tile during double click"
                    );
                    tile
                }
                2 => layout.increment.expect("scale Y increment"),
                _ => layout.save.expect("Save button"),
            };
            for held in [true, false] {
                let frame = 1 + index * 2 + u64::from(!held);
                host.input().set_cursor_pixels(frame, point);
                host.input().set_frame(
                    frame,
                    ScriptFrame {
                        actions: vec![ScriptAction {
                            action,
                            held,
                            axis: Vec2::ZERO,
                        }],
                        ..Default::default()
                    },
                );
                host.try_step()?;
            }
        }
        assert_eq!(
            host.game()
                .scene
                .read("instance")
                .unwrap()
                .transform
                .scale
                .y,
            1.05
        );
        let saved: Entity = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(saved.transform.scale.y, 1.05);
        drop(host);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn number_commit_and_cancel_release_resource_focus() -> Result<(), Error> {
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let mut browser = AssetBrowser::new(project.scene_roots[0].parent().unwrap(), &project)?;
        browser.capture_preview("material")?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 900],
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
        )?;
        let action = host.game().pointer;
        host.step(1);
        for (start, finish) in [(1, Escape), (4, Enter)] {
            for (frame, held) in [(start, true), (start + 1, false)] {
                host.input()
                    .set_cursor_pixels(frame, Vec2::new(1312., 148.));
                host.input().set_frame(
                    frame,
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
            host.step(2);
            assert!(host.game().editor.editing_text());
            host.key(&KeyStroke::text(Digit0, "0.321", true));
            host.key(&KeyStroke::text(finish, "", true));
            host.step(1);
            assert!(!host.game().editor.editing_text());
        }
        host.key(&KeyStroke::text(Tab, "", true));
        host.step(1);
        assert!(host.game().editor.editing_text());
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        host.key(&KeyStroke::text(Tab, "", true));
        host.step(1);
        assert!(host.game().editor.tree_keys());
        assert!(!host.game().editor.inspector_navigation());
        Ok(())
    }
    #[test]
    fn resource_preview_keeps_scene_and_releases_browser_keys() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let mut browser = AssetBrowser::new(project.scene_roots[0].parent().unwrap(), &project)?;
        browser.capture_preview("material")?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let size = [1920, 1080];
        let mut host = Headless::new(
            HeadlessConfig {
                size,
                ..Default::default()
            },
            |cx| {
                let mut desktop =
                    Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)])?;
                desktop.capture_scale = Some(2.);
                Ok(desktop)
            },
        )?;
        host.step(2);
        let area = host.game().editor.viewport_bounds(size);
        assert!(area.height >= 300., "{area:?}");
        // Focus the tree, then traverse backwards to the grid with the preview open.
        use amper_client::headless::{ScriptAction, ScriptFrame};
        let action = host.game().pointer;
        for (frame, held) in [(2, true), (3, false)] {
            host.input().set_cursor_pixels(frame, Vec2::new(145., 151.));
            host.input().set_frame(
                frame,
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
        host.step(2);
        assert!(host.game().editor.tree_keys());
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        host.key(&KeyStroke::text(Tab, "", true));
        host.step(1);
        host.key(&KeyStroke::text(ShiftLeft, "", false));
        assert!(host.game().editor.editing_text());
        host.key(&KeyStroke::text(Escape, "", true));
        host.step(2);
        assert!(!host.game().editor.editing_text());
        assert!(host.game().editor.viewport_bounds(size).height > area.height);
        Ok(())
    }

    #[test]
    fn inspector_keys_edit_and_cancel_at_double_scale() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let mut host = Headless::new(
            HeadlessConfig {
                size: [2880, 1800],
                ..Default::default()
            },
            |cx| {
                let mut desktop = Desktop::new(cx, project, Box::new(scene), vec![])?;
                desktop.capture_scale = Some(2.);
                desktop.editor.select_many(["stage/block".into()]);
                Ok(desktop)
            },
        )?;
        host.step(2);
        let position = |host: &mut Headless<Desktop>| {
            host.game()
                .scene
                .read("stage/block")
                .unwrap()
                .transform
                .translation
        };
        let before = position(&mut host);
        let press = |host: &mut Headless<Desktop>, code, text: &str| {
            host.key(&KeyStroke::text(code, text, true));
            host.step(1);
            host.key(&KeyStroke::text(code, "", false));
        };
        for _ in 0..3 {
            press(&mut host, Tab, "");
        }
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        press(&mut host, Tab, "");
        host.key(&KeyStroke::text(ShiftLeft, "", false));
        press(&mut host, Enter, "");
        assert!(host.game().editor.editing_text());
        press(&mut host, Digit9, "9");
        press(&mut host, Escape, "");
        assert_eq!(position(&mut host), before);
        assert!(!host.game().editor.editing_text());
        Ok(())
    }

    #[test]
    fn desktop_session() -> Result<(), Error> {
        let project = EditorProject::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json"),
        )?;
        assert!(project.scene(Path::new("../project.json")).is_err());
        let scene = JsonScene::load_checked(project.scene(Path::new("studio.json"))?)?;
        let browser = AssetBrowser::new(project.scene_roots[0].parent().unwrap(), &project)?;
        let capture = std::env::var_os("AMPER_EDITOR_SCREENSHOT");
        let mut host = Headless::new(
            HeadlessConfig {
                size: [1440, 840],
                gpu: if capture.is_some() {
                    Gpu::Any
                } else {
                    Gpu::None
                },
                ..Default::default()
            },
            |cx| Desktop::new(cx, project, Box::new(scene), vec![Box::new(browser)]),
        )?;
        host.step(3);
        if let Some(path) = capture {
            host.try_screenshot()?.save_png(Path::new(&path))?;
        }
        for (key, text, pressed) in [
            (F2, "", true),
            (ControlLeft, "", true),
            (KeyA, "a", true),
            (ControlLeft, "", false),
            (KeyI, "inside/platform", true),
            (Enter, "", true),
        ] {
            host.key(&KeyStroke::text(key, text, pressed));
            host.step(1);
        }
        assert!(host.game().scene.read("inside/platform/block").is_some());
        host.key(&KeyStroke::text(KeyZ, "", true));
        host.step(1);
        assert!(host.game().scene.read("stage/block").is_some());
        assert_eq!(host.game().editor.selected.as_deref(), Some("stage"));
        host.key(&KeyStroke::text(KeyY, "", true));
        host.step(1);
        assert_eq!(
            host.game().editor.selected.as_deref(),
            Some("inside/platform")
        );

        use amper_client::headless::{ScriptAction, ScriptFrame};
        use std::{cell::Cell, rc::Rc};
        struct Probe(Rc<Cell<u8>>);
        impl EditorPanel<PanelCx<'_>> for Probe {
            fn dock(&self) -> Dock {
                Dock::Left
            }
            fn extent(&self) -> f32 {
                100.
            }
            fn show(&mut self, cx: &mut PanelCx<'_>, _: Bounds) {
                assert!(cx.editor.project.is_some());
                if cx.pressed {
                    *cx.focused = true;
                    self.0.set(1);
                }
                if cx.held && !cx.pressed && cx.cursor.is_some_and(|p| p.x > 400.) {
                    self.0.set(self.0.get() | 2);
                }
                if cx.released {
                    self.0.set(self.0.get() | 4);
                }
                if cx
                    .keys
                    .iter()
                    .any(|key| key.physical == PhysicalKey::Code(Delete))
                {
                    self.0.set(self.0.get() | 8);
                }
            }
        }
        let flags = Rc::new(Cell::new(0));
        host.game()
            .editor
            .panels
            .push(Box::new(Probe(flags.clone())));
        let action = host.game().pointer;
        for (frame, x, held) in [(11, 319., true), (12, 520., true), (13, 520., false)] {
            host.input().set_cursor_pixels(frame, Vec2::new(x, 100.));
            host.input().set_frame(
                frame,
                ScriptFrame {
                    actions: vec![ScriptAction {
                        action,
                        held,
                        axis: Vec2::ZERO,
                    }],
                    ..Default::default()
                },
            );
            host.step(1);
        }
        host.key(&KeyStroke::text(Delete, "", true));
        host.step(1);
        assert_eq!(flags.get(), 15);
        assert!(host.game().scene.read("inside/platform").is_some());
        // The browser owns the bottom 156 pixels. Exercise the actual focus
        // and capture path, including releasing over another dock.
        for (frame, x, y, held) in [
            (15, 480., 700., true),
            (16, 480., 700., false),
            (20, 514., 770., true),
            (21, 1210., 300., false),
            (22, 514., 770., true),
            (23, 650., 400., true),
            (24, 650., 400., false),
            (26, 514., 770., true),
            (27, 650., 400., true),
            (28, 650., 400., false),
        ] {
            host.input().set_cursor_pixels(frame, Vec2::new(x, y));
            host.input().set_frame(
                frame,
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
        let count = host.game().scene.ids().len();
        host.step(2);
        assert!(host.game().editor.editing_text());
        host.key(&KeyStroke::text(KeyS, "studio", true));
        host.step(1);
        host.key(&KeyStroke::text(Enter, "", true));
        host.step(1);
        assert_eq!(host.game().scene.ids().len(), count + 1);
        host.key(&KeyStroke::text(KeyZ, "", true));
        host.step(3);
        assert_eq!(host.game().scene.ids().len(), count);
        host.step(3);
        assert_eq!(host.game().scene.ids().len(), count + 1);
        host.key(&KeyStroke::text(KeyZ, "", true));
        host.step(2);
        host.key(&KeyStroke::text(Escape, "", true));
        host.step(2);
        assert_eq!(host.game().scene.ids().len(), count);
        Ok(())
    }

    #[test]
    fn orbit_preserves_target_and_look_preserves_eye() {
        let mut camera = Camera {
            target: Vec3::ZERO,
            distance: 4.,
            yaw: 0.,
            pitch: 0.,
            keys: [ArrowRight].into(),
        };
        camera.advance(0.1);
        assert_eq!(camera.target, Vec3::ZERO);
        let eye = camera.offset();
        assert!(eye.x.abs() > 0.1);
        camera.keys.insert(ShiftLeft);
        camera.advance(0.1);
        assert!((camera.target + camera.offset()).abs_diff_eq(eye, 1e-5));
        camera.keys = [KeyI].into();
        camera.advance(0.2);
        assert!(((camera.target + camera.offset()).distance(eye) - 1.).abs() < 1e-5);
    }
}
impl Camera {
    fn fit_corners(&mut self, lo: Vec3, hi: Vec3, corners: Vec<Vec3>, area: Bounds, ortho: bool) {
        self.target = (lo + hi) * 0.5;
        let aspect = area.width.max(1.) / area.height.max(1.);
        let inverse = self.orientation().inverse();

        self.distance = corners
            .into_iter()
            .map(|corner| {
                let p = inverse * (corner - self.target);
                let required = (p.x.abs() / aspect).max(p.y.abs()) * 1.14 / 0.4_f32.tan();
                if ortho {
                    required.max(p.z + 0.03)
                } else {
                    required + p.z
                }
            })
            .fold(0.15, f32::max);
    }
}

#[test]
fn framed_corners_clear_the_docks() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    let mut editor = Editor::default();
    editor
        .panels
        .push(Box::new(Controls(Default::default(), Default::default())));
    for (id, x) in [("a", -6.), ("b", 4.)] {
        let mut e = amper_edit::Entity::default();
        e.transform.translation.x = x;
        e.transform.rotation = Quat::from_rotation_z(0.4);
        e.transform.scale = Vec3::new(2., 3., 1.);
        scene.spawn(id, e).unwrap();
    }
    editor.select_many(scene.ids());
    let mut camera = Camera {
        target: Vec3::ZERO,
        distance: 1.,
        yaw: 0.5,
        pitch: 0.3,
        keys: Default::default(),
    };
    let size = Vec2::new(1200., 700.);

    let area = editor.viewport_bounds(size.as_uvec2().to_array());
    let mut corners = Vec::new();
    for e in scene.entities.values() {
        for i in 0..8 {
            let corner = Vec3::new(
                (i & 1) as f32 - 0.5,
                ((i >> 1) & 1) as f32,
                ((i >> 2) & 1) as f32 - 0.5,
            );
            corners.push(e.transform.affine().transform_point3(corner));
        }
    }
    let lo = corners.iter().copied().reduce(Vec3::min).unwrap();
    let hi = corners.iter().copied().reduce(Vec3::max).unwrap();
    camera.fit_corners(lo, hi, corners.clone(), area, false);
    for corner in corners {
        let p = camera.orientation().inverse() * (corner - camera.target - camera.offset());
        let pixel = Vec2::new(area.x + area.width * 0.5, area.y + area.height * 0.5)
            + p.truncate() * Vec2::new(1., -1.) * area.height / (-2. * p.z * 0.4f32.tan());
        assert!((area.x..area.x + area.width).contains(&pixel.x));
        assert!((area.y..area.y + area.height).contains(&pixel.y));
    }
}

#[test]
fn gi_volume_fields_round_trip() {
    use amper_edit::{Component, Value};
    let mut fields = gi_volume();
    let Value::Choice { selected, variants } = &mut fields.get_mut("debug").unwrap().value else {
        panic!("expected GI debug choice")
    };
    assert_eq!(selected, "Off");
    assert_eq!(variants, &["Off", "Irradiance", "Probes"]);
    *selected = "Probes".into();
    let bytes = serde_json::to_vec(&fields).unwrap();
    let restored: Component = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored["half_size"].value, Value::Vec3([8.; 3]));
    assert_eq!(restored["update_budget"].value, Value::Number(1.));
    assert_eq!(restored["debug"].value, fields["debug"].value);
    assert_eq!(serde_json::to_vec(&restored).unwrap(), bytes);
}

fn initial_target(scene: &dyn SceneAdapter, selected: Option<&str>) -> Vec3 {
    selected
        .and_then(|id| scene.world_entity(id))
        .map_or(Vec3::ZERO, |e| e.transform.translation)
}

#[test]
fn round6_camera_targets_world_origin() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    scene
        .entities
        .entry("root".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    scene
        .entities
        .entry("root/selected".into())
        .or_default()
        .local = true;
    assert_eq!(initial_target(&scene, Some("root/selected")), Vec3::X * 10.);
}
