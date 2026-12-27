//! Live reload of screens from their files, and the UI inspector (`dev`).
#![cfg(all(feature = "dev", not(target_arch = "wasm32")))]

use amper_client_core::{DataPath, FrameTime, RigId, SocketId, Sockets};
use amper_input::Input;
use amper_ui::{
    Direction, Easing, ImeEdit, Kind, LayerName, MenuActions, Motion, RELOAD_QUIET, ScreenId, Ui,
    UiInput,
};
use glam::{Affine3A, Mat4, Vec2};
use std::{
    fs,
    path::{Path, PathBuf},
};

const REFERENCE: [u32; 2] = [2560, 1440];

fn font() -> DataPath {
    DataPath::new(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/golden/ui-kit/fonts/Inter-Regular.ttf"),
    )
}

/// A UI data directory (`screens/`, `fragments/`, `theme.json`) under `.scratch` for one
/// test, removed when it ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.scratch")
            .join(format!("ui-live-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("screens")).unwrap();
        fs::create_dir_all(dir.join("fragments")).unwrap();
        Self(dir)
    }

    fn write(&self, file: &str, text: &str) -> PathBuf {
        let path = self.0.join(file);
        fs::write(&path, text).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The names in a list of failures, sorted.
fn names(failed: &[(String, String)]) -> Vec<&str> {
    let mut names: Vec<&str> = failed.iter().map(|(name, _)| name.as_str()).collect();
    names.sort_unstable();
    names
}

/// Updates the UI to `now` seconds on its clock and composes a frame at the reference size.
fn frame(ui: &mut Ui, now: f64) {
    struct NoRigs;
    impl Sockets for NoRigs {
        fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
            None
        }
        fn root(&self, _: RigId) -> Option<Affine3A> {
            None
        }
    }
    let time = FrameTime {
        now,
        ..FrameTime::default()
    };
    ui.update(time, &NoRigs, Mat4::IDENTITY);
    ui.compose(REFERENCE, Mat4::IDENTITY);
}

const MENU: &str = r#"{"screen":"menu","layer":"menu","default_focus":"go",
    "root":{"box":{"style":{"size":["100%","100%"]},"children":[
        {"scroll":{"id":"list","style":{"anchor":"top_left","left":100,"top":100,"size":[400,200]},
            "children":[{"box":{"id":"content","style":{"size":[400,1000]}}}]}},
        {"text_input":{"id":"name","style":{"anchor":"top_left","left":100,"top":400,"size":[300,40]}}},
        {"button":{"id":"go","text":"Go","on":{"activate":"go"},
            "style":{"anchor":"top_left","left":100,"top":500,"size":[200,60]}}}
    ]}}}"#;

#[test]
fn a_reload_keeps_the_chosen_tab_while_the_screen_has_it() {
    let dir = Scratch::new("tab");
    let doc = r#"{"screen":"menu","layer":"menu","root":{"box":{"children":[
        {"button":{"id":"items","tab":0,"style":{"size":[100,50]}}},
        {"button":{"id":"details","tab":1,"style":{"size":[100,50]}}},
        {"box":{"id":"first","panel":0,"style":{"size":[100,50]}}},
        {"box":{"id":"second","panel":1,"style":{"size":[100,50]}}}]}}}"#;
    let path = dir.write("screens/menu.json", doc);
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);
    ui.layout(REFERENCE);
    ui.focus(ui.node(menu, "details").unwrap());
    assert!(ui.input(UiInput::Accept));
    let shown = |ui: &mut Ui| {
        ui.layout(REFERENCE);
        ["first", "second"].map(|name| ui.node_rect(ui.node(menu, name).unwrap()).is_some())
    };
    assert_eq!(shown(&mut ui), [false, true]);
    dir.write("screens/menu.json", &doc.replace("[100,50]", "[120,60]"));
    ui.reload_files(&[&path]);
    assert_eq!(shown(&mut ui), [false, true]);
    // Without that tab nothing could be chosen, so the first one shows.
    dir.write("screens/menu.json", &doc.replace(r#""tab":1,"#, ""));
    ui.reload_files(&[&path]);
    assert_eq!(shown(&mut ui), [true, false]);
}

#[test]
fn a_reload_during_a_press_ends_it_for_the_widget_that_was_pressed() {
    use amper_ui::{Draw2d, Model, NodeView, UiAction, Widget};
    use std::{cell::RefCell, rc::Rc};

    struct Knob(&'static str, Rc<RefCell<Vec<(&'static str, UiInput)>>>);
    impl Widget for Knob {
        fn measure(&self, _: &NodeView<'_>, _: Vec2) -> Vec2 {
            Vec2::splat(200.)
        }

        fn draw(&self, _: &NodeView<'_>, _: &Model, _: &mut Draw2d<'_>) {}

        fn input(&mut self, _: &NodeView<'_>, event: &UiInput) -> Option<UiAction> {
            if !matches!(event, UiInput::Pointer(_)) {
                self.1.borrow_mut().push((self.0, *event));
            }
            None
        }
    }

    let dir = Scratch::new("press");
    let doc = |widget: &str| {
        format!(
            r#"{{"screen":"hud","layer":"hud","root":{{"scroll":{{"id":"list","momentum":true,"style":{{"size":[400,300]}},"children":[
                {{"custom":{{"id":"knob","widget":"{widget}","interactive":true,"on":{{"activate":"turned"}}}}}},
                {{"box":{{"style":{{"size":[200,2000],"shrink":0}}}}}}]}}}}}}"#
        )
    };
    for (next, moves) in [("b", false), ("b", true), ("a", false), ("a", true)] {
        let path = dir.write("screens/hud.json", &doc("a"));
        let heard = Rc::new(RefCell::new(Vec::new()));
        let mut ui = Ui::default();
        ui.set_live_reload(true);
        for name in ["a", "b"] {
            ui.register_widget(name, Box::new(Knob(name, heard.clone())));
        }
        let hud = ui.load_screen(&DataPath::new(&path)).unwrap();
        ui.push(hud);
        ui.layout(REFERENCE);
        let knob = ui.node(hud, "knob").unwrap();
        let at = ui.node_rect(knob).unwrap().center();
        ui.input(UiInput::Pointer(at));
        ui.input(UiInput::Press);

        dir.write("screens/hud.json", &doc(next).replace("2000", "2100"));
        assert!(ui.reload_files(&[&path]).failed.is_empty());
        ui.layout(REFERENCE);
        assert_eq!(ui.node(hud, "knob"), Some(knob), "the node keeps its id");
        if moves {
            // Nothing drags the list either.
            ui.input(UiInput::Pointer(at - Vec2::new(0., 30.)));
            ui.layout(REFERENCE);
            assert_eq!(ui.node_rect(knob).unwrap().center(), at);
        }
        ui.input(UiInput::Release);
        assert_eq!(
            heard.take(),
            [("a", UiInput::Press), ("a", UiInput::PointerLeft)],
            "{next}"
        );
        assert!(ui.actions().is_empty());
        ui.input(UiInput::Press);
        ui.input(UiInput::Release);
        assert_eq!(
            heard.take(),
            [(next, UiInput::Press), (next, UiInput::Release)]
        );
    }
}

