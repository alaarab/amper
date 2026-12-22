//! Offline intro capture. Arguments are output directory, width, height, fps,
//! readiness in seconds and optional left, top, right, bottom insets.
#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
fn main() -> Result<(), amper_client::Error> {
    let mut args = std::env::args().skip(1);
    let out = args.next().ok_or("expected output directory")?;
    if out == "--launch" {
        return launch();
    }
    let mut next = || args.next().ok_or("expected width height fps ready");
    let size = [next()?.parse()?, next()?.parse()?];
    let fps = next()?.parse()?;
    let ready = next()?.parse()?;
    let mut inset = || {
        args.next()
            .unwrap_or_default()
            .parse::<f32>()
            .unwrap_or_default()
    };
    let area = amper_client::ui::SafeArea {
        left: inset(),
        top: inset(),
        right: inset(),
        bottom: inset(),
    };
    amper_client::intro::capture(
        out.as_ref(),
        size,
        area,
        fps,
        ready,
        args.next().as_deref() == Some("--raw"),
    )
}
#[cfg(any(not(feature = "capture"), target_arch = "wasm32"))]
fn main() {
    eprintln!("requires native --features capture")
}

#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
fn launch() -> Result<(), amper_client::Error> {
    use amper_client::{
        DataPath, Intro,
        app::{self, AppConfig, Game, PresentCx, SimCx, UiCx},
    };
    struct Entry;
    impl Game for Entry {
        fn simulate(&mut self, _: &mut SimCx<'_>) {}
        fn present(&mut self, _: &mut PresentCx<'_>) {}
        fn ui(&mut self, _: &mut UiCx<'_>) {}
    }
    app::run(
        AppConfig {
            intro: Intro::Amperhall,
            settings_key: "amper_intro_capture",
            title: "Amper",
            ..Default::default()
        },
        |cx| {
            cx.render.set_clear_color([0.019, 0.078, 0.103, 1.]);
            cx.ui.load_font(&DataPath::from_bytes(
                "Alegreya-Bold.ttf",
                include_bytes!("../src/intro/Alegreya-Bold.ttf").as_slice(),
                0,
            ))?;
            let entry=cx.ui.load_screen(&DataPath::from_bytes("entry.screen.json",br#"{"screen":"entry","layer":"hud","root":{"box":{
            "style":{"size":["100%","100%"],"justify":"center","align":"center"},
            "children":[{"text":{"text":"Amper","style":{"font_size":88,"colour":[0.96,0.93,0.86,1.0]}}}]}}}"#.as_slice(),0))?;
            cx.ui.push(entry);
            Ok(Entry)
        },
    );
    Ok(())
}
