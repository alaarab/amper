//! The smallest Amper program: a window that clears to one colour and draws one line of text.
//!
//! Run it with `cargo run -p amper_client --example hello_window`.

use amper_client::{
    DataPath, Error,
    app::{self, AppConfig, Game, InitCx, PresentCx, SimCx, UiCx},
};

/// Inter (SIL Open Font License, `assets/Inter-LICENSE`), so the UI has a face to lay the
/// greeting out with.
const FONT: &[u8] = include_bytes!("assets/Inter-Regular.ttf");

#[cfg(not(target_os = "android"))]
fn main() {
    app::run(config(), |cx| Hello::new(cx, FONT));
}

#[cfg(target_os = "android")]
pub(super) fn run_android(activity: app::AndroidApp) -> Result<(), Error> {
    // The older standalone APK script embeds the font instead.
    let font = match amper_platform::android::read_asset(&activity, "Inter-Regular.ttf") {
        Ok(font) => {
            eprintln!("Loaded Inter-Regular.ttf from Android assets");
            font
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => FONT.to_vec(),
        Err(e) => return Err(e.into()),
    };
    app::run_android(activity, config(), move |cx| Hello::new(cx, font))
}

fn config() -> AppConfig {
    AppConfig {
        title: "Hello, Amper",
        settings_key: "amper-hello-window",
        // The iOS simulator check sets AMPER_INTRO=1 to play the startup intro.
        intro: if cfg!(feature = "intro")
            && (cfg!(target_arch = "wasm32")
                || std::env::var_os("AMPER_INTRO").is_some_and(|v| v == "1"))
        {
            amper_client::Intro::Amperhall
        } else {
            amper_client::Intro::None
        },
        ..AppConfig::default()
    }
}

struct Hello;

impl Hello {
    fn new(cx: &mut InitCx<'_>, font: impl Into<std::sync::Arc<[u8]>>) -> Result<Self, Error> {
        // The UI needs a font before it can lay out any text.
        cx.ui
            .load_font(&DataPath::from_bytes("Inter-Regular.ttf", font, 0))?;
        // A screen is a small JSON tree. This one is a full-size box that centres its only
        // child, the greeting. A style can name a font; with none, the first loaded face is used.
        let screen = cx.ui.load_screen(&DataPath::from_bytes(
            "hello.screen.json",
            &br#"{"screen":"hello","layer":"hud","root":{"box":{
                "style":{"size":["100%","100%"],"justify":"center","align":"center"},
                "children":[{"text":{"text":"Hello, Amper",
                    "style":{"font_size":64,"colour":[0.92,0.96,1.0,1.0]}}}]}}}"#[..],
            0,
        ))?;
        // Push it once; the engine lays it out and draws it every frame.
        cx.ui.push(screen);
        // The colour the window clears to behind the text.
        cx.render.set_clear_color([0.07, 0.10, 0.14, 1.0]);
        Ok(Self)
    }
}

// `simulate`, `present` and `ui` are the three required hooks. This program has no game
// state to advance and no scene to submit, so they stay empty.
impl Game for Hello {
    fn simulate(&mut self, _cx: &mut SimCx<'_>) {
        #[cfg(target_os = "android")]
        for gesture in _cx.input.gestures() {
            eprintln!("Hello gesture {gesture:?}");
        }
    }

    #[cfg(target_os = "android")]
    fn suspended(&mut self, _: &mut app::ShellCx<'_>) {
        eprintln!("Hello suspended");
    }

    #[cfg(target_os = "android")]
    fn resumed(&mut self, _: &mut app::ShellCx<'_>) {
        eprintln!("Hello resumed");
    }

    fn present(&mut self, _: &mut PresentCx<'_>) {}

    fn ui(&mut self, _: &mut UiCx<'_>) {}
}