#[test]
fn a_reload_keeps_focus_scroll_and_the_text_being_edited_by_id() {
    let dir = Scratch::new("state");
    let path = dir.write("screens/menu.json", MENU);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);
    ui.layout(REFERENCE);

    // Scroll the list, type into the field and select its last letter.
    let list = ui.node(menu, "list").unwrap();
    let list_top = ui.node_rect(list).unwrap().min.y;
    ui.input(UiInput::Pointer(ui.node_rect(list).unwrap().center()));
    assert!(ui.input(UiInput::Scroll(150.0)));
    let name = ui.node(menu, "name").unwrap();
    ui.focus(name);
    assert!(ui.edit(ImeEdit::Commit("Ash")));
    assert!(ui.edit(ImeEdit::Move {
        direction: Direction::Left,
        extend: true,
    }));
    ui.layout(REFERENCE);
    let content = |ui: &Ui| {
        ui.node_rect(ui.node(menu, "content").unwrap())
            .unwrap()
            .min
            .y
    };
    let scrolled = content(&ui);
    assert_eq!(scrolled, list_top - 150.0);
    let editing = |ui: &Ui| {
        ui.edit_value()
            .map(|(text, range)| (text.to_owned(), range))
    };
    assert_eq!(editing(&ui), Some(("Ash".to_owned(), 2..3)));
    // What the game set on a node in code.
    let go = ui.node(menu, "go").unwrap();
    assert!(ui.set_letter_spacing(go, 4.0));
    assert!(ui.set_rotation(go, 15.0, None));

    // Save a changed screen: a new label, a new node and the button moved.
    let changed = MENU
        .replace(r#""text":"Go""#, r#""text":"Start""#)
        .replace(r#""top":500"#, r#""top":560,"font_size":40"#)
        .replace(
            r#"{"text_input""#,
            r#"{"text":{"id":"added","text":"New"}},{"text_input""#,
        );
    dir.write("screens/menu.json", &changed);
    let report = ui.reload_files(&[&path]);
    assert_eq!(report.reloaded, [(menu, "menu".to_owned())]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    ui.layout(REFERENCE);

    assert!(ui.node(menu, "added").is_some(), "the new tree is in");
    assert_eq!(
        ui.node_rect(ui.node(menu, "go").unwrap()).unwrap().min.y,
        560.0
    );
    assert_eq!(
        ui.node(menu, "name"),
        Some(name),
        "a node keeps its reference"
    );
    assert_eq!(ui.editing_node(), Some(name), "focus stays on the field");
    assert_eq!(editing(&ui), Some(("Ash".to_owned(), 2..3)));
    assert_eq!(content(&ui), scrolled, "the list keeps its scroll offset");
    let info = ui.node_info(go).unwrap();
    assert!((info.rotation - 15.0).abs() < 1e-3, "{}", info.rotation);
    let style = |key| {
        let found = info.style.iter().find(|(k, _)| *k == key);
        found.map(|(_, value)| value.as_str())
    };
    assert_eq!(style("letter_spacing"), Some("4"), "the spacing stays");
    assert_eq!(
        style("font_size"),
        Some("40"),
        "on the font the file now gives"
    );
}

#[test]
fn a_broken_save_keeps_the_last_tree_and_the_next_good_save_clears_the_error() {
    let dir = Scratch::new("broken");
    let path = dir.write("screens/menu.json", MENU);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    let quads = ui.stats().quads;
    let go = ui.node(menu, "go").unwrap();

    // Half a file, then a whole one that binds a slot nobody declared.
    for (broken, says) in [
        (&MENU[..MENU.len() / 2], "EOF"),
        (
            &*MENU.replace(r#""id":"name""#, r#""id":"name","bind":"nope""#),
            "nope",
        ),
    ] {
        dir.write("screens/menu.json", broken);
        let report = ui.reload_files(&[&path]);
        assert!(report.reloaded.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, "menu");
        assert!(report.failed[0].1.contains(says), "{}", report.failed[0].1);
        assert_eq!(ui.reload_errors(), &report.failed[..]);
        assert_eq!(ui.node(menu, "go"), Some(go), "the old tree stays");
        ui.compose(REFERENCE, Mat4::IDENTITY);
        assert!(ui.stats().quads > quads, "the error is shown over the UI");
        assert_eq!(ui.node_rect(go).map(|rect| rect.min.y), Some(500.0));
    }

    dir.write("screens/menu.json", MENU);
    let report = ui.reload_files(&[&path]);
    assert_eq!(report.reloaded, [(menu, "menu".to_owned())]);
    assert!(ui.reload_errors().is_empty());
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert_eq!(ui.stats().quads, quads, "the notice is gone");
}

#[test]
fn a_changed_fragment_or_theme_reloads_every_screen_that_reads_it_and_no_other() {
    let dir = Scratch::new("shared");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let badge = dir.write(
        "fragments/badge.json",
        r#"{"root":{"box":{"id":"badge","style":{"size":[120,40]}}}}"#,
    );
    let with_badge = dir.write(
        "screens/a.json",
        r#"{"screen":"a","layer":"hud","fragments":["badge"],
            "root":{"box":{"children":[{"box":{"id":"frame","children":[{"fragment":"badge"}]}}]}}}"#,
    );
    let plain = dir.write(
        "screens/b.json",
        r#"{"screen":"b","layer":"menu",
            "root":{"box":{"children":[{"box":{"id":"plain","style":{"size":"$sizes.plain"}}}]}}}"#,
    );
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let a = ui.load_screen(&DataPath::new(&with_badge)).unwrap();
    let b = ui.load_screen(&DataPath::new(&plain)).unwrap();
    ui.push(a);
    ui.push(b);
    ui.layout(REFERENCE);
    let size = |ui: &Ui, screen, name| ui.node_rect(ui.node(screen, name).unwrap()).unwrap().size;
    assert_eq!(size(&ui, a, "badge"), Vec2::new(120.0, 40.0));
    for file in [&theme, &badge, &with_badge, &plain] {
        let file = fs::canonicalize(file).unwrap();
        assert!(ui.reload_sources().contains(&file), "{}", file.display());
    }

    fs::write(
        &badge,
        r#"{"root":{"box":{"id":"badge","style":{"size":[200,40]}}}}"#,
    )
    .unwrap();
    let report = ui.reload_files(&[&badge]);
    assert_eq!(
        report.reloaded,
        [(a, "a".to_owned())],
        "only the screen using it"
    );
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, a, "badge"), Vec2::new(200.0, 40.0));

    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    let report = ui.reload_files(&[&theme]);
    let reloaded: Vec<_> = report.reloaded.iter().map(|(id, _)| *id).collect();
    assert_eq!(reloaded, [a, b], "both screens read the theme");
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, b, "plain"), Vec2::new(80.0, 60.0));
    assert_eq!(size(&ui, a, "badge"), Vec2::new(200.0, 40.0));
}

#[test]
fn a_theme_and_fragment_the_game_handed_over_are_read_again() {
    let dir = Scratch::new("provided");
    fs::create_dir_all(dir.0.join("shared")).unwrap();
    let theme = dir.write("shared/look.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let badge = dir.write(
        "shared/badge.json",
        r#"{"root":{"box":{"id":"badge","style":{"size":[120,40]}}}}"#,
    );
    let path = dir.write(
        "screens/a.json",
        r#"{"screen":"a","layer":"hud","fragments":["badge"],"root":{"box":{"children":[
            {"box":{"id":"plain","style":{"size":"$sizes.plain"}}},{"fragment":"badge"}]}}}"#,
    );
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();
    ui.screen_assets()
        .load_fragment("badge", &DataPath::new(&badge))
        .unwrap();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);
    ui.layout(REFERENCE);
    let size = |ui: &Ui, name| ui.node_rect(ui.node(a, name).unwrap()).unwrap().size;
    assert_eq!(size(&ui, "plain"), Vec2::new(50.0, 50.0));

    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    fs::write(
        &badge,
        r#"{"root":{"box":{"id":"badge","style":{"size":[200,40]}}}}"#,
    )
    .unwrap();
    let report = ui.reload_files(&[&theme, &badge]);
    assert_eq!(report.reloaded, [(a, "a".to_owned())]);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, "plain"), Vec2::new(80.0, 60.0));
    assert_eq!(size(&ui, "badge"), Vec2::new(200.0, 40.0));

    // A screen loaded afterwards reads the new theme too.
    let b = ui
        .load_screen(&DataPath::from_bytes(
            "b.json",
            &br#"{"screen":"b","layer":"menu","root":{"box":{"id":"plain","style":{"size":"$sizes.plain"}}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(b);
    ui.layout(REFERENCE);
    let plain = ui.node(b, "plain").unwrap();
    assert_eq!(ui.node_rect(plain).unwrap().size, Vec2::new(80.0, 60.0));
}

#[test]
fn a_theme_saved_while_its_screen_is_broken_shows_once_the_screen_is_mended() {
    let dir = Scratch::new("mended");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let good = r#"{"screen":"a","layer":"hud","root":{"box":{"children":[
        {"box":{"id":"plain","style":{"size":"$sizes.plain"}}}]}}}"#;
    let path = dir.write("screens/a.json", good);
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);
    ui.layout(REFERENCE);
    let size = |ui: &Ui| ui.node_rect(ui.node(a, "plain").unwrap()).unwrap().size;
    assert_eq!(size(&ui), Vec2::new(50.0, 50.0));

    // The screen breaks, and the theme the game handed over is saved while it is broken.
    fs::write(&path, "{").unwrap();
    assert_eq!(ui.reload_files(&[&path]).failed.len(), 1);
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    assert_eq!(ui.reload_files(&[&theme]).failed.len(), 1);

    // Mended, the screen takes the theme as it is on disk now, not as it was first read.
    fs::write(&path, good).unwrap();
    assert_eq!(ui.reload_files(&[&path]).reloaded, [(a, "a".to_owned())]);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui), Vec2::new(80.0, 60.0));
}

#[test]
fn a_good_file_saved_together_with_a_broken_one_is_still_read() {
    let dir = Scratch::new("together");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let badge = |width: u32| {
        format!(r#"{{"root":{{"box":{{"id":"badge","style":{{"size":[{width},40]}}}}}}}}"#)
    };
    let fragment = dir.write("fragments/badge.json", &badge(120));
    let path = dir.write(
        "screens/a.json",
        r#"{"screen":"a","layer":"hud","root":{"box":{"children":[
            {"box":{"id":"plain","style":{"size":"$sizes.plain"}}},{"fragment":"badge"}]}}}"#,
    );
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();
    ui.screen_assets()
        .load_fragment("badge", &DataPath::new(&fragment))
        .unwrap();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);

    // One save changes the theme and breaks the fragment.
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    fs::write(&fragment, "{").unwrap();
    let report = ui.reload_files(&[&fragment, &theme]);
    assert_eq!(names(&report.failed), ["(ui assets)", "a"]);

    // The fragment is mended on its own: the theme saved with it is not lost.
    fs::write(&fragment, badge(200)).unwrap();
    assert_eq!(
        ui.reload_files(&[&fragment]).reloaded,
        [(a, "a".to_owned())]
    );
    ui.layout(REFERENCE);
    let size = |ui: &Ui, screen, name| ui.node_rect(ui.node(screen, name).unwrap()).unwrap().size;
    assert_eq!(size(&ui, a, "plain"), Vec2::new(80.0, 60.0));
    assert_eq!(size(&ui, a, "badge"), Vec2::new(200.0, 40.0));

    // So does a screen loaded afterwards.
    let b = ui
        .load_screen(&DataPath::from_bytes(
            "b.json",
            &br#"{"screen":"b","layer":"menu","root":{"box":{"id":"plain","style":{"size":"$sizes.plain"}}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(b);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, b, "plain"), Vec2::new(80.0, 60.0));
}

#[test]
fn a_file_saved_in_two_writes_reloads_once_it_is_whole() {
    let dir = Scratch::new("settle");
    let path = dir.write("screens/menu.json", MENU);
    let other = dir.write("notes.txt", "not a screen");
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);

    // An editor truncates the file, then writes it.
    dir.write("screens/menu.json", "");
    ui.file_changed(&path, 10.0);
    assert!(ui.reload_settled(10.05).is_empty(), "too soon to read");
    dir.write(
        "screens/menu.json",
        &MENU.replace(r#""text":"Go""#, r#""text":"Start""#),
    );
    ui.file_changed(&path, 10.06);
    assert!(ui.reload_settled(10.06 + RELOAD_QUIET * 0.5).is_empty());
    let report = ui.reload_settled(10.06 + RELOAD_QUIET * 1.5);
    assert_eq!(report.reloaded, [(menu, "menu".to_owned())]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    assert!(ui.reload_errors().is_empty());
    assert!(ui.reload_settled(20.0).is_empty(), "read once");

    // A file no screen reads is not waited for: the screen saved before it reloads on time.
    ui.file_changed(&path, 30.0);
    fs::write(&other, "changed").unwrap();
    ui.file_changed(&other, 30.0 + RELOAD_QUIET * 0.8);
    let report = ui.reload_settled(30.0 + RELOAD_QUIET * 1.2);
    assert_eq!(report.reloaded, [(menu, "menu".to_owned())]);
    assert!(ui.reload_settled(31.0).is_empty(), "nor read later");
}

/// A screen at the reference size with a turned box, a scroll list, a masked box and a
/// labelled button.
fn picking_fixture() -> (Ui, amper_ui::ScreenId) {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let mut diagonal = [255; 32 * 32 * 4];
    for (i, pixel) in diagonal.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        pixel[3] = if i % 32 > i / 32 { 255 } else { 0 };
    }
    ui.register_image("diagonal", [32, 32], &diagonal).unwrap();
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "pick.json",
            &br#"{"screen":"hud","layer":"hud","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                {"box":{"id":"turned","style":{"anchor":"top_left","left":200,"top":200,
                    "size":[200,100],"rotate":90,"pivot":[0,0]},
                    "children":[{"button":{"id":"spin","style":{"size":[160,40]}}}]}},
                {"scroll":{"id":"list","style":{"anchor":"top_left","left":600,"top":100,"size":[300,100]},
                    "children":[{"button":{"id":"row0","style":{"size":[300,80]}}},
                                {"button":{"id":"row1","style":{"size":[300,80]}}}]}},
                {"box":{"id":"masked","interactive":true,"style":{"anchor":"top_left","left":1000,
                    "top":100,"size":[200,200],"mask":"diagonal"},
                    "children":[{"text":{"id":"caption","text":"Hi","style":{"anchor":"top_left",
                        "left":150,"top":10,"size":[40,40]}}}]}},
                {"button":{"id":"buy","style":{"anchor":"top_left","left":100,"top":600,"size":[300,100]},
                    "children":[{"text":{"id":"label","text":"Buy","style":{"size":[100,40]}}}]}}
            ]}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.layout(REFERENCE);
    (ui, hud)
}

