//! What a game's headless UI test reads and presses through the engine's public surface
//! alone: this file names no crate but `amper_client`.
#![cfg(not(target_arch = "wasm32"))]

use amper_client::{
    DataPath,
    app::{Game, InitCx, PresentCx, SimCx, UiCx},
    headless::{Gpu, Headless, HeadlessConfig},
    input::keyboard::{KeyCode, NamedKey},
    ui::{KeyStroke, Kind, Rect, ScreenId, SlotId},
};
use std::sync::Arc;

// Use Metal on macOS, where the Vulkan rasterizer is unavailable.
const TEST_GPU: Gpu = if cfg!(target_os = "macos") {
    Gpu::Any
} else {
    Gpu::Lavapipe
};

const SIZE: [u32; 2] = [2560, 1440];

const SCREEN: &str = r#"{
    "screen": "hud", "layer": "hud",
    "root": {"box": {"style": {"size": ["100%", "100%"]}, "children": [
        {"box": {"id": "left", "visible": "full",
            "style": {"anchor": "top_left", "top": 100, "left": 16, "gap": 10},
            "children": [{"button": {"id": "build", "style": {"size": [300, 200]}}}]}},
        {"box": {"id": "bottom", "visible": "full",
            "style": {"anchor": "bottom_center", "bottom": 14, "size": [800, 200]}}},
        {"box": {"id": "strip", "visible": "compact", "interactive": true,
            "style": {"anchor": "bottom_center", "bottom": 14, "padding": 12, "gap": 4,
                "align": "center"},
            "children": [
                {"text": {"bind": "line", "style": {"font": "Inter", "font_size": 24}}},
                {"text": {"text": "fixed", "style": {"font": "Inter", "font_size": 18}}}
            ]}}
    ]}}
}"#;

/// A HUD that is either its full panels or one compact strip, as the game decides.
struct Hud {
    screen: ScreenId,
    full: SlotId,
    compact: SlotId,
    line: SlotId,
    /// Set by a test: which of the two the game shows.
    want_compact: bool,
    /// Set by a test: call `Ui::layout` between writing the model and reading the rects.
    layout_after_writing: bool,
    /// The rects the last UI pass read: left, build, bottom, strip.
    seen: [Option<Rect>; 4],
}

impl Hud {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, amper_client::Error> {
        let full = cx.ui.model().declare("full", Kind::Bool);
        let compact = cx.ui.model().declare("compact", Kind::Bool);
        cx.ui.load_font(&DataPath::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        let line = cx.ui.model().declare("line", Kind::Text);
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "hud.json",
            Arc::<[u8]>::from(SCREEN.as_bytes()),
            0,
        ))?;
        cx.ui.push(screen);
        Ok(Self {
            screen,
            full,
            compact,
            line,
            want_compact: false,
            layout_after_writing: false,
            seen: [None; 4],
        })
    }
}

impl Game for Hud {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if self.layout_after_writing {
            self.write(cx);
            cx.ui.layout(SIZE);
        }
        let rect = |name| {
            cx.ui
                .node(self.screen, name)
                .and_then(|node| cx.ui.node_rect(node))
        };
        self.seen = ["left", "build", "bottom", "strip"].map(rect);
        self.write(cx);
    }
}

impl Hud {
    fn write(&self, cx: &mut UiCx<'_>) {
        cx.ui.model().set_bool(self.full, !self.want_compact);
        cx.ui.model().set_bool(self.compact, self.want_compact);
        if self.want_compact {
            cx.ui
                .model()
                .set_text(self.line, "Keeps 3 of 3, keepers 2, building");
        }
    }
}

/// One focused text field and the copy a game keeps of it.
struct Seed {
    typed: String,
}

impl Seed {
    fn new(cx: &mut InitCx<'_>) -> Result<Self, amper_client::Error> {
        cx.ui.load_font(&DataPath::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
        ))?;
        cx.ui.model().declare("seed", Kind::Text);
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "seed.json",
            Arc::<[u8]>::from(
                &br#"{"screen": "seed", "layer": "menu", "default_focus": "seed",
                    "root": {"text_input": {"id": "seed", "bind": "seed",
                        "style": {"size": [300, 40], "font": "Inter", "font_size": 20}}}}"#[..],
            ),
            0,
        ))?;
        cx.ui.push(screen);
        Ok(Self {
            typed: String::new(),
        })
    }
}

