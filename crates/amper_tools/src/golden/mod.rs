//! Replay-backed visual parity reports for games using the Amper client.

mod command;
mod flip;
mod manifest;
mod metrics;

pub use amper_client::Error;
pub use command::{command, render_command};
pub use manifest::{
    Backend, ClipDepth, MatrixExport, SceneCamera, SceneManifest, SceneMask, TICK_HZ, Ui,
};
pub use metrics::Scores;

use amper_client::{
    app::{AppConfig, Game, InitCx},
    capture::{Capture, Image},
    headless::HeadlessConfig,
    render::DebugView,
};
use manifest::LoadedScene;
use metrics::MetricMaps;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs::{self, File},
    io::{BufReader, Write as _},
    path::Path,
};

/// Loads a journal and prepares the live game at the requested tick and subtick. The usual
/// Game hooks then run once through the fixed-step client and render the frame.
pub trait GoldenGame {
    /// Concrete client game initialized by [`GoldenGame::load`] for a replay.
    type Game: Game;

    /// Configure the client for this scene before loading the journal. Uses the default
    /// application settings unless overridden.
    fn app_config(&self, _scene: &SceneManifest) -> AppConfig {
        AppConfig::default()
    }

    /// Apply the presentation seed and initialize replay, interpolation and any named camera rig.
    /// The engine applies external matrices and the UI visibility setting.
    fn load(
        &self,
        scene: &SceneManifest,
        journal: &Path,
        cx: &mut InitCx<'_>,
    ) -> Result<Self::Game, Error>;
}

/// Visual comparisons for one rendering backend and their build provenance.
#[derive(Debug, Deserialize, Serialize)]
pub struct Report {
    /// Build and scene manifest identity. Referenced files contribute only through their entries in
    /// the manifests.
    pub provenance: amper_provenance::Provenance,
    /// Renderer selection used to group historical scores.
    pub backend: Backend,
    /// Per-manifest results including full frames and named regions.
    pub scenes: Vec<SceneReport>,
}

impl Report {
    /// Every scene must pass, so an empty report passes.
    pub fn passed(&self) -> bool {
        self.scenes.iter().all(SceneReport::passed)
    }
}

/// Evidence and pass criteria for a single replay frame.
#[derive(Debug, Deserialize, Serialize)]
pub struct SceneReport {
    /// Manifest identifier used to associate the frame with its score history.
    pub id: String,
    /// PNG filename relative to the output directory showing reference, render and FLIP heat
    /// map.
    pub montage: String,
    /// Comparison across all pixels, including masked regions.
    pub frame: RegionReport,
    /// Independent comparisons keyed by mask name.
    pub masks: BTreeMap<String, RegionReport>,
}

impl SceneReport {
    /// Require the full frame and every named mask to pass.
    pub fn passed(&self) -> bool {
        self.frame.passed && self.masks.values().all(|region| region.passed)
    }
}

/// Measurements and regression decision for a full frame or one mask.
#[derive(Debug, Deserialize, Serialize)]
pub struct RegionReport {
    /// Measured FLIP errors and structural similarity for the selected pixels.
    pub scores: Scores,
    /// Maximum FLIP errors and minimum SSIM required by the manifest.
    pub thresholds: Scores,
    /// Prior scores for this region and backend, if available for regression testing.
    pub previous_best: Option<Scores>,
    /// Meets the thresholds and, when a prior best exists, regresses by at most 0.001 mean FLIP,
    /// 0.005 p99 FLIP and 0.0005 SSIM. With `--bless`, only the thresholds apply.
    pub passed: bool,
}