#[test]
fn picking_agrees_with_hit_testing_and_also_finds_what_takes_no_input() {
    let (mut ui, hud) = picking_fixture();
    let node = |ui: &Ui, name| ui.node(hud, name).unwrap();
    let root = ui.pick(Vec2::new(2000.0, 1200.0)).unwrap();
    let at = |x, y| Vec2::new(x, y);

    // Turned a quarter about its top-left corner, the box covers x 100..200, y 200..400 and
    // its button x 160..200, y 200..360.
    assert_eq!(ui.pick(at(180.0, 300.0)), Some(node(&ui, "spin")));
    assert_eq!(ui.hit(at(180.0, 300.0)), Some(node(&ui, "spin")));
    assert_eq!(ui.pick(at(130.0, 380.0)), Some(node(&ui, "turned")));
    assert_eq!(ui.hit(at(130.0, 380.0)), None, "the box takes no input");
    assert_eq!(
        ui.pick(at(300.0, 220.0)),
        Some(root),
        "where it was before the turn"
    );
    assert_eq!(ui.hit(at(300.0, 220.0)), None);

    // The list clips its second row at y 200.
    let row1 = node(&ui, "row1");
    assert_eq!(ui.pick(at(700.0, 190.0)), Some(row1));
    assert_eq!(ui.hit(at(700.0, 190.0)), Some(row1));
    assert_eq!(ui.pick(at(700.0, 230.0)), Some(root));
    assert_eq!(ui.hit(at(700.0, 230.0)), None);
    // Scrolled by 100, the row is at y 80..160.
    ui.input(UiInput::Pointer(at(700.0, 150.0)));
    assert!(ui.input(UiInput::Scroll(100.0)));
    ui.layout(REFERENCE);
    assert_eq!(ui.pick(at(700.0, 120.0)), Some(row1));
    assert_eq!(ui.hit(at(700.0, 120.0)), Some(row1));

    // A mask hides pixels without changing what takes the pointer, for both: the box is
    // opaque above its diagonal and see-through below it.
    let masked = node(&ui, "masked");
    for point in [at(1100.0, 120.0), at(1020.0, 280.0)] {
        assert_eq!(ui.pick(point), Some(masked));
        assert_eq!(ui.hit(point), Some(masked));
    }
    assert_eq!(ui.pick(at(1160.0, 120.0)), Some(node(&ui, "caption")));
    assert_eq!(ui.hit(at(1160.0, 120.0)), Some(masked));

    // A label on a button is picked; hit testing goes to the button.
    assert_eq!(ui.pick(at(120.0, 620.0)), Some(node(&ui, "label")));
    assert_eq!(ui.hit(at(120.0, 620.0)), Some(node(&ui, "buy")));
    assert_eq!(ui.pick(at(350.0, 680.0)), Some(node(&ui, "buy")));
}

#[test]
fn the_inspector_lists_a_nodes_place_style_binds_actions_and_parents() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let owned = ui.model().declare("owned", Kind::Bool);
    ui.model().declare("open", Kind::Bool);
    ui.model().set_bool(owned, true);
    let items = ui.model().declare("items", Kind::List);
    ui.declare_item_field("items", "label", Kind::Text);
    ui.model().set_len(items, 2);
    for (row, text) in ["first", "second"].into_iter().enumerate() {
        let label = ui.model().item(items, row).declare("label", Kind::Text);
        ui.model().item(items, row).set_text(label, text);
    }
    let shop = ui
        .load_screen(&DataPath::from_bytes(
            "shop.json",
            &br#"{"screen":"shop","layer":"menu","root":{"box":{"style":{"size":["100%","100%"]},"children":[
                {"box":{"id":"panel","style":{"anchor":"top_left","left":100,"top":100,"padding":10},"children":[
                    {"button":{"id":"buy","text":"Buy","state_bind":"owned","enabled":"open",
                        "on":{"activate":"shop.buy"},
                        "style":{"size":[120,48],"background":[0.1,0.2,0.3,1],"radius":6,"rotate":10}}}]}},
                {"list":{"id":"rows","bind":"items","style":{"anchor":"top_left","left":600,"top":100,
                    "size":[200,200]},
                    "item":{"text":{"id":"cell","bind":"label","style":{"size":[100,30]}}}}}
            ]}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(shop);
    ui.layout(REFERENCE);

    let buy = ui.node(shop, "buy").unwrap();
    let panel = ui.node(shop, "panel").unwrap();
    let root = ui.pick(Vec2::new(2000.0, 1200.0)).unwrap();
    let info = ui.node_info(buy).unwrap();
    assert_eq!(
        (info.name.as_str(), info.kind, info.screen.as_str()),
        ("buy", "button", "shop")
    );
    assert_eq!(info.file, "shop.json");
    assert_eq!(info.pointer, "/root/box/children/0/box/children/0");
    assert_eq!((info.via.as_str(), info.row), ("", None));
    assert_eq!(Some(info.rect), ui.node_rect(buy));
    assert!((info.rotation - 10.0).abs() < 1e-3, "{}", info.rotation);
    assert_eq!(info.clip.size, Vec2::new(2560.0, 1440.0));
    assert_eq!(info.mask, None);
    for entry in [
        ("size", "120 x 48"),
        ("padding", "6 12"),
        ("background", "[0.1, 0.2, 0.3, 1]"),
        ("radius", "6"),
        ("rotate", "10"),
        ("pivot", "0.5 0.5"),
    ] {
        assert!(
            info.style
                .iter()
                .any(|(key, value)| (*key, value.as_str()) == entry),
            "{entry:?} not in {:?}",
            info.style
        );
    }
    let binds: Vec<(&str, &str, &str)> = info
        .binds
        .iter()
        .map(|(property, slot, value)| (*property, slot.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        binds,
        [
            ("state_bind", "owned", "true"),
            ("enabled", "open", "false")
        ]
    );
    assert_eq!(info.actions, [("activate", "shop.buy".to_owned())]);
    assert_eq!(info.parents, [panel, root]);

    // A row of a list: the template's place in the file, the row, and the row's value.
    let cell = ui.pick(Vec2::new(610.0, 145.0)).unwrap();
    let info = ui.node_info(cell).unwrap();
    assert_eq!(info.kind, "text");
    assert_eq!(info.pointer, "/root/box/children/1/list/item");
    assert_eq!(info.row, Some(1));
    assert_eq!(
        info.binds,
        [(
            "bind",
            "row field label".to_owned(),
            "\"second\"".to_owned()
        )]
    );
    assert_eq!(info.parents[0], ui.node(shop, "rows").unwrap());
}

#[test]
fn a_node_from_a_fragment_names_the_fragment_file() {
    let dir = Scratch::new("origin");
    let badge = dir.write(
        "fragments/badge.json",
        r#"{"root":{"box":{"id":"badge","style":{"size":[120,40]},"children":[
            {"text":{"id":"badge_label","text":"!","style":{"size":[20,20]}}}]}}}"#,
    );
    let path = dir.write(
        "screens/a.json",
        r#"{"screen":"a","layer":"hud","fragments":["badge"],
            "root":{"box":{"children":[{"box":{"id":"frame"}},{"fragment":"badge"}]}}}"#,
    );
    let mut ui = Ui::default();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);
    ui.layout(REFERENCE);
    let info = |name| ui.node_info(ui.node(a, name).unwrap()).unwrap();
    let label = info("badge_label");
    assert_eq!(label.via, "badge");
    assert_eq!(label.file, badge.display().to_string());
    assert_eq!(label.pointer, "/root/box/children/0");
    assert_eq!(info("badge").pointer, "/root");
    let frame = info("frame");
    assert_eq!(frame.file, path.display().to_string());
    assert_eq!(frame.pointer, "/root/box/children/0");
}