impl Game for Seed {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let Some((value, _)) = cx.ui.edit_value() {
            value.clone_into(&mut self.typed);
        }
    }
}

#[test]
fn a_scripted_client_presses_a_named_key_with_the_engines_own_key_types() {
    let mut client = Headless::new(HeadlessConfig::default(), Seed::new).unwrap();
    client.step(2);
    client.type_text("42");
    client.step(1);
    assert_eq!(client.game().typed, "42");
    for pressed in [true, false] {
        client.key(&KeyStroke::named(
            KeyCode::Backspace,
            NamedKey::Backspace,
            pressed,
        ));
    }
    client.step(1);
    assert_eq!(client.game().typed, "4");
}

#[test]
fn image_alpha_clips_a_fill_and_its_text_in_the_nodes_rotated_space()
-> Result<(), amper_client::Error> {
    struct Masked;
    impl Game for Masked {
        fn ui(&mut self, _: &mut UiCx<'_>) {}
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
    }

    let mut client = Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [640, 360],
            ..Default::default()
        },
        |cx| {
            cx.ui.set_scale_policy(amper_client::ui::UiScale::Reference);
            cx.ui.set_scale_override(Some(4.0));
            cx.ui.load_font(&DataPath::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ))?;
            let mut diagonal = [255; 32 * 32 * 4];
            for (i, pixel) in diagonal.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel[3] = if i % 32 > i / 32 { 255 } else { 0 };
            }
            cx.ui.register_image("diagonal", [32, 32], &diagonal)?;
            cx.ui.register_image("opaque", [1, 1], &[255; 4])?;
            let hud = cx.ui.load_screen(&DataPath::from_bytes(
                "hud.json",
                br#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
                    {"box":{"style":{"anchor":"top_left","left":40,"top":40,"size":[150,150],
                        "mask":"diagonal","background":[1,0,0]},"children":[
                        {"text":{"text":"III","style":{"anchor":"top_left","left":90,"top":0,
                            "font":"Inter","font_size":40,"colour":[0,1,0]}}},
                        {"text":{"text":"III","style":{"anchor":"top_left","left":10,"top":80,
                            "font":"Inter","font_size":40,"colour":[0,1,0]}}},
                        {"scroll":{"style":{"anchor":"top_left","left":10,"top":55,"size":[20,10]},
                            "children":[{"box":{"style":{"anchor":"top_left","size":[20,20],
                                "mask":"opaque","background":[0,0,1]}}}]}}
                    ]}},
                    {"box":{"id":"turned","style":{"anchor":"top_left","left":240,"top":40,
                        "size":[150,150],"rotate":90,"background":[1,0,0]}}}
                ]}}}"#
                    .as_slice(),
                0,
            ))?;
            let turned = cx.ui.node(hud, "turned").unwrap();
            assert!(cx.ui.set_mask(turned, Some("diagonal")));
            cx.ui.push(hud);
            Ok(Masked)
        },
    )?;
    client.step(2);
    let frame = client.try_screenshot()?;
    let pixel = |x: usize, y: usize| frame.rgba.as_chunks::<4>().0[y * 640 + x];
    let red = |x, y| {
        let [r, g, b, _] = pixel(x, y);
        r > 200 && g < 40 && b < 40
    };
    assert!(red(140, 60));
    assert!(!red(60, 140));
    assert!(red(370, 140));
    assert!(!red(340, 60));
    let blue = |x, y| {
        let [r, g, b, _] = pixel(x, y);
        b > 200 && r < 40 && g < 40
    };
    assert!(blue(60, 100), "the inner mask wins");
    assert!(!blue(60, 110), "the scroll clip still applies");

    let green_ink = |left: usize, top: usize| {
        (top..top + 55)
            .flat_map(|y| (left..left + 55).map(move |x| pixel(x, y)))
            .filter(|&[r, g, b, _]| g > 180 && r < 100 && b < 100)
            .count()
    };
    assert!(green_ink(130, 40) > 50);
    assert_eq!(green_ink(50, 120), 0);
    Ok(())
}