impl RegionReport {
    fn new(scores: Scores, thresholds: Scores, previous_best: Option<Scores>) -> Self {
        Self {
            scores,
            thresholds,
            previous_best,
            passed: scores.meets(thresholds)
                && previous_best.is_none_or(|best| {
                    scores.meets(Scores {
                        flip_mean: best.flip_mean + 0.001,
                        flip_p99: best.flip_p99 + 0.005,
                        ssim: best.ssim - 0.0005,
                    })
                }),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct BestScene {
    frame: Scores,
    masks: BTreeMap<String, Scores>,
}

type BestByBackend = BTreeMap<String, BTreeMap<String, BestScene>>;

/// Renders one manifest using the game's replay adapter.
pub fn render_scene(
    game: &impl GoldenGame,
    manifest: &Path,
    backend: Backend,
) -> Result<Image, Error> {
    render(game, &LoadedScene::read(manifest)?, backend, DebugView::Off)
}

/// Renders a diagnostic of one manifest using the game's replay adapter.
pub fn render_scene_view(
    game: &impl GoldenGame,
    manifest: &Path,
    backend: Backend,
    view: DebugView,
) -> Result<Image, Error> {
    render(game, &LoadedScene::read(manifest)?, backend, view)
}

fn render(
    game: &impl GoldenGame,
    loaded: &LoadedScene,
    backend: Backend,
    view: DebugView,
) -> Result<Image, Error> {
    let scene = &loaded.scene;
    #[cfg(unix)]
    let _slot = if std::env::var_os("AMPER_GOLDEN_PARENT_SLOT").is_none() {
        Some(crate::capture::acquire("golden")?)
    } else {
        None
    };
    let journal = loaded.base.join(&scene.journal);
    let mut capture = Capture::new(
        HeadlessConfig {
            app: game.app_config(scene),
            gpu: backend.gpu(),
            size: scene.resolution,
            ..Default::default()
        },
        loaded.step()?,
        loaded.camera()?,
        matches!(scene.ui, Ui::On),
        |cx| {
            let game = game.load(scene, &journal, cx)?;
            if view != DebugView::Off {
                cx.settings.debug_view = view;
            }
            Ok(game)
        },
    )?;
    // Which GPU drew the frame: `--backend any` takes whatever the machine has (ci/windows-gpu-check.sh reads this).
    if let Some(info) = capture.adapter_info() {
        eprintln!(
            "amper:golden-adapter name=\"{}\" backend={:?} type={:?} driver=\"{}\"{}",
            info.name,
            info.backend,
            info.device_type,
            info.driver_info,
            capture.compiler_status()
        );
    }
    capture.push_frame()?;
    if let Some(stats) = capture.pipeline_stats() {
        eprintln!("amper:golden-pipelines {stats}");
    }
    capture
        .read_frame()?
        .ok_or_else(|| "capture returned no golden frame".into())
}

/// Runs every `*.scene.json` in the given directory and records the report.
/// Metric failures are reported as data so callers can still inspect the artifacts.
pub fn run(
    game: &impl GoldenGame,
    scene_dir: &Path,
    out: &Path,
    backend: Backend,
) -> Result<Report, Error> {
    run_with(
        scene_dir,
        out,
        backend,
        Options::default(),
        None,
        |loaded| render(game, loaded, backend, DebugView::Off),
    )
}

#[derive(Default)]
struct Options {
    allow_missing: bool,
    bless: bool,
}

fn load_suite(scene_dir: &Path) -> Result<Vec<LoadedScene>, Error> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(scene_dir)? {
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".scene.json"))
        {
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return Err(format!("no *.scene.json manifests in {}", scene_dir.display()).into());
    }
    paths.sort_unstable();
    let scenes = paths
        .iter()
        .map(|path| LoadedScene::read(path))
        .collect::<Result<Vec<_>, _>>()?;
    let mut ids = BTreeSet::new();
    for loaded in &scenes {
        if !ids.insert(loaded.scene.id.to_ascii_lowercase()) {
            return Err(format!("duplicate golden scene id {}", loaded.scene.id).into());
        }
    }
    Ok(scenes)
}

fn write_report(out: &Path, report: &Report) -> Result<(), Error> {
    report.provenance.write(out)?;
    write_json(&out.join("report.json"), report)?;
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn report_and_sidecar_share_identity() -> Result<(), Error> {
    let out = tempfile::tempdir()?;
    let report = Report {
        backend: Backend::Any,
        scenes: vec![],
        provenance: amper_provenance::Provenance::test(&())?,
    };
    write_report(out.path(), &report)?;
    let read = |name: &str| {
        serde_json::from_slice::<serde_json::Value>(&fs::read(out.path().join(name)).unwrap())
            .unwrap()
    };
    assert_eq!(read("report.json")["provenance"], read("provenance.json"));
    Ok(())
}

fn run_with(
    scene_dir: &Path,
    out: &Path,
    backend: Backend,
    options: Options,
    adapter: Option<&Path>,
    mut render: impl FnMut(&LoadedScene) -> Result<Image, Error>,
) -> Result<Report, Error> {
    if options.bless && matches!(backend, Backend::Any) {
        return Err("--bless requires a named backend".into());
    }
    let scenes = load_suite(scene_dir)?;

    fs::create_dir_all(out)?;
    let _lock = if options.bless {
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(scene_dir.join(".golden-best.lock"))?;
        lock.lock()?;
        Some(lock)
    } else {
        None
    };
    let best_path = scene_dir.join("golden-best.json");
    let mut bests: BestByBackend = match fs::read(&best_path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(err) => return Err(err.into()),
    };
    let best = if matches!(backend, Backend::Any) {
        None
    } else {
        bests.get(backend.name())
    };

    let inputs = scenes
        .iter()
        .map(|s| fs::read(&s.path))
        .collect::<std::io::Result<Vec<_>>>()?;
    let mut report = Report {
        provenance: match adapter {
            Some(path) => amper_provenance::Provenance::adapter(path, &inputs)?,
            None => amper_provenance::Provenance::test(&inputs)?,
        },
        backend,
        scenes: Vec::with_capacity(scenes.len()),
    };
    for loaded in &scenes {
        let scene = &loaded.scene;
        let mut missing = false;
        for path in std::iter::once(reference_path(loaded))
            .chain(scene.masks.values().map(|mask| loaded.base.join(&mask.png)))
        {
            match fs::metadata(&path) {
                Ok(_) => {}
                Err(error)
                    if options.allow_missing && error.kind() == std::io::ErrorKind::NotFound =>
                {
                    eprintln!(
                        "{}: missing golden input {}, skipped",
                        scene.id,
                        path.display()
                    );
                    missing = true;
                }
                Err(error) => {
                    return Err(format!("{}: {}: {error}", scene.id, path.display()).into());
                }
            }
        }
        if missing {
            continue;
        }
        let result = (|| {
            let actual = render(loaded)?;
            let previous = best.and_then(|b| b.get(&scene.id));
            report_scene(loaded, &actual, out, previous, options.bless)
        })()
        .map_err(|err| format!("{}: {err}", loaded.path.display()))?;
        report.scenes.push(result);
    }

    write_report(out, &report)?;
    fs::write(out.join("report.md"), markdown(&report))?;
    if options.bless && report.scenes.len() == scenes.len() && report.passed() {
        let best = bests.entry(backend.name().into()).or_default();
        for scene in &report.scenes {
            best.insert(
                scene.id.clone(),
                BestScene {
                    frame: scene.frame.scores,
                    masks: scene
                        .masks
                        .iter()
                        .map(|(name, region)| (name.clone(), region.scores))
                        .collect(),
                },
            );
        }
        let temporary = scene_dir.join(".golden-best.json.tmp");
        write_json(&temporary, &bests)?;
        fs::rename(&temporary, &best_path)?;
    }
    Ok(report)
}

fn reference_path(loaded: &LoadedScene) -> std::path::PathBuf {
    let scene = &loaded.scene;
    match &scene.reference {
        Some(path) => loaded.base.join(path),
        None => loaded.base.join(format!("{}.png", scene.id)),
    }
}

fn report_scene(
    loaded: &LoadedScene,
    actual: &Image,
    out: &Path,
    best: Option<&BestScene>,
    bless: bool,
) -> Result<SceneReport, Error> {
    let scene = &loaded.scene;
    let reference = read_png(&reference_path(loaded), scene.resolution)?;
    let maps = MetricMaps::compare(&reference, actual)?;
    let region = |scores: Scores, thresholds: Scores, previous_best: Option<Scores>| {
        let mut result = RegionReport::new(scores, thresholds, previous_best);
        if bless {
            result.passed = scores.meets(thresholds);
        }
        result
    };
    let frame = region(maps.score(None)?, scene.thresholds, best.map(|b| b.frame));
    let mut masks = BTreeMap::new();
    for (id, mask) in &scene.masks {
        let image = read_png(&loaded.base.join(&mask.png), scene.resolution)?;
        let selected: Vec<_> = image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|rgba| rgba[3] != 0 && rgba[..3].iter().any(|&value| value != 0))
            .collect();
        let scores = maps
            .score(Some(&selected))
            .map_err(|err| format!("mask {id}: {err}"))?;
        masks.insert(
            id.clone(),
            region(
                scores,
                mask.thresholds.unwrap_or(scene.thresholds),
                best.and_then(|b| b.masks.get(id)).copied(),
            ),
        );
    }
    let montage = format!("{}-montage.png", scene.id);
    maps.montage(&reference, actual)
        .save_png(out.join(&montage))?;
    Ok(SceneReport {
        id: scene.id.clone(),
        montage,
        frame,
        masks,
    })
}

fn read_png(path: &Path, size: [u32; 2]) -> Result<Image, Error> {
    let decode = || -> Result<Image, Error> {
        let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info()?;
        let [width, height] = size;
        if [reader.info().width, reader.info().height] != size {
            return Err(format!("expected a {width}x{height} PNG").into());
        }
        let mut bytes = vec![
            0;
            reader
                .output_buffer_size()
                .ok_or("PNG dimensions are too large")?
        ];
        let info = reader.next_frame(&mut bytes)?;
        if [info.width, info.height] != size {
            return Err("expected a full-frame PNG".into());
        }
        bytes.truncate(info.buffer_size());
        use png::ColorType::*;
        let rgba = match info.color_type {
            Rgba => bytes,
            Rgb => bytes
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect(),
            Grayscale => bytes.into_iter().flat_map(|g| [g, g, g, 255]).collect(),
            GrayscaleAlpha => bytes
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[0], p[0], p[1]])
                .collect(),
            Indexed => return Err("PNG palette did not expand to RGB".into()),
        };
        Ok(Image {
            width,
            height,
            rgba,
        })
    };
    decode().map_err(|err| format!("{}: {err}", path.display()).into())
}