#[test]
fn the_inspector_takes_the_pointer_and_lets_the_wheel_and_keys_through() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let menu = ui
        .load_screen(&DataPath::from_bytes("menu.json", MENU.as_bytes(), 0))
        .unwrap();
    ui.push(menu);
    ui.layout(REFERENCE);
    let go = ui.node(menu, "go").unwrap();
    let over_go = ui.node_rect(go).unwrap().center();
    ui.input(UiInput::Pointer(over_go));
    assert_eq!(ui.hovered(), Some(go));

    ui.set_inspector(true);
    assert_eq!(ui.hovered(), None, "the UI lets go of its hover");
    assert!(ui.input(UiInput::Pointer(over_go)));
    assert_eq!(ui.inspected(), Some(go));
    assert!(ui.input(UiInput::Press), "the game does not see the press");
    assert!(ui.input(UiInput::Release));
    assert!(ui.actions().is_empty(), "the button was not clicked");
    assert_eq!(ui.hovered(), None);

    // Pinned, it stays while the pointer moves on; a second press lets it go.
    let list = ui.node(menu, "list").unwrap();
    let over_list = ui.node_rect(list).unwrap().center();
    ui.input(UiInput::Pointer(over_list));
    assert_eq!(ui.inspected(), Some(go));
    assert_eq!(ui.inspect_parent(), ui.pick(Vec2::new(2000.0, 1200.0)));
    ui.inspect(Some(go));
    ui.input(UiInput::Pointer(over_go));
    ui.input(UiInput::Press);
    ui.input(UiInput::Pointer(over_list));
    assert_ne!(ui.inspected(), Some(go));

    // The wheel scrolls the list under the pointer and keys reach the focused control.
    let content = |ui: &Ui| {
        ui.node_rect(ui.node(menu, "content").unwrap())
            .unwrap()
            .min
            .y
    };
    let top = content(&ui);
    assert!(ui.input(UiInput::Scroll(100.0)));
    ui.layout(REFERENCE);
    assert_eq!(content(&ui), top - 100.0);
    ui.focus(go);
    assert!(ui.input(UiInput::Accept));
    assert_eq!(ui.actions().len(), 1);
    ui.clear_actions();

    ui.set_inspector(false);
    assert_eq!(ui.inspected(), None);
    ui.input(UiInput::Pointer(over_go));
    ui.input(UiInput::Press);
    ui.input(UiInput::Release);
    assert_eq!(ui.actions().len(), 1, "off, a press clicks again");
}

#[test]
fn the_inspector_paints_only_while_it_is_on() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let menu = ui
        .load_screen(&DataPath::from_bytes("menu.json", MENU.as_bytes(), 0))
        .unwrap();
    ui.push(menu);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    let quads = ui.stats().quads;
    let go = ui.node(menu, "go").unwrap();
    let over_go = ui.node_rect(go).unwrap().center();

    ui.set_inspector(true);
    ui.input(UiInput::Pointer(over_go));
    ui.compose(REFERENCE, Mat4::IDENTITY);
    // Fill and outline for the node, the panel and its text.
    assert!(ui.stats().quads > quads + 20, "{}", ui.stats().quads);
    assert_eq!(ui.stats().draws, 1, "one UI draw range, as before");

    ui.set_inspector(false);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert_eq!(ui.stats().quads, quads);
}

#[test]
fn a_fragment_with_arguments_reloads_with_them_and_keeps_its_nodes_state() {
    let dir = Scratch::new("args");
    let field = dir.write(
        "fragments/field.json",
        r#"{"params": {"name": null, "width": 300},
            "root": {"text_input": {"id": "{name}", "style": {"size": ["{width}", 40]}}}}"#,
    );
    let form = |player_width: u32| {
        format!(
            r#"{{"screen": "form", "layer": "menu", "fragments": ["field"],
                "root": {{"box": {{"children": [
                    {{"fragment": "field", "args": {{"name": "player", "width": {player_width}}}}},
                    {{"fragment": "field", "args": {{"name": "team", "width": 200}}}}]}}}}}}"#
        )
    };
    let path = dir.write("screens/form.json", &form(300));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(REFERENCE);
    let player = ui.node(screen, "player").unwrap();
    ui.focus(player);
    assert!(ui.edit(ImeEdit::Commit("Ash")));
    let size = |ui: &Ui, name| ui.node_rect(ui.node(screen, name).unwrap()).unwrap().size;

    // The fragment changes: every instance takes it, each with its own arguments.
    fs::write(
        &field,
        r#"{"params": {"name": null, "width": 300},
            "root": {"text_input": {"id": "{name}", "style": {"size": ["{width}", 60]}}}}"#,
    )
    .unwrap();
    let report = ui.reload_files(&[&field]);
    assert_eq!(report.reloaded, [(screen, "form".to_owned())]);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, "player"), Vec2::new(300.0, 60.0));
    assert_eq!(size(&ui, "team"), Vec2::new(200.0, 60.0));
    assert_eq!(
        ui.node(screen, "player"),
        Some(player),
        "matched by its filled id"
    );
    assert_eq!(ui.editing_node(), Some(player));

    // The screen changes an argument.
    dir.write("screens/form.json", &form(350));
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, "player"), Vec2::new(350.0, 60.0));
    assert_eq!(ui.editing_node(), Some(player));
    assert_eq!(ui.edit_value().map(|(text, _)| text), Some("Ash"));
}

#[test]
fn a_for_block_counted_by_the_game_keeps_its_count_and_focus_across_a_reload() {
    let dir = Scratch::new("count");
    let shop = |width: u32| {
        format!(
            r#"{{"screen": "shop", "layer": "menu", "root": {{"box": {{"style": {{"flex": "row"}},
                "children": [{{"for": {{"index": "i", "count": "slots", "nodes": [
                    {{"button": {{"id": "slot_{{i}}", "on": {{"activate": "pick_{{i}}"}},
                        "style": {{"size": [{width}, 50]}}}}}}]}}}}]}}}}}}"#
        )
    };
    let path = dir.write("screens/shop.json", &shop(100));
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    ui.screen_assets().set_count("slots", 3);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(REFERENCE);
    let slot = ui.node(screen, "slot_2").unwrap();
    ui.focus(slot);

    dir.write("screens/shop.json", &shop(120));
    let report = ui.reload_files(&[&path]);
    assert!(report.failed.is_empty(), "{:?}", report.failed);
    ui.layout(REFERENCE);
    let x = |name| {
        ui.node(screen, name)
            .and_then(|node| ui.node_rect(node))
            .map(|r| r.min.x)
    };
    assert_eq!(
        [x("slot_0"), x("slot_1"), x("slot_2")],
        [Some(0.0), Some(120.0), Some(240.0)]
    );
    assert_eq!(x("slot_3"), None, "still the game's three");
    assert_eq!(ui.node(screen, "slot_2"), Some(slot));
    ui.clear_actions();
    assert!(ui.input(UiInput::Accept));
    let action = ui.actions()[0].name;
    assert_eq!(
        ui.action_name(action),
        Some("pick_2"),
        "focus stays on the third slot"
    );
}

#[test]
fn a_reload_dresses_the_screen_in_its_size_class_and_keeps_the_state_of_the_copy_shown() {
    let dir = Scratch::new("classes");
    let hud = |title: &str| {
        format!(
            r#"{{"screen": "hud", "layer": "hud",
                "size_classes": [{{"name": "desk", "min_width": 1200}}, {{"name": "small"}}],
                "root": {{"box": {{"style": {{"size": ["100%", "100%"]}}, "children": [
                    {{"text": {{"id": "title", "text": "{title}", "style": {{"font_size": 30}},
                        "size_classes": {{"small": {{"style": {{"font_size": 60}}}}}}}}}},
                    {{"box": {{"visible": false, "size_classes": {{"small": {{"visible": true}}}},
                        "children": [{{"scroll": {{"id": "list", "style": {{"anchor": "top_left",
                            "left": 100, "top": 300, "size": [400, 200]}}, "children": [
                            {{"box": {{"id": "content", "style": {{"size": [400, 2000]}}}}}}]}}}}]}}}},
                    {{"box": {{"size_classes": {{"small": {{"visible": false}}}},
                        "children": [{{"scroll": {{"id": "list", "style": {{"anchor": "top_left",
                            "left": 600, "top": 300, "size": [400, 200]}}, "children": [
                            {{"box": {{"id": "content", "style": {{"size": [400, 2000]}}}}}}]}}}}]}}}}
                ]}}}}}}"#
        )
    };
    let path = dir.write("screens/hud.json", &hud("Title"));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    const SMALL: [u32; 2] = [800, 600];
    ui.layout(SMALL);
    assert_eq!(ui.size_class(screen), Some("small"));
    let title = ui.node(screen, "title").unwrap();
    assert!(ui.set_letter_spacing(title, 4.0));
    // The list written for this class: scroll it.
    let list = ui.node(screen, "list").unwrap();
    ui.input(UiInput::Pointer(ui.node_rect(list).unwrap().center()));
    assert!(ui.input(UiInput::Scroll(100.0)));
    ui.layout(SMALL);
    let content = |ui: &Ui| {
        ui.node_rect(ui.node(screen, "content").unwrap())
            .unwrap()
            .min
            .y
    };
    let scrolled = content(&ui);
    assert!(scrolled < ui.node_rect(list).unwrap().min.y, "it scrolled");

    dir.write("screens/hud.json", &hud("Heading"));
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    ui.layout(SMALL);
    assert_eq!(ui.size_class(screen), Some("small"));
    let info = ui.node_info(title).unwrap();
    assert_eq!(info.size_class.as_deref(), Some("small"));
    let style = |key| {
        let found = info.style.iter().find(|(k, _)| *k == key);
        found.map(|(_, value)| value.as_str())
    };
    assert_eq!(style("font_size"), Some("60"), "the class's font, spaced");
    assert_eq!(style("letter_spacing"), Some("4"));
    assert_eq!(
        ui.node(screen, "list"),
        Some(list),
        "the copy shown is the same node"
    );
    assert_eq!(content(&ui), scrolled, "and keeps its scroll offset");
}