#[test]
fn world_labels_composite_sdf_shadow_outline_and_face() -> Result<(), amper_client::Error> {
    use amper_client::{
        glam::{Mat4, Vec3},
        ui::{LabelEffects, LabelOutline, LabelShadow, StyleId, TextRef},
    };

    struct Labels {
        text: TextRef,
        hud_style: StyleId,
        rust_style: StyleId,
    }
    impl Game for Labels {
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            for (x, style) in [(-0.5, self.hud_style), (0.5, self.rust_style)] {
                cx.ui
                    .world()
                    .label_with(Vec3::new(x, 0.0, 0.5), self.text, style, false);
            }
        }
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.camera.set_view_projection(Mat4::IDENTITY);
        }
    }

    let mut client = Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [640, 360],
            ..Default::default()
        },
        |cx| {
            cx.ui.set_scale_policy(amper_client::ui::UiScale::Reference);
            cx.ui.set_scale_override(Some(4.0));
            cx.ui.load_font(&DataPath::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ))?;
            cx.ui.load_screen(&DataPath::from_bytes(
                "hud.json",
                br#"{"screen":"hud","layer":"hud","root":{"box":{}},"world_labels":{
                    "outlined":{"font":"Inter","font_size":56,
                        "outline":{"width":3,"colour":[1,0,0]},
                        "shadow":{"offset":[18,14],"colour":[0,0,1],"softness":3}}
                }}"#
                .as_slice(),
                0,
            ))?;
            let world = cx.ui.world();
            let hud_style = world.label_style("outlined").unwrap();
            let rust_style = world.register_label_style("builder", "Inter", 56, [1.0; 4]);
            assert!(world.set_label_effects(
                rust_style,
                LabelEffects {
                    outline: Some(LabelOutline {
                        width: 3.0,
                        colour: [1.0, 0.0, 0.0, 1.0]
                    }),
                    shadow: Some(LabelShadow {
                        offset: [18.0, 14.0],
                        colour: [0.0, 0.0, 1.0, 1.0],
                        softness: 0.0,
                    }),
                },
            ));
            Ok(Labels {
                text: world.register_text("label", "H"),
                hud_style,
                rust_style,
            })
        },
    )?;
    client.step(2);
    let frame = client.try_screenshot()?;
    let mut soft_fringe = [0; 2];
    for (label, left) in [120, 440].into_iter().enumerate() {
        let mut white = 0;
        let mut red = 0;
        let mut blue = 0;
        for y in 180..275 {
            for x in left..left + 100 {
                let [r, g, b, _] = frame.rgba.as_chunks::<4>().0[y * 640 + x];
                white += usize::from(r > 220 && g > 220 && b > 220);
                red += usize::from(r > 200 && g < 40 && b < 40);
                blue += usize::from(b > 200 && r < 40 && g < 40);
                soft_fringe[label] += usize::from((80..180).contains(&b) && r < 40 && g < 40);
            }
        }
        assert!(
            white > 100 && red > 100 && blue > 100,
            "{white} face, {red} outline, {blue} shadow"
        );
    }
    assert!(soft_fringe[0] > soft_fringe[1] + 20, "{soft_fringe:?}");
    Ok(())
}

fn hud() -> Headless<Hud> {
    let mut client = Headless::new(
        HeadlessConfig {
            size: SIZE,
            ..HeadlessConfig::default()
        },
        Hud::new,
    )
    .unwrap();
    client.step(2);
    client
}

/// What the last UI pass read, as which of left, build, bottom and strip had a rect.
fn placed(client: &mut Headless<Hud>) -> [bool; 4] {
    client.game().seen.map(|rect| rect.is_some())
}

const FULL: [bool; 4] = [true, true, true, false];
const COMPACT: [bool; 4] = [false, false, false, true];

