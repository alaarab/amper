//! Run with --features dev. F3 toggles live editing.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    editor::{Editor, pick_mesh},
    glam::{Affine3A, Vec3, camera::rh},
    input::ActionId,
    render::{Lighting, Look, ModelId, primitives},
    ui::KeyStroke,
};
use amper_edit::{Edit, Entity, JsonScene, SceneAdapter, Value, viewport::PickMesh};
use std::path::PathBuf;

#[derive(Edit)]
enum Shape {
    Block,
    Orb,
}
#[derive(Edit)]
struct Finish {
    shape: Shape,
    #[edit(range(0, 1))]
    warmth: f32,
}
fn piece(shape: Shape, warmth: f32) -> Entity {
    let mut e = Entity::default();
    e.components
        .insert("Finish".into(), Finish { shape, warmth }.fields());
    e.transform.scale = Vec3::splat(1.5);
    e
}
fn shape(e: &Entity) -> usize {
    if e.components.is_empty() {
        return 0;
    }
    usize::from(
        matches!(&e.components["Finish"]["shape"].value,Value::Choice{selected,..} if selected=="Orb"),
    )
}
fn validate(scene: JsonScene) -> Result<JsonScene, Error> {
    for e in scene.entities.values() {
        if e.components.is_empty() {
            continue;
        }
        let f = e.components.get("Finish").ok_or("missing Finish")?;
        let schema = Finish {
            shape: Shape::Block,
            warmth: 0.,
        }
        .fields();
        let Some(shape) = f.get("shape") else {
            return Err("missing shape".into());
        };
        let Some(warmth) = f.get("warmth") else {
            return Err("missing warmth".into());
        };
        if shape.kind != schema["shape"].kind
            || shape.range.is_some()
            || !matches!((&shape.value,&schema["shape"].value),(Value::Choice{variants,..},Value::Choice{variants:expected,..}) if variants==expected)
            || warmth.kind != schema["warmth"].kind
            || warmth.range != schema["warmth"].range
            || !matches!(warmth.value, Value::Number(_))
        {
            return Err("invalid Finish".into());
        }
    }
    Ok(scene)
}
struct Example {
    scene: JsonScene,
    editor: Editor,
    pointer: ActionId,
    meshes: [PickMesh; 2],
    target: Vec3,
    distance: f32,
}
impl Example {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, Error> {
        Self::with_art(cx, None)
    }
    fn with_art(cx: &mut InitCx<'_>, art: Option<&std::path::Path>) -> Result<Self, Error> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../amper_client/examples/assets/editable.json");
        let scene = validate(JsonScene::load(path)?)?;
        cx.ui.load_font(&DataPath::from_bytes(
            "Inter-Regular.ttf",
            include_bytes!("assets/Inter-Regular.ttf").as_slice(),
            0,
        ))?;
        cx.input.load_actions(&DataPath::from_bytes("actions.json",br#"{"contexts":{"menu":{"actions":{"pick":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}}}}}"#.as_slice(),0))?;
        let pointer = cx.input.action("pick");
        let mut editor = Editor::default();
        use amper_edit::Edit;
        #[derive(Edit)]
        struct Light {
            power: f32,
        }
        #[derive(Edit)]
        struct Appearance {
            #[edit(asset("glb", "png"))]
            asset: String,
            /// Number of copies to display. Drag the label to adjust.
            copies: i64,
            light: Light,
            /// Local offset in world units.
            offset: Vec3,
            #[edit(color)]
            tint: [f32; 4],
        }
        editor.register_component("Light", Light { power: 1. }.fields());
        editor.register_component(
            "Appearance",
            Appearance {
                asset: "models/block.glb".into(),
                copies: 3,
                light: Light { power: 0.8 },
                offset: Vec3::new(0.5, 1., 0.),
                tint: [0.96, 0.48, 0.16, 1.],
            }
            .fields(),
        );
        editor.active = true;
        editor.accept = Some(|e| {
            !e.components.is_empty()
                && validate(JsonScene::new(
                    Default::default(),
                    [("copy".into(), e.clone())].into(),
                ))
                .is_ok()
        });
        editor.selected = scene.ids().first().cloned();
        for (name, e) in [
            ("block", piece(Shape::Block, 0.9)),
            ("orb", piece(Shape::Orb, 0.1)),
        ] {
            let out = art
                .unwrap_or_else(|| scene.path().parent().unwrap())
                .join(name);
            editor.add_asset(cx.ui, name.into(), e, &out);
        }
        cx.render.set_clear_color([0.04, 0.07, 0.12, 1.]);
        cx.render.set_lighting(&Lighting {
            sun_direction: Vec3::new(0.4, -1., -0.45).normalize(),
            sun_color: [1., 0.97, 0.92],
            sun_intensity: 0.95,
            ambient: [0.3, 0.33, 0.38],
        });
        let models = [primitives::cuboid(), primitives::sphere(48, 24)];
        let meshes = models.each_ref().map(pick_mesh);
        for (i, model) in models.into_iter().enumerate() {
            for selected in [false, true] {
                let id = ModelId(1 + i as u32 * 2 + u32::from(selected));
                cx.render.register_model(id, model.clone());
                let mat = primitives::lit_material([1.; 3]);
                cx.render.set_material_module(
                    id,
                    if selected {
                        mat.with_screen_outline(3., [1., 0.68, 0.12])
                    } else {
                        mat
                    },
                );
            }
        }
        cx.render.register_model(ModelId(5), primitives::plane());
        cx.render
            .set_material_module(ModelId(5), primitives::lit_material([1.; 3]));
        Ok(Self {
            scene,
            editor,
            pointer,
            meshes,
            target: Vec3::new(1.4, 0.6, 0.),
            distance: 1.,
        })
    }
}
impl Game for Example {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn dev_capture(&self) -> bool {
        self.editor.active
    }
    fn dev_key(&mut self, key: &KeyStroke) -> bool {
        self.editor.key(key)
    }
    #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
    fn reload_data(&mut self, path: &std::path::Path, bytes: &[u8]) -> Result<(), Error> {
        self.scene = validate(JsonScene::parse(path.into(), bytes)?)?;
        self.editor.reloaded();
        Ok(())
    }
    fn present(&mut self, cx: &mut PresentCx<'_>) {
        if let Some(t) = self.editor.frame_request.take() {
            self.target = t.translation;
            self.distance = amper_core::det::max(t.scale.abs().max_element() * 0.4, 0.1);
        }
        let view = rh::view::look_at_mat4(
            self.target + Vec3::new(2.6, 3.4, 8.) * self.distance,
            self.target,
            Vec3::Y,
        );
        let proj =
            rh::proj::directx::perspective(0.8, cx.size[0] as f32 / cx.size[1] as f32, 0.1, 100.);
        cx.camera.set_matrices(view, proj);
        self.editor
            .present(cx, &mut self.scene, proj * view, self.pointer, |e| {
                &self.meshes[shape(e)]
            });
        for (id, e) in &self.scene.entities {
            if !self.editor.visible(id) {
                continue;
            }
            let model = ModelId(1 + 2 * shape(e) as u32 + u32::from(self.editor.selected(id)));
            let w = if e.components.is_empty() {
                0.5
            } else if let Value::Number(w) = e.components["Finish"]["warmth"].value {
                w
            } else {
                continue;
            };
            let color = Vec3::new(0.04, 0.65, 0.8).lerp(Vec3::new(1., 0.24, 0.06), w as f32);
            cx.scene.mesh(
                model,
                placement(&self.scene, id, e),
                &Look {
                    color: color.into(),
                    ..Default::default()
                },
            );
        }
        for i in -10..10 {
            for j in -10..10 {
                let shade = if (i + j) % 2 == 0 { 0.16 } else { 0.19 };
                cx.scene.mesh(
                    ModelId(5),
                    Affine3A::from_translation(Vec3::new(i as f32, -0.04, j as f32)),
                    &Look {
                        color: [shade, shade + 0.04, shade + 0.1],
                        ..Default::default()
                    },
                );
            }
        }
    }
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        self.editor.ui(cx.ui)
    }
}
fn main() -> Result<(), Error> {
    let app = AppConfig {
        title: "Scene editor",
        settings_key: "amper-edit",
        ..Default::default()
    };
    #[cfg(not(target_arch = "wasm32"))]
    if std::env::args().nth(1).as_deref() == Some("capture-cold") {
        use amper_client::headless::{Gpu, Headless, HeadlessConfig};
        #[derive(serde::Deserialize)]
        struct Request {
            size: [u32; 2],
            frames: u32,
            png: PathBuf,
            art: Option<PathBuf>,
            preview: Option<String>,
        }
        let req: Request =
            serde_json::from_str(&std::env::args().nth(2).ok_or("missing request")?)?;
        let mut client = Headless::new(
            HeadlessConfig {
                app,
                size: req.size,
                gpu: Gpu::Any,
                ..Default::default()
            },
            |cx| Example::with_art(cx, req.art.as_deref()),
        )?;
        if let Some(name) = req.preview {
            let game = client.game();
            let (_, entity) = game
                .editor
                .palette
                .iter()
                .find(|(key, _)| key == &name)
                .ok_or("unknown preview asset")?;
            game.scene.entities = [(name, entity.clone())].into();
            game.editor.active = false;
            game.target = Vec3::Y * 0.6;
            game.distance = 0.41;
        }
        for _ in 0..req.frames {
            client.step(1);
        }
        client.try_screenshot()?.save_png(&req.png)?;
        return Ok(());
    }
    app::run(app, |cx| {
        let example = Example::new(cx)?;
        #[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
        {
            cx.assets
                .watch_assets(example.scene.path().parent().unwrap())?;
            cx.assets.watch_data(example.scene.path())?;
        }
        Ok(example)
    });
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_pick_drag_and_shortcuts() -> Result<(), Error> {
    use amper_client::{
        glam::Vec2,
        headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame},
    };
    use winit::keyboard::KeyCode;
    let size = [1280, 720];
    let window = Vec2::new(size[0] as f32, size[1] as f32);
    let tile = Editor::first_palette_tile(window);
    let palette = tile.min + tile.size * 0.5;
    let ground = window * Vec2::new(0.5, 0.75);
    let mut h = Headless::new(
        HeadlessConfig {
            size,
            ..Default::default()
        },
        Example::new,
    )?;
    let action = h.game().pointer;
    h.game().scene.entities = [("block".into(), piece(Shape::Block, 0.5))].into();
    h.game().editor.selected = None;
    for (index, (x, y, held)) in [
        (530., 350., true),
        (530., 350., false),
        (618., 408., true),
        (644., 412., true),
        (670., 416., true),
        (670., 416., false),
    ]
    .into_iter()
    .enumerate()
    {
        h.input().set_cursor_pixels(index as u64, Vec2::new(x, y));
        h.input().set_frame(
            index as u64,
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
    h.step(6);
    assert!(h.game().editor.selected("block"));
    assert_eq!(
        h.game().scene.entities["block"].transform.translation,
        Vec3::X * 0.5
    );
    for code in [KeyCode::ControlLeft, KeyCode::KeyC] {
        h.key(&KeyStroke::text(code, "", true));
    }
    // Activate the first palette row, place on the ground, then undo and redo.
    for (i, (x, y, held)) in [
        (palette.x, palette.y, true),
        (palette.x, palette.y, false),
        (ground.x, ground.y, true),
        (ground.x, ground.y, false),
    ]
    .into_iter()
    .enumerate()
    {
        h.input().set_cursor_pixels(6 + i as u64, Vec2::new(x, y));
        h.input().set_frame(
            6 + i as u64,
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
    h.step(4);
    let copied = h.clipboard().unwrap().to_owned();
    assert!(copied.contains("block"));
    h.key(&KeyStroke::text(KeyCode::ControlLeft, "", false));
    assert_eq!(h.game().scene.entities.len(), 2);
    for (key, count) in [(KeyCode::KeyZ, 1), (KeyCode::KeyY, 2), (KeyCode::KeyZ, 1)] {
        h.key(&KeyStroke::text(key, "", true));
        h.step(1);
        assert_eq!(h.game().scene.entities.len(), count);
        assert!(h.game().editor.selected.is_none());
    }
    h.game().editor.selected = Some("block".into());
    for (key, count) in [
        (KeyCode::KeyZ, 1),
        (KeyCode::KeyD, 2),
        (KeyCode::Delete, 1),
        (KeyCode::KeyZ, 2),
        (KeyCode::KeyY, 1),
        (KeyCode::F3, 1),
        (KeyCode::KeyZ, 1),
    ] {
        h.key(&KeyStroke::text(key, "", true));
        h.step(1);
        assert_eq!(h.game().scene.entities.len(), count);
        assert_eq!(
            h.game().scene.entities["block"].transform.translation,
            Vec3::ZERO
        );
    }
    h.set_clipboard(&copied);
    h.game().editor.select_many([]);
    for code in [KeyCode::F3, KeyCode::ControlLeft, KeyCode::KeyV] {
        h.key(&KeyStroke::text(code, "", true));
    }
    h.step(1);
    assert_eq!(h.game().scene.entities.len(), 1);
    h.key(&KeyStroke::text(KeyCode::Enter, "", true));
    h.step(1);
    assert_eq!(h.game().scene.entities.len(), 2);
    assert_eq!(
        h.game().scene.entities["block_2"].transform.translation.x,
        0.5
    );
    Ok(())
}

#[test]
fn rejects_changed_schema() {
    let mut e = piece(Shape::Block, 0.5);
    let f = e.components.get_mut("Finish").unwrap();
    f.get_mut("warmth").unwrap().range = None;
    let scene = |e| JsonScene::new(Default::default(), [("x".into(), e)].into());
    assert!(validate(scene(e)).is_err());
    let mut e = piece(Shape::Block, 0.5);
    if let Value::Choice { variants, .. } = &mut e
        .components
        .get_mut("Finish")
        .unwrap()
        .get_mut("shape")
        .unwrap()
        .value
    {
        variants.push("unsupported".into())
    }
    assert!(validate(scene(e)).is_err());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn editor_captures_held_and_new_game_actions() -> Result<(), Error> {
    use amper_client::headless::Headless;
    use winit::keyboard::KeyCode;
    struct Controls {
        editor: Editor,
        walk: ActionId,
        frames: Vec<(bool, bool)>,
    }
    impl Game for Controls {
        fn dev_capture(&self) -> bool {
            self.editor.active
        }
        fn dev_key(&mut self, key: &KeyStroke) -> bool {
            self.editor.key(key)
        }
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            self.frames.push((
                cx.input.state().held(self.walk),
                cx.input.tick_latch().consume().state().held(self.walk),
            ));
        }
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    let mut h = Headless::new(Default::default(), |cx| {
        cx.input.load_actions(&DataPath::from_bytes("actions.json",br#"{"contexts":{"menu":{"actions":{"walk":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"KeyW"}]}}}}}"#.as_slice(),0))?;
        Ok(Controls {
            editor: Editor::default(),
            walk: cx.input.action("walk"),
            frames: Vec::new(),
        })
    })?;
    for (code, down) in [
        (KeyCode::KeyW, true),
        (KeyCode::F3, true),
        (KeyCode::KeyW, false),
        (KeyCode::KeyW, true),
        (KeyCode::F3, true),
        (KeyCode::KeyW, true),
    ] {
        h.key(&KeyStroke::text(code, "", down));
        h.step(1);
    }
    assert_eq!(
        h.game().frames,
        [
            (true, true),
            (false, false),
            (false, false),
            (false, false),
            (false, false),
            (true, true)
        ]
    );
    Ok(())
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tree_search_frame_group_drag_and_paste() -> Result<(), Error> {
    use amper_client::{
        glam::Vec2,
        headless::{Headless, HeadlessConfig, ScriptAction, ScriptFrame},
    };
    use winit::keyboard::KeyCode::*;
    let mut h = Headless::new(
        HeadlessConfig {
            size: [1280, 720],
            ..Default::default()
        },
        Example::new,
    )?;
    let action = h.game().pointer;
    h.game().scene.entities = [
        ("a".into(), piece(Shape::Block, 0.5)),
        ("b".into(), piece(Shape::Orb, 0.3)),
    ]
    .into();
    let mut frame = 0;
    let mut pointer = |h: &mut Headless<Example>, x, y, held| {
        h.input().set_cursor_pixels(frame, Vec2::new(x, y));
        h.input().set_frame(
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
        h.step(1);
        frame += 1;
    };
    pointer(&mut h, 60., 100., true);
    pointer(&mut h, 60., 100., false);
    h.key(&KeyStroke::text(ShiftLeft, "", true));
    pointer(&mut h, 60., 128., true);
    pointer(&mut h, 60., 128., false);
    h.key(&KeyStroke::text(ShiftLeft, "", false));
    assert_eq!(h.game().editor.selection().count(), 2);
    for cancel in [true, false] {
        pointer(&mut h, 618., 408., true);
        pointer(&mut h, 670., 416., true);
        assert!(
            h.game()
                .scene
                .entities
                .values()
                .all(|e| e.transform.translation.x == 0.5)
        );
        if cancel {
            h.key(&KeyStroke::text(Escape, "", true))
        }
        pointer(&mut h, 670., 416., false);
        assert_eq!(
            h.game().scene.entities["a"].transform.translation.x,
            if cancel { 0. } else { 0.5 }
        );
    }
    for (key, x) in [(KeyZ, 0.), (KeyY, 0.5)] {
        h.key(&KeyStroke::text(key, "", true));
        pointer(&mut h, 60., 60., false);
        assert!(
            h.game()
                .scene
                .entities
                .values()
                .all(|e| e.transform.translation.x == x)
        );
    }
    h.key(&KeyStroke::text(ControlLeft, "", true));
    for (key, count) in [(KeyC, 2), (KeyV, 2), (Enter, 4), (KeyZ, 2)] {
        if key == KeyV {
            h.game().editor.select_many([]);
        }
        h.key(&KeyStroke::text(key, "", true));
        pointer(&mut h, 60., 60., false);
        assert_eq!(h.game().scene.entities.len(), count);
    }
    h.set_clipboard(&serde_json::to_string(
        &[("invalid", Entity::default())]
            .into_iter()
            .collect::<std::collections::BTreeMap<_, _>>(),
    )?);
    h.key(&KeyStroke::text(KeyV, "", true));
    h.key(&KeyStroke::text(ControlLeft, "", false));
    pointer(&mut h, 60., 60., true);
    assert_eq!(h.game().scene.entities.len(), 2);
    h.key(&KeyStroke::text(KeyB, "b", true));
    h.key(&KeyStroke::text(Enter, "", true));
    pointer(&mut h, 60., 60., false);
    pointer(&mut h, 60., 100., true);
    assert_eq!(h.game().editor.selected.as_deref(), Some("b"));
    h.key(&KeyStroke::text(KeyF, "", true));
    pointer(&mut h, 60., 100., false);
    assert_eq!(h.game().editor.frame_request.unwrap().translation.x, 0.5);
    Ok(())
}

fn placement(scene: &JsonScene, id: &str, e: &Entity) -> Affine3A {
    scene.world_transform(id, e).affine()
}
#[test]
fn round6_editable_draws_local_piece_in_world() {
    let mut scene = JsonScene::new(Default::default(), Default::default());
    scene
        .entities
        .entry("group".into())
        .or_default()
        .transform
        .translation
        .x = 10.;
    let mut child = piece(Shape::Block, 0.);
    child.local = true;
    child.transform.translation.x = 2.;
    assert_eq!(placement(&scene, "group/block", &child).translation.x, 12.);
}