#[test]
fn a_reload_that_hides_the_focused_copy_in_this_size_class_moves_focus_to_the_copy_shown() {
    let dir = Scratch::new("refocus");
    // The button is written twice, once in each box; a box takes its size class entry, if any.
    let hud = |first: &str, second: &str| {
        format!(
            r#"{{"screen": "hud", "layer": "hud", "default_focus": "ok",
                "size_classes": [{{"name": "desk", "min_width": 1200}}, {{"name": "small"}}],
                "root": {{"box": {{"style": {{"size": ["100%", "100%"]}}, "children": [
                    {{"box": {{{first} "children": [{{"button": {{"id": "ok", "text": "First",
                        "on": {{"activate": "first_ok"}}}}}}]}}}},
                    {{"box": {{{second} "children": [{{"button": {{"id": "ok", "text": "Second",
                        "on": {{"activate": "second_ok"}}}}}}]}}}}
                ]}}}}}}"#
        )
    };
    const HIDDEN: &str = r#""size_classes": {"small": {"visible": false}},"#;
    let accept = |ui: &mut Ui| {
        ui.clear_actions();
        ui.input(UiInput::Accept);
        ui.actions()
            .iter()
            .map(|action| ui.action_name(action.name).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let path = dir.write("screens/hud.json", &hud("", HIDDEN));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    const SMALL: [u32; 2] = [800, 600];
    ui.set_viewport(SMALL);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(SMALL);
    assert_eq!(ui.size_class(screen), Some("small"));
    assert_eq!(
        accept(&mut ui),
        ["first_ok"],
        "focus opens on the copy shown"
    );

    // The edit hides the focused copy in this class and shows the other. Focus is kept by id,
    // which would put it back on the copy now hidden.
    dir.write("screens/hud.json", &hud(HIDDEN, ""));
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    ui.layout(SMALL);
    assert_eq!(ui.size_class(screen), Some("small"));
    assert_eq!(accept(&mut ui), ["second_ok"], "focus is on the copy shown");
}

#[test]
fn a_reload_that_removes_the_focused_node_focuses_the_default_the_screen_kept() {
    let dir = Scratch::new("default-focus");
    let button = |id: &str| {
        format!(
            r#"{{"button": {{"id": "{id}", "text": "{id}", "on": {{"activate": "{id}_pressed"}}}}}}"#
        )
    };
    let hud = |default: &str, buttons: &[&str]| {
        let buttons: Vec<String> = buttons.iter().map(|id| button(id)).collect();
        format!(
            r#"{{"screen": "hud", "layer": "hud", "default_focus": "{default}",
                "root": {{"box": {{"children": [{}]}}}}}}"#,
            buttons.join(", ")
        )
    };
    let accept = |ui: &mut Ui| {
        ui.clear_actions();
        ui.input(UiInput::Accept);
        ui.actions()
            .iter()
            .map(|action| ui.action_name(action.name).unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let path = dir.write("screens/hud.json", &hud("first", &["first", "second"]));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    const SIZE: [u32; 2] = [800, 600];
    ui.set_viewport(SIZE);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(SIZE);
    assert_eq!(accept(&mut ui), ["first_pressed"]);
    let kept = ui.node(screen, "second").unwrap();
    ui.set_inspector(true);
    ui.inspect(Some(kept));

    // The focused button goes, and the default moves to one the screen had before: that
    // node keeps its old id, so the default focus has to follow it.
    dir.write("screens/hud.json", &hud("second", &["second"]));
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    ui.layout(SIZE);
    assert_eq!(accept(&mut ui), ["second_pressed"]);
    assert_eq!(ui.inspected(), Some(kept));
}

#[test]
fn a_theme_style_that_extends_another_takes_the_changed_base_on_reload() {
    let dir = Scratch::new("extends");
    let theme = dir.write(
        "theme.json",
        r#"{"styles": {"card": {"size": [100, 50]},
            "wide": {"extends": "$styles.card", "min_size": [200, "auto"]}}}"#,
    );
    let path = dir.write(
        "screens/hud.json",
        r#"{"screen": "hud", "layer": "hud", "root": {"box": {"children": [
            {"box": {"id": "plain", "style": "$styles.card"}},
            {"box": {"id": "wide", "style": "$styles.wide"}}]}}}"#,
    );
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(REFERENCE);
    let size = |ui: &Ui, name| ui.node_rect(ui.node(screen, name).unwrap()).unwrap().size;
    assert_eq!(size(&ui, "wide"), Vec2::new(200.0, 50.0));

    fs::write(
        &theme,
        r#"{"styles": {"card": {"size": [100, 80]},
            "wide": {"extends": "$styles.card", "min_size": [200, "auto"]}}}"#,
    )
    .unwrap();
    assert_eq!(ui.reload_files(&[&theme]).reloaded.len(), 1);
    ui.layout(REFERENCE);
    assert_eq!(size(&ui, "plain"), Vec2::new(100.0, 80.0));
    assert_eq!(size(&ui, "wide"), Vec2::new(200.0, 80.0), "through extends");
}

#[test]
fn the_inspector_names_the_for_pass_and_fragment_instance_a_node_came_from() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.screen_assets().set_count("slots", 3);
    ui.screen_assets()
        .load_fragment(
            "cell",
            &DataPath::from_bytes(
                "fragments/cell.json",
                &br#"{"params": {"name": null}, "root": {"box": {"id": "{name}",
                    "style": {"size": [80, 80]}, "children": [
                    {"text": {"id": "{name}_label", "text": "{name}"}}]}}}"#[..],
                0,
            ),
        )
        .unwrap();
    let hud = ui
        .load_screen(&DataPath::from_bytes(
            "screens/hud.json",
            &br#"{"screen": "hud", "layer": "hud", "root": {"box": {"children": [
                {"box": {"style": {"flex": "row"}, "children": [
                    {"for": {"index": "i", "count": "slots", "nodes": [
                        {"button": {"id": "slot_{i}", "style": {"size": [100, 50]}}}]}}]}},
                {"box": {"style": {"flex": "row"}, "children": [
                    {"for": {"index": "i", "count": 2, "nodes": [
                        {"fragment": "cell", "args": {"name": "cell_{i}"}}]}}]}}
            ]}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(hud);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    let centre = |ui: &Ui, name| ui.node_rect(ui.node(hud, name).unwrap()).unwrap().center();

    // A stamped button: picked by its own place, described by its template and pass.
    let slot = ui.node(hud, "slot_2").unwrap();
    assert_eq!(ui.pick(centre(&ui, "slot_2")), Some(slot));
    let info = ui.node_info(slot).unwrap();
    assert_eq!((info.name.as_str(), info.kind), ("slot_2", "button"));
    assert_eq!(info.file, "screens/hud.json");
    assert_eq!(
        info.pointer,
        "/root/box/children/0/box/children/0/for/nodes/0"
    );
    assert_eq!(info.via, "i=2");

    // A node inside a fragment instance with arguments: the fragment's file and the route.
    let cell = ui.node(hud, "cell_1").unwrap();
    let label = ui.node(hud, "cell_1_label").unwrap();
    assert_eq!(ui.pick(centre(&ui, "cell_1_label")), Some(label));
    let info = ui.node_info(label).unwrap();
    assert_eq!(info.file, "fragments/cell.json");
    assert_eq!(info.pointer, "/root/box/children/0");
    assert_eq!(info.via, "i=1 > cell");
    assert_eq!(info.parents[0], cell);

    // Pinned with the pointer, as a person would.
    ui.set_inspector(true);
    ui.input(UiInput::Pointer(centre(&ui, "slot_2")));
    ui.input(UiInput::Press);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert_eq!(ui.inspected(), Some(slot));
    let row = ui.node_info(slot).unwrap().parents[0];
    assert_eq!(
        ui.inspect_parent(),
        Some(row),
        "the box the for block sits in"
    );
}

#[test]
fn a_screen_renamed_in_its_file_loads_as_a_new_screen_and_shares_no_node_with_the_old_one() {
    let dir = Scratch::new("rename");
    let path = dir.write("screens/menu.json", MENU);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);
    ui.layout(REFERENCE);
    let go = ui.node(menu, "go").unwrap();
    let ids = ["list", "content", "name", "go"];
    let shared = |ui: &Ui, a: ScreenId, b: ScreenId| {
        ids.iter()
            .filter(|id| ui.node(a, id) == ui.node(b, id))
            .count()
    };
    let save = |screen: &str, label: &str| {
        let text = MENU
            .replace(r#""screen":"menu""#, &format!(r#""screen":"{screen}""#))
            .replace(r#""text":"Go""#, &format!(r#""text":"{label}""#));
        dir.write("screens/menu.json", &text);
    };

    // The file now holds a screen called "shop": a new screen, reported under its own name.
    save("shop", "Go");
    let report = ui.reload_files(&[&path]);
    assert_eq!(report.reloaded.len(), 1, "{:?}", report.reloaded);
    let (shop, name) = report.reloaded[0].clone();
    assert_eq!(name, "shop");
    assert_ne!(shop, menu);
    assert_eq!(
        shared(&ui, menu, shop),
        0,
        "no node reference in both screens"
    );
    assert_eq!(
        ui.node(menu, "go"),
        Some(go),
        "the old screen stays as it was"
    );

    // Saved again, only the new screen is rebuilt.
    save("shop", "Buy");
    assert_eq!(
        ui.reload_files(&[&path]).reloaded,
        [(shop, "shop".to_owned())]
    );

    // Named back, "menu" loads afresh from it, and nothing of "shop" comes with it.
    save("menu", "Go");
    assert_eq!(
        ui.reload_files(&[&path]).reloaded,
        [(menu, "menu".to_owned())]
    );
    ui.layout(REFERENCE);
    assert_eq!(shared(&ui, menu, shop), 0);

    // From then on a save keeps what happens on "menu", and no stale state comes back.
    let name = ui.node(menu, "name").unwrap();
    ui.focus(name);
    assert!(ui.edit(ImeEdit::Commit("Ash")));
    save("menu", "Start");
    assert_eq!(
        ui.reload_files(&[&path]).reloaded,
        [(menu, "menu".to_owned())]
    );
    ui.layout(REFERENCE);
    assert_eq!(ui.editing_node(), Some(name));
    assert_eq!(ui.edit_value().map(|(text, _)| text), Some("Ash"));
}

#[test]
fn a_handed_over_file_that_fails_keeps_its_error_until_it_reads_cleanly() {
    let dir = Scratch::new("still-broken");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let screen = |label: &str| {
        format!(
            r#"{{"screen":"a","layer":"hud","root":{{"box":{{"children":[
                {{"box":{{"id":"plain","style":{{"size":"$sizes.plain"}}}}}},
                {{"text":{{"id":"title","text":"{label}"}}}}]}}}}}}"#
        )
    };
    let path = dir.write("screens/a.json", &screen("Title"));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    let quads = ui.stats().quads;

    // The theme is saved with a typo: the screen fails, and so does the UI's own copy.
    fs::write(&theme, "{").unwrap();
    let report = ui.reload_files(&[&theme]);
    assert_eq!(names(&report.failed), ["(ui assets)", "a"]);

    // The screen's own file is saved; the theme is still broken, so is the screen.
    dir.write("screens/a.json", &screen("Heading"));
    let report = ui.reload_files(&[&path]);
    assert!(report.reloaded.is_empty(), "{:?}", report.reloaded);
    assert_eq!(names(&report.failed), ["(ui assets)", "a"]);
    assert_eq!(names(ui.reload_errors()), names(&report.failed));
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert!(ui.stats().quads > quads, "the notice stays");

    // Mended, the theme and the screen's change both show and the error goes.
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    assert_eq!(ui.reload_files(&[&theme]).reloaded, [(a, "a".to_owned())]);
    assert!(ui.reload_errors().is_empty());
    ui.layout(REFERENCE);
    let plain = ui.node(a, "plain").unwrap();
    assert_eq!(ui.node_rect(plain).unwrap().size, Vec2::new(80.0, 60.0));
    assert!(ui.node(a, "title").is_some());
}