#[test]
fn the_ui_pass_after_a_visible_slot_flips_reads_the_new_rects() {
    let mut client = hud();
    assert_eq!(placed(&mut client), FULL);
    let full = client.game().seen;

    // The pass that writes the slots reads the layout of the frame before; the frame lays
    // the UI out after it, so the next pass reads the new one.
    client.game().want_compact = true;
    client.step(1);
    assert_eq!(placed(&mut client), FULL);
    client.step(1);
    assert_eq!(placed(&mut client), COMPACT);
    let strip = client.game().seen[3].unwrap();
    assert_eq!(
        strip.max().y,
        SIZE[1] as f32 - 14.0,
        "the strip sits on its anchor"
    );
    client.step(1);
    assert_eq!(
        client.game().seen[3],
        Some(strip),
        "the first layout was final"
    );

    client.game().want_compact = false;
    client.step(2);
    assert_eq!(client.game().seen, full);
}

#[test]
fn a_pass_that_lays_out_after_writing_reads_the_new_rects_at_once() {
    let mut client = hud();
    client.game().layout_after_writing = true;
    client.game().want_compact = true;
    client.step(1);
    assert_eq!(placed(&mut client), COMPACT);
    let strip = client.game().seen[3];
    client.step(1);
    assert_eq!(client.game().seen[3], strip);
}

fn render_style(
    doc: String,
    images: &[(&str, [u32; 2], &[u8])],
) -> Result<amper_client::headless::Image, amper_client::Error> {
    let mut client = style_client(doc, images)?;
    client.step(2);
    client.try_screenshot()
}

#[derive(Default)]
struct StyleScreen {
    pop: bool,
}

impl Game for StyleScreen {
    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if std::mem::take(&mut self.pop) {
            cx.ui.pop(amper_client::ui::LayerName::Hud);
        }
    }
    fn simulate(&mut self, _: &mut SimCx<'_>) {}
    fn present(&mut self, _: &mut PresentCx<'_>) {}
}

fn style_client(
    doc: String,
    images: &[(&str, [u32; 2], &[u8])],
) -> Result<Headless<StyleScreen>, amper_client::Error> {
    Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [640, 360],
            ..Default::default()
        },
        |cx| {
            cx.ui.set_scale_policy(amper_client::ui::UiScale::Reference);
            cx.ui.set_scale_override(Some(4.0));
            cx.ui.load_font(&DataPath::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ))?;
            for &(name, size, pixels) in images {
                cx.ui.register_image(name, size, pixels)?;
            }
            let hud = cx
                .ui
                .load_screen(&DataPath::from_bytes("hud.json", doc.into_bytes(), 0))?;
            cx.ui.push(hud);
            Ok(StyleScreen::default())
        },
    )
}

#[test]
fn three_degree_rotation_moves_the_skin_and_text_together() -> Result<(), amper_client::Error> {
    let render = |degrees: i32| {
        render_style(
            r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[{"box":{"style":{
                    "anchor":"top_left","left":100,"top":100,"size":[320,80],
                    "rotate":DEGREES,"background":[1,0,0]},"children":[
                    {"text":{"text":"III","style":{"font":"Inter","font_size":40,"colour":[0,1,0]}}}
                ]}}]}}}"#
                .replace("DEGREES", &degrees.to_string()),
            &[],
        )
    };
    let flat = render(0)?;
    let tilted = render(3)?;
    let red = |rgba: &[u8], x: usize, y: usize| {
        let at: usize = (y * 640 + x) * 4;
        rgba[at] > 200 && rgba[at + 1] < 40
    };
    assert!(red(&tilted.rgba, 110, 96));
    assert!(!red(&flat.rgba, 110, 96));
    assert!(!red(&tilted.rgba, 410, 102));
    assert!(red(&flat.rgba, 410, 102));

    // The label is near the left edge, about 145 px from the pivot.
    // At three degrees its ink moves up by roughly 7.5 px.
    let ink_y = |rgba: &[u8]| {
        let mut total = 0;
        let mut count = 0;
        for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
            if (95..180).contains(&(i % 640))
                && (85..180).contains(&(i / 640))
                && p[1] > 180
                && p[0] < 100
                && p[2] < 100
            {
                count += 1;
                total += i / 640;
            }
        }
        assert!(count > 50, "label must have visible green ink");
        total as f32 / count as f32
    };
    assert!((6.0..9.0).contains(&(ink_y(&flat.rgba) - ink_y(&tilted.rgba))));
    Ok(())
}

