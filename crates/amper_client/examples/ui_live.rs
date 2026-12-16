//! A HUD worked on live: it is read from JSON files on disk, rebuilds when one of them is
//! saved, and F2 turns the UI inspector on and off.
//!
//! Run it with `cargo run -p amper_client --features dev --example ui_live`, then edit
//! `examples/assets/ui_live.screen.json`, or the theme or fragment beside it, and save. A
//! file that does not parse leaves the HUD as it was and shows the error until the next good
//! save. With the inspector on, point at any node to see what it is made of and click to pin
//! it; click a parent's line in the panel to pin the parent.
//!
//! `--screenshot <file.png>` renders one frame headlessly with the inspector on, the title pinned.
//! Add --after to preview a wider title without writing the source.

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
    input::ActionId,
    ui::{Kind, MenuActions, ScreenId, UiInput},
};
use std::path::{Path, PathBuf};

const FONT: &[u8] = include_bytes!("assets/Inter-Regular.ttf");

/// The pointer and Enter drive the HUD; F2 is this game's inspector key. The engine binds
/// no key to the inspector: a game picks its own.
const ACTIONS: &[u8] = br#"{"contexts":{"menu":{"actions":{
    "ui_pointer":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"MouseLeft"}]},
    "ui_back":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Escape"}]},
    "ui_accept":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"Enter"}]},
    "inspect":{"kind":"button","bindings":[{"device":"keyboard_mouse","control":"F2"}]}
}}}}"#;

fn main() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--screenshot")) {
        let Some(path) = args.next() else {
            eprintln!("usage: ui_live --screenshot <file.png>");
            std::process::exit(2);
        };
        if let Err(error) = screenshot(Path::new(&path)) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    app::run(config(), |cx| Live::new(cx, false));
}

fn config() -> AppConfig {
    AppConfig {
        title: "Amper Live UI",
        settings_key: "amper-ui-live",
        ..AppConfig::default()
    }
}

/// The directory the HUD's files are read from.
fn data() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/assets")
}

struct Live {
    menu: MenuActions,
    inspect: ActionId,
    screen: ScreenId,
    /// `--screenshot`: frames shown so far, while the inspector is scripted instead of driven
    /// by the mouse.
    scripted: Option<u32>,
}

impl Live {
    fn new(cx: &mut InitCx<'_>, scripted: bool) -> Result<Self, Error> {
        cx.input
            .load_actions(&DataPath::from_bytes("actions.json", ACTIONS, 0))?;
        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", FONT, 0))?;
        let model = cx.ui.model();
        let health = model.declare("health", Kind::Float);
        model.set_f32(health, 0.72);
        let gold = model.declare("gold", Kind::Text);
        model.set_text(gold, "1,240");
        let quest = model.declare("quest", Kind::Text);
        model.set_text(quest, "Reach the north gate");

        // Live reload goes on before anything is loaded, so the UI records every file the
        // screen reads. This game hands the UI its theme and fragment itself; a screen can
        // also find `theme.json` and `fragments/` beside its `screens/` directory.
        let dir = data();
        #[cfg(not(target_arch = "wasm32"))]
        if scripted {
            cx.ui.set_live_reload(true);
        } else {
            cx.watch_ui(&dir)?;
        }
        let assets = cx.ui.screen_assets();
        assets.load_theme(&DataPath::new(dir.join("ui_live.theme.json")))?;
        assets.load_fragment("gold", &DataPath::new(dir.join("ui_live.fragment.json")))?;
        assets.load_fragment("heading", &DataPath::new(dir.join("ui_live.heading.json")))?;
        let screen = cx
            .ui
            .load_screen(&DataPath::new(dir.join("ui_live.screen.json")))?;
        cx.ui.push(screen);
        cx.render.set_clear_color([0.07, 0.10, 0.14, 1.0]);
        Ok(Self {
            menu: MenuActions::new(cx.input),
            inspect: cx.input.action("inspect"),
            screen,
            scripted: scripted.then_some(0),
        })
    }

    /// For the screenshot: the inspector on, the title pinned and the pointer on the bar.
    fn script(&mut self, frame: u32, cx: &mut UiCx<'_>) {
        cx.ui.set_inspector(true);
        if frame == 2 {
            let title = cx.ui.node(self.screen, "title").unwrap();
            cx.ui.inspect(Some(title));
            #[cfg(not(target_arch = "wasm32"))]
            if std::env::args_os().any(|arg| arg == "--after") {
                cx.ui
                    .edit_hud(title, "size", serde_json::json!([696, 80]))
                    .unwrap();
            }
        }
        let health = cx.ui.node(self.screen, "health");
        if let Some(bar) = health.and_then(|bar| cx.ui.node_rect(bar)) {
            cx.ui.input(UiInput::Pointer(bar.center()));
        }
    }
}

impl Game for Live {
    fn simulate(&mut self, _: &mut SimCx<'_>) {}

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, cx: &mut UiCx<'_>) {
        if let Some(frame) = &mut self.scripted {
            *frame += 1;
            let frame = *frame;
            self.script(frame, cx);
            return;
        }
        if cx.input.state().get(self.inspect).edges.pressed > 0 {
            let on = !cx.ui.inspector();
            cx.ui.set_inspector(on);
        }
        cx.ui.clear_actions();
        self.menu.dispatch(cx.input, cx.ui);
    }
}

/// Renders a few frames headlessly on a GPU and saves the last one as a PNG.
fn screenshot(path: &Path) -> Result<(), Error> {
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    let mut client = Headless::new(
        HeadlessConfig {
            app: config(),
            gpu: Gpu::Any,
            size: [1280, 720],
            ..HeadlessConfig::default()
        },
        |cx| Live::new(cx, true),
    )?;
    client.step(4);
    client.try_screenshot()?.save_png(path)?;
    println!("wrote {}", path.display());
    Ok(())
}