#[test]
fn a_theme_only_the_ui_holds_is_read_again_when_it_changes() {
    let dir = Scratch::new("own-theme");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();

    // No screen is loaded yet when the theme is saved.
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    ui.file_changed(&theme, 1.0);
    assert!(ui.reload_settled(2.0).is_empty(), "no screen to rebuild");

    let b = ui
        .load_screen(&DataPath::from_bytes(
            "b.json",
            &br#"{"screen":"b","layer":"menu","root":{"box":{"id":"plain","style":{"size":"$sizes.plain"}}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(b);
    ui.layout(REFERENCE);
    let plain = ui.node(b, "plain").unwrap();
    assert_eq!(ui.node_rect(plain).unwrap().size, Vec2::new(80.0, 60.0));
}

#[test]
fn while_a_screen_is_broken_only_a_json_file_tries_it_again() {
    let dir = Scratch::new("retry");
    let path = dir.write("screens/menu.json", MENU);
    let swap = dir.write("screens/.menu.json.swp", "editor state");
    let fragment = dir.write("fragments/unused.json", r#"{"root":{"box":{}}}"#);
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let menu = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(menu);
    fs::write(&path, "{").unwrap();
    assert_eq!(ui.reload_files(&[&path]).failed.len(), 1);

    // An editor's swap file, a log: no retry, no warning again.
    ui.file_changed(&swap, 10.0);
    assert!(ui.reload_settled(11.0).is_empty());

    // The extension in any case.
    let upper = dir.write("fragments/Upper.JSON", r#"{"root":{"box":{}}}"#);
    ui.file_changed(&upper, 15.0);
    assert_eq!(ui.reload_settled(16.0).failed.len(), 1);

    // Any UI data file might be what mends it.
    ui.file_changed(&fragment, 20.0);
    assert_eq!(ui.reload_settled(21.0).failed.len(), 1);
}

#[test]
fn while_the_inspector_is_on_every_press_belongs_to_the_ui() {
    let (mut ui, _) = picking_fixture();
    let empty = Vec2::new(2000.0, 1200.0);
    assert!(!ui.captures_pointer(empty));
    ui.set_inspector(true);
    assert!(
        ui.captures_pointer(empty),
        "a press anywhere goes to the inspector"
    );
    ui.input(UiInput::Pointer(empty));
    assert!(ui.input(UiInput::Press));
    assert!(
        ui.pointer_captured(),
        "a game asking after the press sees it taken"
    );
    assert!(ui.input(UiInput::Release));
    assert!(ui.pointer_captured());

    ui.set_inspector(false);
    assert!(!ui.captures_pointer(empty));
    assert!(!ui.pointer_captured());
}

#[test]
fn with_the_inspector_on_menu_dispatch_reports_pointer_moves_as_it_does_with_it_off() {
    let (mut ui, hud) = picking_fixture();
    let buy = ui.node_rect(ui.node(hud, "buy").unwrap()).unwrap().center();
    let nothing = Vec2::new(2000.0, 1200.0);
    let mut input = Input::default();
    input
        .load_actions(&DataPath::from_bytes(
            "actions.json",
            &br#"{"contexts":{"menu":{"actions":{
                "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]}
            }}}}"#[..],
            0,
        ))
        .unwrap();
    let menu = MenuActions::new(&input);
    let pointer = input.action("ui_pointer");
    // One frame: the pointer at `at`, and the button pressed or released when `held` says.
    let mut dispatch = |ui: &mut Ui, at: Option<Vec2>, held: Option<bool>| {
        input.set_cursor_pixels(at);
        input.sample(FrameTime::default());
        if let Some(held) = held {
            input.set_action(pointer, held, Vec2::ZERO);
        }
        menu.dispatch(&input, ui)
    };
    for inspector in [false, true] {
        ui.set_inspector(inspector);
        assert!(
            !dispatch(&mut ui, Some(nothing), None),
            "over nothing, inspector {inspector}"
        );
        assert!(
            dispatch(&mut ui, Some(buy), None),
            "over a button, inspector {inspector}"
        );
        assert!(
            !dispatch(&mut ui, None, None),
            "gone, inspector {inspector}"
        );
    }

    // With the inspector on, a press and its release over nothing are the UI's.
    assert!(dispatch(&mut ui, Some(nothing), Some(true)), "the press");
    assert!(ui.pointer_captured());
    assert!(dispatch(&mut ui, Some(nothing), Some(false)), "the release");
    assert!(
        !dispatch(&mut ui, Some(nothing), None),
        "and after it, a move over nothing again reads as off the UI"
    );
}

/// A screen with something of each kind the game can set state on in code.
const KEPT: &str = r#"{"screen":"kept","layer":"menu","root":{"box":{"style":{"size":["100%","100%"]},"children":[
    {"text":{"id":"title","text":"Title","style":{"anchor":"top_left","left":100,"top":40}}},
    {"image":{"id":"art","image":"diagonal","style":{"anchor":"top_left","left":100,"top":100,"size":[200,200]}}},
    {"box":{"id":"frame","style":{"anchor":"top_left","left":400,"top":100,"size":[200,200]}}},
    {"slider":{"id":"volume","on":{"change":"volume"},
        "style":{"anchor":"top_left","left":100,"top":400,"size":[300,40]}}}
]}}}"#;

/// `KEPT` loaded from a file under live reload, pushed and composed.
fn kept(name: &str) -> (Scratch, PathBuf, Ui, ScreenId) {
    let dir = Scratch::new(name);
    let path = dir.write("screens/kept.json", KEPT);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.register_image("diagonal", [32, 32], &[255; 32 * 32 * 4])
        .unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    frame(&mut ui, 0.0);
    (dir, path, ui, screen)
}

/// Saves `KEPT` with `from` replaced by `to`, reloads it and composes at `now`.
fn resave(dir: &Scratch, path: &Path, ui: &mut Ui, screen: ScreenId, (from, to): (&str, &str)) {
    dir.write("screens/kept.json", &KEPT.replace(from, to));
    let report = ui.reload_files(&[path]);
    assert_eq!(
        report.reloaded,
        [(screen, "kept".to_owned())],
        "{:?}",
        report.failed
    );
}

const RETITLE: (&str, &str) = (r#""text":"Title""#, r#""text":"Heading""#);

fn style(ui: &Ui, screen: ScreenId, id: &str, key: &str) -> Option<String> {
    let info = ui.node_info(ui.node(screen, id).unwrap()).unwrap();
    info.style
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, value)| value)
}

#[test]
fn a_reload_keeps_a_mask_the_game_set() {
    let (dir, path, mut ui, screen) = kept("mask");
    assert!(ui.set_mask(ui.node(screen, "frame").unwrap(), Some("diagonal")));
    resave(&dir, &path, &mut ui, screen, RETITLE);
    frame(&mut ui, 0.0);
    let frame_node = ui.node(screen, "frame").unwrap();
    assert_eq!(
        ui.node_info(frame_node).unwrap().mask.as_deref(),
        Some("diagonal")
    );
}

#[test]
fn a_reload_keeps_a_modal_exiting_until_its_original_deadline() {
    let dir = Scratch::new("exit");
    let source = r#"{"screen":"notice","layer":"modal","default_focus":"ok",
        "exit":{"fade":true,"duration":1,"input":"allow"},
        "root":{"button":{"id":"ok","style":{"size":[200,60]}}}}"#;
    let path = dir.write("screens/notice.json", source);
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let modal = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(modal);
    frame(&mut ui, 2.);
    ui.pop(LayerName::Modal);
    frame(&mut ui, 2.5);
    dir.write("screens/notice.json", &source.replace("200", "240"));
    assert_eq!(
        ui.reload_files(&[&path]).reloaded,
        [(modal, "notice".to_owned())]
    );
    frame(&mut ui, 2.5);
    let ok = ui.node(modal, "ok").unwrap();
    assert!((ui.node_info(ok).unwrap().opacity - 0.5).abs() < 1e-3);
    assert_eq!(ui.top(LayerName::Modal), None);
    assert!(!ui.transition_done(modal));
    frame(&mut ui, 3.);
    assert!(ui.transition_done(modal));
    assert!(ui.node_rect(ok).is_none());
    assert_eq!(ui.top(LayerName::Modal), None);
}

#[test]
fn a_reload_keeps_a_tween_where_it_was() {
    let (dir, path, mut ui, screen) = kept("tween");
    let faded = Motion {
        opacity: 0.0,
        ..Motion::default()
    };
    assert!(ui.tween(
        ui.node(screen, "title").unwrap(),
        faded,
        2.0,
        Easing::Linear
    ));
    frame(&mut ui, 1.0);
    let opacity = |ui: &Ui| {
        ui.node_info(ui.node(screen, "title").unwrap())
            .unwrap()
            .opacity
    };
    assert!((opacity(&ui) - 0.5).abs() < 1e-3, "{}", opacity(&ui));
    resave(&dir, &path, &mut ui, screen, RETITLE);
    frame(&mut ui, 1.0);
    assert!((opacity(&ui) - 0.5).abs() < 1e-3, "{}", opacity(&ui));
}

#[test]
fn a_reload_keeps_image_tiling_the_game_set() {
    let (dir, path, mut ui, screen) = kept("tile");
    assert!(ui.set_image_tile(ui.node(screen, "art").unwrap(), Some(2.0)));
    resave(&dir, &path, &mut ui, screen, RETITLE);
    frame(&mut ui, 0.0);
    assert_eq!(
        style(&ui, screen, "art", "tile_scale").as_deref(),
        Some("2")
    );
}

#[test]
fn a_reload_keeps_multiply_blending_the_game_set() {
    let (dir, path, mut ui, screen) = kept("multiply");
    assert!(ui.set_image_multiply(ui.node(screen, "art").unwrap(), true));
    resave(&dir, &path, &mut ui, screen, RETITLE);
    frame(&mut ui, 0.0);
    assert_eq!(
        style(&ui, screen, "art", "blend").as_deref(),
        Some("multiply")
    );
}

