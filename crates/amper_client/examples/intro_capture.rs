//! Offline intro capture. Arguments are output directory, width, height, fps,
//! readiness in seconds and optional left, top, right, bottom insets.
#[cfg(all(feature = "capture", not(target_arch = "wasm32")))]
fn main() -> Result<(), amper_client::Error> {
    let mut args = std::env::args().skip(1);
    let out = args.next().ok_or("expected output directory")?;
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