#[test]
fn letter_spacing_widens_four_letters_by_three_gaps() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
        {"text":{"text":"IIII","style":{"anchor":"top_left","left":20,"top":20,"font_size":40,"colour":[0,1,0]}}},
        {"text":{"text":"IIII","style":{"anchor":"top_left","left":20,"top":120,"font_size":40,"letter_spacing":6,"colour":[0,1,0]}}}
    ]}}}"#;
    let image = render_style(doc.into(), &[])?;
    let width = |y| {
        let mut columns = (0..640).filter(|&x| {
            (y..y + 80).any(|row| {
                let i = (row * 640 + x) * 4;
                image.rgba[i + 1] > 180 && image.rgba[i] < 60 && image.rgba[i + 2] < 60
            })
        });
        let first = columns.next().expect("green text");
        columns.next_back().unwrap() - first + 1
    };
    assert_eq!(width(120usize), width(20) + 18);
    Ok(())
}

#[test]
fn rotated_text_overflow_clips_at_the_turned_box_edges() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[
        {"text":{"text":"WWWWWWWW","style":{"anchor":"top_left","left":200,"top":100,
            "size":[110,40],"rotate":45,"pivot":[0,0],"font":"Inter","font_size":40,
            "letter_spacing":6,"overflow":"clip","colour":[0,1,0]}}}
    ]}}}"#;
    let image = render_style(doc.into(), &[])?;
    let mut ink = 0;
    for (i, &[r, g, b, _]) in image.rgba.as_chunks::<4>().0.iter().enumerate() {
        if g > 180 && r < 60 && b < 60 {
            let dx = (i % 640) as f32 + 0.5 - 200.0;
            let dy = (i / 640) as f32 + 0.5 - 100.0;
            let x = (dx + dy) * std::f32::consts::FRAC_1_SQRT_2;
            let y = (dy - dx) * std::f32::consts::FRAC_1_SQRT_2;
            assert!(
                (0.0..110.0).contains(&x) && (0.0..40.0).contains(&y),
                "ink at {x},{y}"
            );
            ink += 1;
        }
    }
    assert!(ink > 150);
    Ok(())
}

#[test]
fn tiled_checker_repeats_at_scaled_native_size() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[{"box":{"style":{
        "anchor":"top_left","left":20,"top":20,"size":[82,46],"image":"checker","tile":true,"tile_scale":2
    }}}]}}}"#;
    let checker: Vec<_> = (0..64)
        .flat_map(|i| {
            let c = if (i % 8 / 4 + i / 8 / 4) % 2 == 0 {
                255
            } else {
                0
            };
            [c, c, c, 255]
        })
        .collect();
    let image = render_style(doc.into(), &[("checker", [8, 8], &checker)])?;
    for y in (4..46).step_by(8) {
        for x in (4..82).step_by(8) {
            let i = ((20 + y) * 640 + 20 + x) * 4;
            assert_eq!(
                image.rgba[i],
                if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 },
                "at {x},{y}"
            );
        }
    }
    Ok(())
}

#[test]
fn multiply_skin_modulates_the_background_before_its_children() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","root":{"box":{"children":[{"box":{"style":{
        "anchor":"top_left","left":20,"top":20,"size":[100,100],"background":[0.5,0.5,1],"image":"ink","blend":"multiply"
    },"children":[{"box":{"style":{"anchor":"top_left","size":[30,30],"background":[1,0,0]}}}]}}]}}}"#;
    let image = render_style(doc.into(), &[("ink", [1, 1], &[128, 255, 128, 255])])?;
    let pixel = |x: usize, y: usize| &image.rgba[(640 * y + x) * 4..(640 * y + x) * 4 + 3];
    // Two sRGB half-intensities multiplied in linear light encode to about 61.
    for (&actual, expected) in pixel(70, 70).iter().zip([61u8, 128, 128]) {
        assert!(actual.abs_diff(expected) <= 2, "{actual} vs {expected}");
    }
    assert_eq!(pixel(35, 35), &[255, 0, 0]);
    Ok(())
}