/// Nudges the focused slider right and returns the value it reports.
fn nudge(ui: &mut Ui) -> f32 {
    ui.clear_actions();
    assert!(ui.input(UiInput::Move(Direction::Right)));
    ui.actions()[0].value.unwrap()
}

#[test]
fn a_reload_keeps_the_value_of_a_slider_bound_to_nothing() {
    let (dir, path, mut ui, screen) = kept("slider");
    ui.focus(ui.node(screen, "volume").unwrap());
    nudge(&mut ui);
    assert!((nudge(&mut ui) - 0.1).abs() < 1e-4);
    resave(&dir, &path, &mut ui, screen, RETITLE);
    frame(&mut ui, 0.0);
    ui.focus(ui.node(screen, "volume").unwrap());
    let value = nudge(&mut ui);
    assert!((value - 0.15).abs() < 1e-4, "{value}");
}

#[test]
fn a_value_carries_across_a_reload_only_to_a_widget_of_the_same_kind() {
    let (dir, path, mut ui, screen) = kept("kind");
    ui.focus(ui.node(screen, "volume").unwrap());
    for _ in 0..14 {
        nudge(&mut ui);
    }
    assert!((nudge(&mut ui) - 0.75).abs() < 1e-4);

    // The slider becomes a toggle bound to nothing: it starts off.
    resave(
        &dir,
        &path,
        &mut ui,
        screen,
        (r#"{"slider":{"id":"volume""#, r#"{"toggle":{"id":"volume""#),
    );
    frame(&mut ui, 0.0);
    ui.focus(ui.node(screen, "volume").unwrap());
    ui.clear_actions();
    assert!(ui.input(UiInput::Accept));
    assert_eq!(
        ui.actions()[0].value,
        Some(1.0),
        "off, so a press turns it on"
    );
}

#[test]
fn a_file_renamed_to_a_screen_another_file_provides_is_refused_and_both_screens_stay() {
    let dir = Scratch::new("claimed");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let screen = |name: &str, layer: &str| {
        format!(
            r#"{{"screen":"{name}","layer":"{layer}","root":{{"box":{{"children":[
                {{"box":{{"id":"plain","style":{{"size":"$sizes.plain"}}}}}}]}}}}}}"#
        )
    };
    let a_file = dir.write("screens/a.json", &screen("a", "hud"));
    let c_file = dir.write("screens/c.json", &screen("c", "menu"));
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    let a = ui.load_screen(&DataPath::new(&a_file)).unwrap();
    let c = ui.load_screen(&DataPath::new(&c_file)).unwrap();
    ui.push(a);
    ui.push(c);
    ui.layout(REFERENCE);
    let a_plain = ui.node(a, "plain").unwrap();
    let c_plain = ui.node(c, "plain").unwrap();
    let size = |ui: &Ui, node| ui.node_rect(node).unwrap().size;

    // a.json is saved naming screen "c", in the same save as the theme both screens read.
    dir.write("screens/a.json", &screen("c", "hud"));
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    let report = ui.reload_files(&[&a_file, &theme]);
    assert_eq!(
        report.reloaded,
        [(c, "c".to_owned())],
        "c once, from c.json"
    );
    assert_eq!(names(&report.failed), ["a"]);
    let error = &report.failed[0].1;
    assert!(
        error.contains("a.json") && error.contains("c.json"),
        "{error}"
    );
    assert_eq!(names(ui.reload_errors()), ["a"]);
    ui.layout(REFERENCE);
    assert_eq!(ui.node(a, "plain"), Some(a_plain), "a keeps its tree");
    assert_eq!(size(&ui, a_plain), Vec2::new(50.0, 50.0));
    assert_eq!(ui.node(c, "plain"), Some(c_plain), "c keeps its nodes");
    assert_eq!(size(&ui, c_plain), Vec2::new(80.0, 60.0));

    // c.json still provides c.
    dir.write("screens/c.json", &screen("c", "menu"));
    assert_eq!(ui.reload_files(&[&c_file]).reloaded, [(c, "c".to_owned())]);
    assert_eq!(ui.node(c, "plain"), Some(c_plain));

    // a.json named back: a reloads and the error goes.
    dir.write("screens/a.json", &screen("a", "hud"));
    assert_eq!(ui.reload_files(&[&a_file]).reloaded, [(a, "a".to_owned())]);
    assert!(ui.reload_errors().is_empty());
    assert_eq!(ui.node(a, "plain"), Some(a_plain));
}

#[test]
fn a_select_keeps_its_choice_only_while_the_choice_is_still_there() {
    let dir = Scratch::new("select");
    let screen = |options: &str| {
        format!(
            r#"{{"screen":"s","layer":"menu","root":{{"box":{{"children":[
                {{"select":{{"id":"mode","options":[{options}],"on":{{"change":"mode"}},
                    "style":{{"size":[200,40]}}}}}}]}}}}}}"#
        )
    };
    let path = dir.write("screens/s.json", &screen(r#""a","b","c","d""#));
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let s = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(s);
    // Saves the options, reloads, and returns the option a press moves to.
    let save = |ui: &mut Ui, options: &str| {
        dir.write("screens/s.json", &screen(options));
        assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    };
    let next = |ui: &mut Ui| {
        ui.layout(REFERENCE);
        ui.focus(ui.node(s, "mode").unwrap());
        ui.clear_actions();
        assert!(ui.input(UiInput::Accept));
        ui.actions()[0].value.unwrap()
    };
    assert_eq!(
        [next(&mut ui), next(&mut ui), next(&mut ui)],
        [1.0, 2.0, 3.0]
    );

    // The fourth option goes: the select starts again at the first.
    save(&mut ui, r#""a","b""#);
    assert_eq!(next(&mut ui), 1.0);

    // One more option: the second is still there, so it stays chosen.
    save(&mut ui, r#""a","b","c""#);
    assert_eq!(next(&mut ui), 2.0);
}

#[test]
fn a_handed_over_file_that_failed_and_was_deleted_stays_an_error() {
    let dir = Scratch::new("deleted");
    fs::create_dir_all(dir.0.join("shared")).unwrap();
    let look = dir.write("shared/look.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let screen = |label: &str| {
        format!(
            r#"{{"screen":"a","layer":"hud","root":{{"box":{{"children":[
                {{"box":{{"id":"plain","style":{{"size":"$sizes.plain"}}}}}},
                {{"text":{{"id":"title","text":"{label}"}}}}]}}}}}}"#
        )
    };
    let path = dir.write("screens/a.json", &screen("Title"));
    let mut ui = Ui::default();
    ui.set_live_reload(true);
    // Handed over by a path that climbs out of the screens folder.
    let climbing = dir.0.join("screens/../shared/look.json");
    ui.screen_assets()
        .load_theme(&DataPath::new(&climbing))
        .unwrap();
    let a = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(a);

    fs::write(&look, "{").unwrap();
    assert!(names(&ui.reload_files(&[&look]).failed).contains(&"a"));
    fs::remove_file(&look).unwrap();

    // An unrelated save: the theme is still missing, so the screen still fails.
    dir.write("screens/a.json", &screen("Heading"));
    let report = ui.reload_files(&[&path]);
    assert!(report.reloaded.is_empty(), "{:?}", report.reloaded);
    assert!(names(ui.reload_errors()).contains(&"a"));
}

