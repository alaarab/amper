use super::{
    Backend, Error, GoldenGame, Options, Report, load_suite, read_png, render_scene_view, run_with,
};
use amper_client::render::DebugView;
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const USAGE: &str = "amper golden <scene-dir> --game <adapter> [--out <dir>] [--backend lavapipe|gl|any] [--allow-missing] [--bless] [--view <mode>]";
const RENDER_USAGE: &str = "golden-render <manifest> <output.png> <backend> [--view <mode>]";

/// Runs the standalone golden CLI using a game executable that handles `golden-render`.
pub fn command(args: impl IntoIterator<Item = OsString>) -> Result<Option<Report>, Error> {
    let mut args = args.into_iter();
    let Some(scene_dir) = args.next() else {
        return Err(USAGE.into());
    };
    if scene_dir == "--help" || scene_dir == "-h" {
        println!("{USAGE}\nViews (capture only): {}", DebugView::NAMES);
        return Ok(None);
    }
    let scene_dir = PathBuf::from(scene_dir);
    let mut game = None;
    let mut out = None;
    let mut backend = None;
    let mut options = Options::default();
    let mut view = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--game") if game.is_none() => game = Some(args.next().ok_or(USAGE)?),
            Some("--out") if out.is_none() => out = Some(PathBuf::from(args.next().ok_or(USAGE)?)),
            Some("--backend") if backend.is_none() => {
                backend = Some(Backend::parse(&args.next().ok_or(USAGE)?)?)
            }
            Some("--allow-missing") => options.allow_missing = !crate::in_ci(),
            Some("--bless") => options.bless = true,
            Some("--view") if view.is_none() => view = Some(parse_view(args.next())?),
            _ => return Err(USAGE.into()),
        }
    }
    if options.bless && crate::in_ci() {
        return Err("--bless is refused in CI: bless locally and commit the references".into());
    }
    let game = amper_provenance::resolve(Path::new(&game.ok_or(USAGE)?))?.into_os_string();
    let out = out.unwrap_or_else(|| scene_dir.join("golden-report"));
    let backend = backend.unwrap_or_default();
    let view = view.unwrap_or_default();
    if view != DebugView::Off {
        if options.bless {
            return Err("--bless requires the standard render (view off)".into());
        }
        let scenes = load_suite(&scene_dir)?;
        fs::create_dir_all(&out)?;
        let inputs = scenes
            .iter()
            .map(|s| fs::read(&s.path))
            .collect::<std::io::Result<Vec<_>>>()?;
        let provenance = amper_provenance::Provenance::adapter(Path::new(&game), &inputs)?;
        for loaded in scenes {
            let image = out.join(format!("{}-{}.png", loaded.scene.id, view.name()));
            let result = (|| -> Result<(), Error> {
                let capture = out.join(format!(".{}-{}-capture.png", loaded.scene.id, view.name()));
                render_adapter(&game, &loaded.path, &capture, backend, view)?;
                read_png(&capture, loaded.scene.resolution)?;
                fs::rename(capture, &image)?;
                Ok(())
            })();
            result.map_err(|err| format!("{}: {err}", loaded.path.display()))?;
            println!("{}", image.display());
        }
        provenance.write(&out)?;
        return Ok(None);
    }
    let report = run_with(
        &scene_dir,
        &out,
        backend,
        options,
        Some(Path::new(&game)),
        |loaded| {
            let capture = out.join(format!(".{}-capture.png", loaded.scene.id));
            render_adapter(&game, &loaded.path, &capture, backend, view)?;
            let image = read_png(&capture, loaded.scene.resolution);
            fs::remove_file(&capture)?;
            image
        },
    )?;
    println!(
        "Golden report written to {}",
        out.join("report.md").display()
    );
    Ok(Some(report))
}

fn render_adapter(
    game: &OsString,
    manifest: &Path,
    capture: &Path,
    backend: Backend,
    view: DebugView,
) -> Result<(), Error> {
    match fs::remove_file(capture) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let mut command = Command::new(game);
    #[cfg(unix)]
    let _slot = crate::capture::acquire("golden adapter")?;
    #[cfg(unix)]
    command.env("AMPER_GOLDEN_PARENT_SLOT", "1");
    command
        .arg("golden-render")
        .arg(manifest)
        .arg(capture)
        .arg(backend.name());
    if view != DebugView::Off {
        command.args(["--view", view.name()]);
    }
    let status = command.status()?;
    if !status.success() {
        return Err(format!("game adapter exited with {status}").into());
    }
    Ok(())
}

fn parse_view(arg: Option<OsString>) -> Result<DebugView, Error> {
    let arg = arg.ok_or("expected a view after --view")?;
    Ok(arg.to_str().ok_or("view must be UTF-8")?.parse()?)
}

/// Handles the subprocess arguments after `golden-render` in a game executable.
pub fn render_command(
    game: &impl GoldenGame,
    args: impl IntoIterator<Item = OsString>,
) -> Result<(), Error> {
    let mut args = args.into_iter();
    let manifest = PathBuf::from(args.next().ok_or(RENDER_USAGE)?);
    let output = PathBuf::from(args.next().ok_or(RENDER_USAGE)?);
    let backend = Backend::parse(&args.next().ok_or(RENDER_USAGE)?)?;
    let view = match args.next() {
        None => DebugView::Off,
        Some(flag) if flag == "--view" => parse_view(args.next())?,
        Some(_) => return Err(RENDER_USAGE.into()),
    };
    if args.next().is_some() {
        return Err(RENDER_USAGE.into());
    }
    render_scene_view(game, &manifest, backend, view)?.save_png(output)
}