#[test]
fn a_masked_target_splits_multiply_draws_in_the_turned_parent() -> Result<(), amper_client::Error> {
    use amper_client::{
        glam::{Mat4, Vec3},
        render::{TargetId, TargetView, wgpu::Color},
        ui::UiScale,
    };

    struct Target;
    impl Game for Target {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn ui(&mut self, _: &mut UiCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.render_target(
                TargetId(0),
                [8, 8],
                TargetView {
                    view: Mat4::IDENTITY,
                    projection: Mat4::IDENTITY,
                    eye: Vec3::Z,
                    clear: Color::GREEN,
                    lighting: None,
                },
            );
        }
    }

    let mut client = Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [640, 360],
            ..Default::default()
        },
        |cx| {
            cx.ui.set_scale_policy(UiScale::Reference);
            cx.ui.set_scale_override(Some(4.0));
            cx.ui
                .register_image("mask", [1, 2], &[255, 255, 255, 255, 255, 255, 255, 0])?;
            cx.ui
                .register_image("stripes", [2, 1], &[128, 255, 255, 255, 255, 255, 255, 255])?;
            cx.ui.register_image("ink", [1, 1], &[255, 128, 255, 255])?;
            cx.ui.register_target_image("preview", TargetId(0));
            let hud = cx.ui.load_screen(&DataPath::from_bytes(
                "hud.json",
                &br#"{"screen":"hud","layer":"hud","root":{"box":{
                    "style":{"size":["100%","100%"],"background":[1,0,0]},"children":[
                    {"box":{"style":{"anchor":"top_left","left":240,"top":40,"size":[150,150],
                        "rotate":90,"pivot":[0,0],"mask":"mask","image":"stripes","tile":true,
                        "tile_scale":8,"blend":"multiply"},"children":[
                        {"image":{"image":"preview","style":{"anchor":"top_left","left":40,
                            "size":[60,150]}}},
                        {"image":{"image":"ink","style":{"anchor":"top_left","left":75,
                            "size":[75,150],"blend":"multiply"}}}
                    ]}}
                ]}}}"#[..],
                0,
            ))?;
            cx.ui.push(hud);
            Ok(Target)
        },
    )?;
    client.step(2);
    let image = client.try_screenshot()?;
    for (x, y, expected) in [
        (20, 25, [128u8, 0, 0]),
        (28, 25, [255, 0, 0]),
        (60, 25, [0, 255, 0]),
        (85, 25, [0, 128, 0]),
        (85, 120, [255, 0, 0]),
    ] {
        let i = (640 * (40 + x) + 240 - y) * 4;
        let actual = &image.rgba[i..i + 3];
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(&a, e)| a.abs_diff(e) <= 10),
            "at ({x}, {y}) got {actual:?}, expected {expected:?}"
        );
    }
    Ok(())
}

