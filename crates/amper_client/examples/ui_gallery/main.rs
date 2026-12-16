//! Responsive UI sampler. Use --capture DIR to render both size classes.
use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    glam::Vec2,
    headless::{Gpu, Headless, HeadlessConfig},
    ui::{
        Draw2d, Kind, LayerName, MenuActions, Model, NodeView, Quad, ScreenId, SlotId, Ui, UiScale,
        Widget,
    },
};
use serde_json::json;
use std::path::Path;
struct Wave;
// Presentation only. These calculations never enter simulation state.
#[allow(clippy::disallowed_methods)]
impl Widget for Wave {
    fn measure(&self, _: &NodeView<'_>, available: Vec2) -> Vec2 {
        available.min(Vec2::new(300., 40.))
    }
    fn draw(&self, node: &NodeView<'_>, _: &Model, d: &mut Draw2d<'_>) {
        let count = (node.size.x / 5.) as usize;
        for i in 0..count {
            let t = i as f32;
            let h = node.size.y * (0.10 + 0.9 * ((t * 0.22).sin() * (t * 1.76).cos()).abs());
            d.quads.push(Quad {
                at: Vec2::new(t * 5., (node.size.y - h) * 0.5),
                size: Vec2::new(3., h),
                color: if i < count * 62 / 100 {
                    [0.36, 0.95, 0.76]
                } else {
                    [0.39, 0.38, 0.65]
                },
            });
        }
    }
}

// Layered ridgelines and a setting sun, tinted differently for each record.
#[allow(clippy::disallowed_methods)]
fn art(phase: f32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(256 * 256 * 4);
    for y in 0..256 {
        for x in 0..256 {
            let u = x as f32 / 256.;
            let v = y as f32 / 256.;
            let mut c = [92. + 220. * v, 62. + 100. * v, 164. - 80. * v];
            if (u - 0.61).hypot(v - 0.39) < 0.217 {
                c = [255., 226. - 90. * v, 154.];
            }
            for i in 0..5 {
                let f = i as f32;
                let ridge = 0.43
                    + 0.111 * f
                    + 0.12 * (u * 5. + phase + f * 1.4).sin()
                    + 0.025 * (u * 23. + f).cos()
                    + 0.006 * (u * 86.).sin();
                if v > ridge {
                    c = [157. - 34. * f, 76. - 12. * f, 140. - 22. * f];
                }
            }
            c.rotate_left(phase as usize % 3);
            let r = ((u - 0.5).abs() - 0.435)
                .max(0.)
                .hypot(((v - 0.5).abs() - 0.435).max(0.));
            rgba.extend(c.map(|n| n as u8));
            rgba.push(if r > 0.065 { 0 } else { 255 });
        }
    }
    rgba
}