#[test]
fn a_broken_file_only_the_ui_holds_shows_as_ui_assets_until_it_reads_cleanly() {
    let dir = Scratch::new("ui-assets");
    let theme = dir.write("theme.json", r#"{"sizes":{"plain":[50,50]}}"#);
    let other = dir.write("screens/other.json", "{}");
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    ui.screen_assets()
        .load_theme(&DataPath::new(&theme))
        .unwrap();
    ui.compose(REFERENCE, Mat4::IDENTITY);
    let quads = ui.stats().quads;

    fs::write(&theme, "{").unwrap();
    ui.file_changed(&theme, 1.0);
    let report = ui.reload_settled(2.0);
    assert_eq!(names(&report.failed), ["(ui assets)"]);
    assert!(
        report.failed[0].1.contains("theme.json"),
        "{:?}",
        report.failed
    );
    assert_eq!(ui.reload_errors(), &report.failed[..]);
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert!(ui.stats().quads > quads, "the notice shows");

    // Another JSON file saved: the theme is read again and still fails.
    ui.file_changed(&other, 3.0);
    assert_eq!(names(&ui.reload_settled(4.0).failed), ["(ui assets)"]);

    // Mended: the error and the notice go.
    fs::write(&theme, r#"{"sizes":{"plain":[80,60]}}"#).unwrap();
    ui.file_changed(&theme, 5.0);
    assert!(ui.reload_settled(6.0).is_empty());
    assert!(ui.reload_errors().is_empty());
    ui.compose(REFERENCE, Mat4::IDENTITY);
    assert_eq!(ui.stats().quads, quads, "the notice is gone");
}

#[test]
fn reload_adds_and_removes_text_layers() {
    let dir = Scratch::new("text-looks");
    let plain = r#"{"screen":"hud","layer":"hud","root":{"text":{"text":"H","style":{}}}}"#;
    let path = dir.write("screens/hud.json", plain);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    frame(&mut ui, 0.);
    assert_eq!(ui.stats().quads, 1);

    let styled = plain.replace(
        "{}",
        r#"{"text_shadow":{"colour":[0,0,0],"softness":3},
        "text_glow":{"colour":[1,1,1],"radius":6},
        "text_gradient":{"top":[1,0,0],"bottom":[0,1,0]}}"#,
    );
    dir.write("screens/hud.json", &styled);
    assert!(ui.reload_files(&[&path]).failed.is_empty());
    frame(&mut ui, 1.);
    assert_eq!(ui.stats().quads, 3);
    dir.write("screens/hud.json", plain);
    assert!(ui.reload_files(&[&path]).failed.is_empty());
    frame(&mut ui, 2.);
    assert_eq!(ui.stats().quads, 1);
}

#[test]
fn a_hud_override_fixes_truncation_and_survives_save_undo_and_reload() {
    use serde_json::json;
    let dir = Scratch::new("hud-edit");
    let template = r#"{"root":{"text":{"id":"title","text":"Expedition status","style":{"font_size":36,"overflow":"ellipsis"}}}}"#;
    let fragment = dir.write("fragments/heading.json", template);
    let source = r#"{
  "screen":"hud", "layer":"menu", "no_truncation":true, "fragments":["heading"],
  "root":{"box":{"children":[
    {"fragment":"heading", "style":{"size":[64, 80], "padding":0.0}},
    {"text_input":{"id":"name","style":{"size":[300,60]}}}
  ]}}
}
"#;
    let path = dir.write("screens/hud.json", source);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    frame(&mut ui, 0.);
    let title = ui.node(screen, "title").unwrap();
    let name = ui.node(screen, "name").unwrap();
    ui.focus(name);
    ui.edit(ImeEdit::Commit("Ada"));
    ui.edit(ImeEdit::Move {
        direction: Direction::Left,
        extend: true,
    });
    ui.set_inspector(true);
    ui.inspect(Some(title));
    assert!(ui.text_violations().any(|v| v.truncated));
    assert!(ui.edit_hud(title, "anchor", json!("bogus")).is_err());
    ui.edit_hud(title, "size", json!([600, 80])).unwrap();
    frame(&mut ui, 1.);
    assert_eq!(ui.text_violations().count(), 0);
    assert_eq!(fs::read_to_string(&path).unwrap(), source);
    ui.save_hud(screen).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        source.replace("[64,", "[600,")
    );
    assert_eq!(fs::read_to_string(fragment).unwrap(), template);
    ui.undo_hud(screen).unwrap();
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    frame(&mut ui, 2.);
    assert!(ui.text_metrics(title).unwrap().truncated);
    ui.redo_hud(screen).unwrap();
    assert_eq!(ui.reload_files(&[&path]).reloaded.len(), 1);
    frame(&mut ui, 3.);
    assert_eq!(ui.inspected(), Some(title));
    assert_eq!(ui.edit_value(), Some(("Ada", 2..3)));
    assert!(!ui.text_metrics(title).unwrap().truncated);
    dir.write("screens/hud.json", source);
    assert!(ui.save_hud(screen).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn a_new_override_only_changes_the_selected_placement() {
    let dir = Scratch::new("placement");
    dir.write(
        "fragments/badge.json",
        r#"{"root":{"text":{"text":"Original"}}}"#,
    );
    let source = r#"{"screen":"hud","layer":"hud","fragments":["badge"],"root":{"box":{"children":[
    {"fragment":"badge","id":"a"},
    {"fragment":"badge","id":"b"}
]}}}"#;
    let path = dir.write("screens/hud.json", source);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    ui.layout(REFERENCE);
    let b = ui.node(screen, "b").unwrap();
    ui.edit_hud(b, "font_size", 42.into()).unwrap();
    ui.save_hud(screen).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        source.replace(r#""b"}"#, r#""b", "style": {"font_size":42}}"#)
    );
    ui.undo_hud(screen).unwrap();
    ui.save_hud(screen).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn panel_clicks_edit_literal_fields_without_typing_into_the_focused_input() {
    let dir = Scratch::new("panel");
    dir.write(
        "theme.json",
        r#"{"ink":[255,255,255],"gold":[255,180,0],"badge":{"size":[180,80]}}"#,
    );
    let path = dir.write(
        "screens/menu.json",
        r#"{"screen":"menu","layer":"menu","root":{"box":{"children":[
        {"button":{"id":"badge","label":"Badge","style":"$badge","colour":"$ink"}},
        {"text_input":{"id":"name","style":{"size":[300,60]}}}
    ]}}}"#,
    );
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    frame(&mut ui, 0.);
    let badge = ui.node(screen, "badge").unwrap();
    ui.focus(ui.node(screen, "name").unwrap());
    ui.edit(ImeEdit::Commit("Ada"));
    ui.set_inspector(true);
    ui.inspect(Some(badge));
    frame(&mut ui, 1.);
    // Right panel, 10 px outer and inner margins, 20 px line height.
    let click = |ui: &mut Ui, row: u32| {
        ui.input(UiInput::Pointer(Vec2::new(2520., 30. + 20. * row as f32)));
        assert!(ui.input(UiInput::Press));
        ui.input(UiInput::Release);
    };
    click(&mut ui, 5);
    ui.edit(ImeEdit::Preedit("draft", Some(2)));
    frame(&mut ui, 1.1);
    let caret = ui.caret_rect().unwrap();
    assert!(
        caret.min.x > 1800. && (119. ..121.).contains(&caret.min.y),
        "{caret:?}"
    );
    ui.edit(ImeEdit::Commit("discard"));
    ui.input(UiInput::Back);
    assert_eq!(ui.edit_value(), Some(("Ada", 3..3)));
    for (row, text) in [
        (1, "[300,80]"),
        (2, "8"),
        (3, "top_left"),
        (4, "30"),
        (5, "Rank"),
        (6, "[1, 0.5, 0, 1]"),
        (6, "$gold"),
    ] {
        click(&mut ui, row);
        assert_eq!(ui.edit_value(), Some(("", 0..0)));
        ui.edit(ImeEdit::Commit(text));
        assert!(ui.input(UiInput::Accept));
        frame(&mut ui, 2. + f64::from(row));
        assert_eq!(ui.edit_value(), Some(("Ada", 3..3)));
    }
    click(&mut ui, 7);
    frame(&mut ui, 9.);
    click(&mut ui, 8);
    frame(&mut ui, 10.);
    click(&mut ui, 9);
    let doc: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    let badge = &doc["root"]["box"]["children"][0]["button"];
    assert_eq!(badge["colour"], "$gold");
    assert_eq!(badge["label"], "Rank");
    assert_eq!(
        badge["style"],
        serde_json::json!({"extends":"$badge","size":[300,80],"padding":8,"anchor":"top_left","font_size":30})
    );
    click(&mut ui, 5);
    ui.set_live_reload(false);
    assert_eq!(ui.edit_value(), Some(("Ada", 3..3)));
    ui.edit(ImeEdit::Commit("!"));
    assert_eq!(ui.edit_value(), Some(("Ada!", 4..4)));
}

#[test]
fn hud_edit_targets_the_visible_class_and_preserves_the_base() {
    let dir = Scratch::new("class-edit");
    let original = r#"{"screen":"hud","layer":"hud","size_classes":[{"name":"wide","min_width":800}],
    "root":{"text":{"id":"title","text":"Score","style":{"size":[100,80]},
        "size_classes":{"wide":{"style":{"size":[200,80]}}}}}}"#;
    let path = dir.write("screens/hud.json", original);
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    ui.set_live_reload(true);
    let screen = ui.load_screen(&DataPath::new(&path)).unwrap();
    ui.push(screen);
    frame(&mut ui, 0.);
    let title = ui.node(screen, "title").unwrap();
    ui.set_inspector(true);
    ui.inspect(Some(title));
    frame(&mut ui, 1.);
    ui.input(UiInput::Pointer(Vec2::new(2520., 50.)));
    ui.input(UiInput::Press);
    ui.input(UiInput::Release);
    ui.edit(ImeEdit::Preedit("[300,80]", Some(3)));
    frame(&mut ui, 2.);
    assert!(ui.caret_rect().unwrap().min.x > 1800.);
    ui.edit(ImeEdit::Commit("[300,80]"));
    ui.input(UiInput::Accept);
    frame(&mut ui, 3.);
    assert_eq!(ui.node_rect(title).unwrap().size.x, 300.);
    ui.save_hud(screen).unwrap();
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        original.replace("[200,", "[300,")
    );
    ui.layout([480, 640]);
    assert_eq!(ui.size_class(screen), None);
    ui.undo_hud(screen).unwrap();
    frame(&mut ui, 4.);
    assert_eq!(ui.node_rect(title).unwrap().size.x, 200.);
}

#[test]
fn editing_a_list_item_survives_blur_recycling_and_reordering() {
    let mut ui = Ui::default();
    ui.load_font(&font()).unwrap();
    let items = ui.model().declare("items", Kind::List);
    ui.declare_item_field("items", "label", Kind::Text);
    ui.model().set_len(items, 40);
    for i in 0..40 {
        let mut row = ui.model().item(items, i);
        row.set_key(i as u64);
        let label = row.declare("label", Kind::Text);
        row.set_text(label, &format!("row{i}"));
    }
    let screen = ui
        .load_screen(&DataPath::from_bytes(
            "rows.json",
            &br#"{
        "screen":"rows","layer":"menu","root":{"list":{"id":"rows","bind":"items",
        "row_height":50,"style":{"size":[300,100],"anchor":"top_left"},
        "item":{"box":{"children":[{"text_input":{"id":"label","bind":"label","on":{"change":"rename"},
        "style":{"size":[300,50]}}}]}}}}}"#[..],
            0,
        ))
        .unwrap();
    ui.push(screen);
    ui.layout(REFERENCE);
    let origin = ui.node_rect(ui.node(screen, "rows").unwrap()).unwrap().min;
    let at = |y| origin + Vec2::new(20., y);
    let first = ui.hit(at(20.)).unwrap();
    ui.focus(first);
    assert!(ui.edit(ImeEdit::SelectAll));
    assert!(ui.edit(ImeEdit::Commit("edited")));
    ui.focus(ui.hit(at(70.)).unwrap());
    ui.layout(REFERENCE);
    ui.focus(first);
    assert_eq!(ui.edit_value().unwrap().0, "edited");
    ui.input(UiInput::Pointer(at(20.)));
    assert!(ui.input(UiInput::Scroll(800.)));
    ui.layout(REFERENCE);
    assert!(ui.node_rect(first).is_none());
    assert!(ui.model().swap_items(items, 0, 1));
    assert!(ui.input(UiInput::Scroll(-800.)));
    ui.layout(REFERENCE);
    ui.focus(ui.hit(at(70.)).unwrap());
    assert_eq!(ui.edit_value().unwrap().0, "edited");
    assert!(ui.model().swap_items(items, 0, 1));
    ui.clear_actions();
    ui.edit(ImeEdit::Commit("!"));
    assert_eq!(ui.actions()[0].index, Some(0));
    let mut row = ui.model().item(items, 0);
    let label = row.declare("label", Kind::Text);
    assert_eq!(row.text(label), Some("edited!"));
    ui.clear_actions();
    ui.model().set_len(items, 0);
    ui.edit(ImeEdit::Commit("?"));
    assert!(ui.actions().is_empty());
}