#[test]
fn the_ui_inspector_outlines_the_turned_node_and_draws_its_panel_with_the_ui_pipeline()
-> Result<(), amper_client::Error> {
    use amper_client::{
        glam::Vec2,
        ui::{UiInput, UiScale},
    };

    /// Turns the inspector on when the test says, and points at the card's centre.
    struct Inspecting(bool);
    impl Game for Inspecting {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, cx: &mut UiCx<'_>) {
            cx.ui.set_inspector(self.0);
            if self.0 {
                cx.ui.input(UiInput::Pointer(Vec2::new(650.0, 360.0)));
            }
        }
    }

    let mut client = Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [1280, 720],
            ..Default::default()
        },
        |cx| {
            cx.ui.set_scale_policy(UiScale::Reference);
            cx.ui.set_scale_override(Some(2.0));
            cx.ui.load_font(&DataPath::new(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
            ))?;
            let hud = cx.ui.load_screen(&DataPath::from_bytes(
                "hud.json",
                &br#"{"screen":"hud","layer":"hud","root":{"box":{
                    "style":{"size":["100%","100%"],"background":[0.4,0.4,0.4]},"children":[
                    {"box":{"id":"card","style":{"anchor":"top_left","left":500,"top":300,
                        "size":[300,120],"rotate":30,"background":[0.8,0.2,0.2]}}}
                ]}}}"#[..],
                0,
            ))?;
            cx.ui.push(hud);
            Ok(Inspecting(false))
        },
    )?;
    client.step(2);
    let pipelines = client.render_pipeline_count();
    let off = client.try_screenshot()?;
    client.game().0 = true;
    client.step(2);
    let on = client.try_screenshot()?;
    assert_eq!(client.render_pipeline_count(), pipelines, "no new pipeline");

    let pixel = |image: &amper_client::headless::Image, x: usize, y: usize| {
        let [r, g, b, _] = image.rgba.as_chunks::<4>().0[y * 1280 + x];
        [r, g, b]
    };
    let cyan = |[r, g, b]: [u8; 3]| r < 140 && g > 180 && b > 230;
    let near = |image, x: usize, y: usize, what: &dyn Fn([u8; 3]) -> bool| {
        (y - 4..=y + 4).any(|y| (x - 4..=x + 4).any(|x| what(pixel(image, x, y))))
    };
    // Turned 30 degrees about its centre (650, 360), the card's top edge passes through
    // (680, 308) and its top-left corner is at (550, 233), above where it would be unturned.
    assert!(
        near(&on, 680, 308, &cyan),
        "the outline follows the turned edge"
    );
    assert!(near(&on, 552, 236, &cyan), "and reaches the turned corner");
    assert!(!near(&on, 500, 300, &cyan), "not the unturned corner");
    assert!(!near(&off, 680, 308, &cyan));

    // The panel: dark, with light text, where the plain frame has neither.
    let count = |image, what: &dyn Fn([u8; 3]) -> bool| {
        (0..720)
            .flat_map(|y| (0..1280).map(move |x| (x, y)))
            .filter(|&(x, y)| what(pixel(image, x, y)))
            .count()
    };
    let dark = |[r, g, b]: [u8; 3]| r < 40 && g < 40 && b < 50;
    let light = |[r, g, b]: [u8; 3]| r > 200 && g > 200 && b > 200;
    assert_eq!(count(&off, &dark), 0);
    assert_eq!(count(&off, &light), 0);
    assert!(count(&on, &dark) > 20_000, "{}", count(&on, &dark));
    assert!(count(&on, &light) > 500, "{}", count(&on, &light));
    Ok(())
}

#[test]
fn text_gradient_glow_and_soft_shadow_reach_the_frame() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","root":{"box":{"style":{"size":[640,360],"background":[0,0,0]},"children":[
        {"text":{"text":"H","style":{"anchor":"top_left","left":100,"top":80,"font_size":96,
            "text_gradient":{"top":[1,0,0],"bottom":[0,0,1]},
            "text_glow":{"colour":[0,1,0],"radius":6},
            "text_shadow":{"colour":[1,1,1],"offset":[160,0],"softness":5}}}}
    ]}}}"#;
    let image = render_style(doc.into(), &[])?;
    let rows = image.rgba.as_chunks::<{ 640 * 4 }>().0;
    let mut ink = Vec::new();
    for row in rows {
        let pixels = row.as_chunks::<4>().0;
        if let Some(p) = pixels[..240]
            .iter()
            .find(|p| p[0].max(p[2]) > 180 && p[1] < 30)
        {
            ink.push((*p, pixels));
        }
    }
    let (top, _) = ink.first().expect("visible ink");
    let (bottom, _) = ink.last().unwrap();
    assert!(top[0] > top[2] && bottom[2] > bottom[0]);
    let row = ink[ink.len() / 2].1;
    let left = row.iter().position(|p| p[0].max(p[2]) > 100).unwrap();
    assert!(row[left - 2][1] > 0);
    assert_eq!(row[left - 8][1], 0);
    let shadow = left + 160;
    assert!(row[shadow - 4][0] > 0 && row[shadow - 4][0] < row[shadow - 2][0]);
    assert!(row[shadow - 2][0] < row[shadow][0]);
    Ok(())
}