fn load(ui: &mut Ui, kit: bool) -> Result<(ScreenId, SlotId), Error> {
    ui.set_scale_policy(UiScale::Auto);
    ui.load_font(&DataPath::from_bytes(
        "Inter.ttf",
        &include_bytes!("../assets/Inter-Regular.ttf")[..],
        0,
    ))?;
    ui.register_widget("wave", Box::new(Wave));
    for (i, name) in ["art", "sage", "iris", "sun"].into_iter().enumerate() {
        ui.register_image(name, [256, 256], &art(i as f32))?;
    }
    let mut mark = [0; 32 * 32 * 4];
    for (i, h) in [8, 20, 30, 16, 10].into_iter().enumerate() {
        for y in (32 - h) / 2..(32 + h) / 2 {
            let a = (32 * y + 6 * i + 2) * 4;
            for px in mark[a..a + 16].as_chunks_mut::<4>().0 {
                px.copy_from_slice(&[108, 247, 201, 255]);
            }
        }
    }
    ui.register_image("mark", [32, 32], &mark)?;
    ui.register_image("frame", [16, 16], &[255; 16 * 16 * 4])?;
    let m = ui.model();
    let level = m.declare("level", Kind::Float);
    m.set_f32(level, 0.62);
    m.declare("mode", Kind::Int);
    for name in ["echo", "verb", "bass", "delay", "air"] {
        let s = m.declare(name, Kind::Bool);
        m.set_bool(s, name == "verb");
    }
    let name = m.declare("name", Kind::Text);
    m.set_text(name, "Evening mix");
    let tracks = m.declare("tracks", Kind::List);
    let songs = [
        ("Slow Motion", "04:08", "sage"),
        ("Coastline", "03:36", "iris"),
        ("Paper Planes", "02:54", "sun"),
        ("Halogen", "05:00", "art"),
        ("First Light", "04:20", "sage"),
    ];
    m.set_len(tracks, songs.len());
    for (i, (title, time, art)) in songs.into_iter().enumerate() {
        let mut row = m.item(tracks, i);
        row.set_key(i as u64 + 1);
        for (key, value) in [("track", title), ("time", time), ("cover", art)] {
            let s = row.declare(key, Kind::Text);
            row.set_text(s, value);
        }
    }
    let meters = m.declare("meters", Kind::List);
    m.set_len(meters, 2);
    for i in 0..2 {
        let mut item = m.item(meters, i);
        let value = item.declare("value", Kind::Float);
        item.set_f32(value, 1. - i as f32 * 0.13);
    }
    let assets = ui.screen_assets();
    assets.load_theme(&DataPath::from_bytes(
        "theme.json",
        &include_bytes!("theme.json")[..],
        0,
    ))?;
    assets.load_fragment(
        "chip",
        &DataPath::from_bytes("chip.json", &include_bytes!("chip.json")[..], 0),
    )?;
    let mut doc: serde_json::Value = serde_json::from_str(include_str!("gallery.json"))?;
    if kit {
        let cards = &mut doc["root"]["box"]["children"][0]["box"]["children"];
        cards[3]["button"]["style"]["states"] = json!({"focused":{"background":[61,85,121]}});
        cards[4]["box"]["enter"] = json!({"scale":0.96,"duration":0.4,"easing":"ease_in_out"});
        cards[5]["box"]["children"][2]["list"]["momentum"] = json!(true);
        cards[5]["box"]["children"][2]["list"]["scrollbar"] = json!(true);
        let queue = &mut cards[5]["box"]["children"];
        queue[2]["list"]["panel"] = json!(0);
        queue[2]["list"]["style"]["colour"] = json!([90, 110, 141]);
        queue[2]["list"]["item"]["box"]["children"][2]["text"]["style"]["size"] = json!([64, 18]);
        queue[0] = json!({"box":{"style":{"anchor":"top_left","left":16,"top":12,"flex":"row","gap":4},"children":[
        {"button":{"label":"Queue","tab":0,"style":{"extends":"$control","size":[68,36]}}},
        {"button":{"label":"Grid","tab":1,"style":{"extends":"$control","size":[60,36]}}}
        ]}});
        queue.as_array_mut().unwrap().push(json!({"box":{"panel":1,
 "style":{"anchor":"top_left","left":20,"top":64,"size":["90%",156],"wrap_grid":true,"gap":8},
 "children":[{"for":{"count":8,"nodes":[{"image":{"image":"art","style":{"size":[68,68]}}}]}}]}}));
        let effects = &mut cards[6]["box"]["children"][5]["scroll"];
        effects["enter"] = json!({"stagger":0.05,"duration":0.2,"fade":true});
    }
    let id = ui.load_screen(&DataPath::from_bytes(
        "gallery.json",
        serde_json::to_vec(&doc)?,
        0,
    ))?;
    ui.push(id);
    Ok((id, tracks))
}
struct Gallery {
    menu: MenuActions,
    id: ScreenId,
    tracks: SlotId,
    restart: u8,
    dialog: Option<ScreenId>,
}
impl Gallery {
    fn new(cx: &mut InitCx<'_>, kit: bool) -> Result<Self, Error> {
        cx.input.load_actions(&DataPath::from_bytes(
            "menu.json",
            &br#"{"contexts":{"menu":{"actions":{
 "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]},
 "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
 "ui_tab_next":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Tab"}]}
 }}}}"#[..],
            0,
        ))?;
        let (id, tracks) = load(cx.ui, kit)?;
        Ok(Self {
            menu: MenuActions::new(cx.input),
            id,
            tracks,
            restart: 0,
            dialog: if kit {
                Some(cx.ui.load_screen(&DataPath::new(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("../amper_ui/src/dialog.json"),
                ))?)
            } else {
                None
            },
        })
    }
}
impl Game for Gallery {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if self.restart > 0 {
            self.restart -= 1;
            if self.restart == 0 {
                if self.dialog.is_none() {
                    if let Some(stage) = cx.ui.node(self.id, "stage") {
                        cx.ui
                            .tween(stage, Default::default(), 0.3, amper_ui::Easing::EaseOut);
                    }
                } else {
                    cx.ui.push(self.id);
                }
            }
            return;
        }
        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
        for i in 0..cx.ui.actions().len() {
            match cx.ui.action_name(cx.ui.actions()[i].name) {
                Some("shuffle") if self.dialog.is_some() => cx.ui.push(self.dialog.unwrap()),
                Some("cancel") => cx.ui.pop(LayerName::Modal),
                Some("shuffle" | "apply") => {
                    if self.dialog.is_some() {
                        cx.ui.pop(LayerName::Modal);
                    }
                    cx.ui.model().swap_items(self.tracks, 0, 2);
                }
                Some("replay") => {
                    if self.dialog.is_none() {
                        if let Some(stage) = cx.ui.node(self.id, "stage") {
                            cx.ui.tween(
                                stage,
                                amper_ui::Motion {
                                    opacity: 0.1,
                                    scale: 0.95,
                                    offset: Vec2::Y * 30.,
                                    ..Default::default()
                                },
                                0.2,
                                amper_ui::Easing::EaseInOut,
                            );
                        }
                    } else {
                        cx.ui.pop(LayerName::Menu);
                    }
                    self.restart = 14;
                }
                _ => {}
            }
        }
    }
}
fn main() -> Result<(), Error> {
    let args: Vec<_> = std::env::args().collect();
    let kit = args.iter().any(|s| s == "--kit");
    let config = AppConfig {
        title: "Resonance / UI Gallery",
        settings_key: "amper-gallery",
        ..Default::default()
    };
    if let Some(dir) = args
        .windows(2)
        .find(|a| a[0] == "--capture")
        .map(|a| Path::new(&a[1]))
    {
        std::fs::create_dir_all(dir)?;
        for [w, h] in [[1280, 720], [390, 844]] {
            let mut client = Headless::new(
                HeadlessConfig {
                    app: config.clone(),
                    gpu: Gpu::Any,
                    size: [w, h],
                    ..Default::default()
                },
                |cx| Gallery::new(cx, kit),
            )?;
            client.step(40);
            client
                .try_screenshot()?
                .save_png(dir.join(format!("gallery-{w}x{h}.png")))?;
        }
        return Ok(());
    }
    app::run(config, move |cx| Gallery::new(cx, kit));
    Ok(())
}

#[test]
fn gallery_classes() {
    let mut ui = Ui::default();
    let (id, _) = load(&mut ui, false).unwrap();
    for (size, class) in [([1280, 720], "wide"), ([390, 844], "compact")] {
        ui.compose(size, Default::default());
        assert_eq!(ui.size_class(id), Some(class));
        for name in ["stage", "mixer", "queue", "player"] {
            let rect = ui.node_rect(ui.node(id, name).unwrap()).unwrap();
            assert!(
                rect.min.min_element() >= 0.
                    && rect
                        .max()
                        .cmple(Vec2::new(size[0] as f32, size[1] as f32))
                        .all(),
                "{name}"
            );
        }
    }
}

#[test]
fn gallery_setup_leaves_other_ui_instances_at_reference_scale() {
    let mut plain = Ui::default();
    plain.set_viewport([1280, 720]);
    let before = plain.layout_scale();
    let mut gallery = Ui::default();
    load(&mut gallery, false).unwrap();
    gallery.set_viewport([1280, 720]);
    assert_eq!(plain.layout_scale(), before);
    assert_eq!(before, 0.5);
    assert_eq!(gallery.layout_scale(), 1.);
}