fn write_json(path: &Path, data: &impl Serialize) -> Result<(), Error> {
    let mut file = File::create(path)?;
    serde_json::to_writer_pretty(&mut file, data)?;
    file.write_all(b"\n")?;
    Ok(())
}

fn markdown(report: &Report) -> String {
    let mut table = format!(
        "# Golden frames ({})\n\n| Scene | Region | FLIP mean | FLIP p99 | SSIM | Result | Montage |\n\
         | --- | --- | ---: | ---: | ---: | --- | --- |\n",
        report.backend.name(),
    );
    for scene in &report.scenes {
        let mut row = |region, result: &RegionReport, montage| {
            let Scores {
                flip_mean,
                flip_p99,
                ssim,
            } = result.scores;
            let status = if result.passed { "pass" } else { "fail" };
            writeln!(
                table, "| {} | {region} | {flip_mean:.6} | {flip_p99:.6} | {ssim:.6} | {status} | {montage} |",
                scene.id,
            ).expect("formatting a string");
        };
        let montage = format!("[PNG](<{}>)", scene.montage);
        row("frame", &scene.frame, montage.as_str());
        for (id, result) in &scene.masks {
            row(id, result, "");
        }
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perfect_best_allows_small_drift_and_catches_regressions() {
        let best = Scores {
            flip_mean: 0.0,
            flip_p99: 0.0,
            ssim: 1.0,
        };
        let thresholds = Scores {
            flip_mean: 0.02,
            flip_p99: 0.10,
            ssim: 0.98,
        };
        let slight = Scores {
            flip_mean: 0.0005,
            flip_p99: 0.002,
            ssim: 0.9999,
        };
        let visible = Scores {
            flip_mean: 0.005,
            flip_p99: 0.02,
            ssim: 0.998,
        };
        assert!(RegionReport::new(slight, thresholds, Some(best)).passed);
        assert!(!RegionReport::new(visible, thresholds, Some(best)).passed);
        assert!(!RegionReport::new(visible, slight, None).passed);
    }

    #[test]
    fn scene_outputs_must_be_unique_on_case_insensitive_filesystems() {
        let dir = std::env::temp_dir().join(format!("golden-ids-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for (file, id) in [("a", "Room"), ("b", "room")] {
            write_json(
            &dir.join(format!("{file}.scene.json")),
            &serde_json::json!({
                "id":id, "journal":"input", "camera":"camera", "ui":"off", "seed":1,
                "tick":0, "subtick":0.0, "thresholds":{"flip_mean":0.1,"flip_p99":0.2,"ssim":0.9}
            }),
        )
        .unwrap();
        }
        let result = load_suite(&dir);
        fs::remove_dir_all(dir).unwrap();
        assert!(
            result
                .err()
                .is_some_and(|e| e.to_string().contains("duplicate golden scene id"))
        );
    }
}