#[test]
fn screen_fades_in_and_the_nine_slice_advances_its_sheet() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","enter":{"fade":true,"duration":0.5},
        "root":{"box":{"children":[{"nine":{"image":"tile","style":{
            "anchor":"top_left","left":80,"top":80,"size":[240,100],"slice":4,
            "sheet":{"columns":2,"rows":1,"frames":2,"fps":1}}}}]}}}"#;
    // White corners, a red first frame and a blue second frame.
    let mut sheet = Vec::new();
    for y in 0..16 {
        for x in 0..32 {
            sheet.extend_from_slice(if !(4..12).contains(&(x % 16)) && !(4..12).contains(&y) {
                &[255, 255, 255, 255]
            } else if x < 16 {
                &[255, 0, 0, 255]
            } else {
                &[0, 0, 255, 255]
            });
        }
    }
    let mut client = style_client(doc.into(), &[("tile", [32, 16], &sheet)])?;
    let mut frame = |steps| -> Result<_, amper_client::Error> {
        client.step(steps);
        let image = client.try_screenshot()?;
        let pixels = image.rgba.as_chunks::<4>().0;
        let row = &pixels[81 * 640 + 80..81 * 640 + 320];
        let corner = row.iter().take_while(|&&p| p == [255; 4]).count();
        // Sample the middle of the stretched edge, clear of bilinear filtering at the seam.
        Ok((corner, row[120], pixels[130 * 640 + 200]))
    };
    let (_, _, early) = frame(2)?;
    let (_, _, mid) = frame(13)?;
    let (corner, edge, red) = frame(25)?;
    let (next_corner, next_edge, blue) = frame(30)?;
    assert!(
        early[0] < mid[0] && mid[0] < red[0],
        "{early:?} {mid:?} {red:?}"
    );
    assert_eq!(corner, 4);
    assert_eq!(next_corner, corner);
    assert_eq!(red, [255, 0, 0, 255]);
    assert_eq!(blue, [0, 0, 255, 255]);
    assert_eq!(edge, red);
    assert_eq!(next_edge, blue);
    Ok(())
}

#[test]
fn popped_screen_slides_out_before_disappearing() -> Result<(), amper_client::Error> {
    let doc = r#"{"screen":"hud","layer":"hud","exit":{"slide":"right","duration":0.5},
        "root":{"box":{"style":{"size":[100,100],"background":[0,1,0]}}}}"#;
    let mut client = style_client(doc.into(), &[])?;
    let green_start =
        |client: &mut Headless<StyleScreen>, steps| -> Result<_, amper_client::Error> {
            client.step(steps);
            let image = client.try_screenshot()?;
            let pixels = image.rgba.as_chunks::<4>().0;
            Ok(pixels[50 * 640..51 * 640]
                .iter()
                .position(|p| *p == [0, 255, 0, 255]))
        };
    assert_eq!(green_start(&mut client, 2)?, Some(0));
    client.game().pop = true;
    let x = green_start(&mut client, 15)?.expect("outgoing screen remains visible");
    // At 60 Hz the midpoint is 15 frames after the phase starts.
    assert_eq!(x, 320);
    assert_eq!(green_start(&mut client, 16)?, None);
    Ok(())
}

#[test]
fn zero_speed_exposure_locks_to_the_first_game_frame() -> Result<(), amper_client::Error> {
    struct White;
    impl Game for White {
        fn ui(&mut self, _: &mut UiCx<'_>) {}
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, cx: &mut PresentCx<'_>) {
            cx.scene.set_background([1.; 3]);
        }
    }
    let mut client = Headless::new(
        HeadlessConfig {
            gpu: TEST_GPU,
            size: [64; 2],
            ..Default::default()
        },
        |cx| {
            cx.render.set_clear_color([0., 0., 0., 1.]);
            cx.render.preset = amper_client::render::Preset::High;
            cx.render.post.tonemapper = amper_client::render::Tonemapper::Legacy;
            cx.render.post.auto_exposure = Some(amper_client::render::AutoExposure {
                speed: 0.,
                ..Default::default()
            });
            Ok(White)
        },
    )?;
    client.step(1);
    let frame = client.try_screenshot()?;
    // A metered white scene is 18% grey, about 118 in sRGB.
    let red = frame.rgba[4 * (32 * 64 + 32)];
    assert!(red.abs_diff(118) <= 4, "first scene red channel {red}");
    Ok(())
}
