#[cfg(target_arch = "wasm32")]
fn main() {}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use amper_client::{
        Error,
        app::{Game, InitCx, PresentCx, SimCx, UiCx},
        capture::{CameraMatrices, Capture, FixedStep, Image, VideoPipe},
        clock::FrameTime,
        glam::{Mat4, Vec3},
        headless::{Gpu, HeadlessConfig},
    };
    use amper_tools::golden::{self, GoldenGame, Report, SceneManifest, Scores};
    use serde::Deserialize;
    use serde_json::json;
    use std::{
        env, fs,
        io::BufReader,
        path::{Path, PathBuf},
        process::Command,
    };

    const SIZE: [u32; 2] = [65, 48];
    const PERFECT: Scores = Scores {
        flip_mean: 0.0,
        flip_p99: 0.0,
        ssim: 1.0,
    };

    #[derive(Deserialize)]
    struct Journal {
        first_tick: u64,
        light: bool,
        checkpoints: Vec<f32>,
    }

    struct Fixture;

    struct StandIn {
        step: FixedStep,
        frame: Option<FrameTime>,
        journal: Journal,
        position: f32,
        external_camera: bool,
    }

    impl StandIn {
        fn new(
            step: FixedStep,
            journal: Journal,
            cx: &mut InitCx<'_>,
            external_camera: bool,
        ) -> Self {
            let shade = f64::from(journal.light);
            cx.render.set_clear_color([shade, shade, shade, 1.0]);
            cx.render.set_diagnostic_triangle(true);
            Self {
                step,
                frame: None,
                journal,
                position: 0.0,
                external_camera,
            }
        }
    }

    impl GoldenGame for Fixture {
        type Game = StandIn;

        fn load(
            &self,
            scene: &SceneManifest,
            journal: &Path,
            cx: &mut InitCx<'_>,
        ) -> Result<StandIn, Error> {
            assert_eq!(scene.seed, 42);
            let journal: Journal = serde_json::from_slice(&fs::read(journal)?)?;
            assert_eq!(scene.tick, journal.first_tick);
            assert_eq!(scene.subtick, 0.25);
            let step = FixedStep::new(scene.tick, scene.subtick, 60, 60)?;
            Ok(StandIn::new(step, journal, cx, true))
        }
    }

    impl Game for StandIn {
        fn simulate(&mut self, cx: &mut SimCx<'_>) {
            assert!(cx.time.fixed);
            let expected_dt = if cx.time.index == 0 {
                0.0
            } else {
                (1.0 / f64::from(self.step.fps())) as f32
            };
            assert_eq!(cx.time.dt, expected_dt);
            let (tick, fraction) = self.step.tick_at(cx.time.index);
            let i = (tick - u128::from(self.journal.first_tick)) as usize;
            let [previous, next] = [self.journal.checkpoints[i], self.journal.checkpoints[i + 1]];
            self.position = previous + fraction as f32 * (next - previous);
            assert!((cx.time.now - (tick as f64 + fraction) / 60.0).abs() < f64::EPSILON);
            self.frame = Some(cx.time);
        }

        fn present(&mut self, cx: &mut PresentCx<'_>) {
            assert_eq!(self.frame, Some(cx.time));
            cx.camera
                .set_view_projection(Mat4::from_translation(Vec3::new(self.position, 0.0, 0.0)));
            if self.external_camera {
                assert_eq!(self.position, 5.0);
                assert_eq!(
                    cx.camera.view_projection().project_point3(Vec3::ZERO),
                    Vec3::new(0.0, 0.0, 0.5)
                );
            }
        }

        fn ui(&mut self, _cx: &mut UiCx<'_>) {}
    }

    pub fn main() -> Result<(), Error> {
        let mut args = env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == "golden-render") {
            return golden::render_command(&Fixture, args);
        }
        let backend = env::var("AMPER_GOLDEN_GPU").unwrap_or_else(|_| "lavapipe".into());
        let gpu = match backend.as_str() {
            "lavapipe" => Gpu::Lavapipe,
            "gl" => Gpu::Gl,
            _ => return Err("AMPER_GOLDEN_GPU must be lavapipe or gl".into()),
        };
        let artifacts = env::var_os("AMPER_GOLDEN_ARTIFACTS")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/golden")
            });
        let root = artifacts.join(format!("{backend}-{}", std::process::id()));
        let suite = root.join("scenes");
        fs::create_dir_all(&suite)?;
        let accepted = root.join("accepted");
        let rejected = root.join("rejected");
        let journal = suite.join("journal.json");

        save_json(
            &suite.join("case.scene.json"),
            &json!({
                "id": "sample",
                "journal": "journal.json",
                "tick": 47,
                "subtick": 0.25,
                "camera": {"sidecar": "source-camera.json"},
                "resolution": SIZE,
                "ui": "off",
                "seed": 42,
                "masks": {"corner": {"png": "corner.png"}},
                "thresholds": {"flip_mean": 1.0, "flip_p99": 1.0, "ssim": -1.0},
            }),
        )?;
        save_json(
            &suite.join("source-camera.json"),
            &json!({
                "view": [[1, 0, 0, 2], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]],
                "projection": [[0.5, 0, 0, -1], [0, 0.5, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]],
            }),
        )?;
        save_json(
            &journal,
            &json!({"first_tick": 47, "light": false, "checkpoints": [4, 8]}),
        )?;
        let [width, height] = SIZE;
        let black = [0, 0, 0, 255];
        let num_pixels = (width * height) as usize;
        let reference = Image {
            width,
            height,
            rgba: black.repeat(num_pixels),
        };
        reference.save_png(suite.join("sample.png"))?;
        let mut mask = reference;
        mask.rgba[..4].copy_from_slice(&[255; 4]);
        mask.save_png(suite.join("corner.png"))?;

        let run = |output: &Path, flags: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_amper"))
                .arg("golden")
                .arg(&suite)
                .arg("--game")
                .arg(env::current_exe()?)
                .arg("--backend")
                .arg(&backend)
                .arg("--out")
                .arg(output)
                .args(flags)
                .env_remove("CI")
                .status()
        };
        // The same command under CI, where a missing reference or a bless must not pass.
        let run_in_ci = |output: &Path, flags: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_amper"))
                .arg("golden")
                .arg(&suite)
                .arg("--game")
                .arg(env::current_exe()?)
                .arg("--backend")
                .arg(&backend)
                .arg("--out")
                .arg(output)
                .args(flags)
                .env("CI", "true")
                .status()
        };
        fs::rename(suite.join("sample.png"), suite.join("reference.hidden"))?;
        assert_eq!(run(&accepted, &[])?.code(), Some(2));
        assert_eq!(run_in_ci(&accepted, &["--allow-missing"])?.code(), Some(2));
        assert!(run(&accepted, &["--allow-missing"])?.success());
        fs::rename(suite.join("reference.hidden"), suite.join("sample.png"))?;
        assert_eq!(run_in_ci(&accepted, &["--bless"])?.code(), Some(2));
        assert!(!suite.join("golden-best.json").exists());
        assert!(run(&accepted, &["--bless"])?.success());
        let report = read_report(&accepted)?;
        assert!(report.passed());
        let scene = &report.scenes[0];
        assert!(scene.frame.scores.flip_mean > 0.0);
        assert_eq!(scene.masks["corner"].scores, PERFECT);
        assert!(accepted.join("report.md").is_file());
        let montage = accepted.join(&scene.montage);
        let mut reader =
            png::Decoder::new(BufReader::new(fs::File::open(&montage)?)).read_info()?;
        let mut data = vec![0; reader.output_buffer_size().expect("montage PNG fits")];
        let info = reader.next_frame(&mut data)?;
        assert_eq!([info.width, info.height], [width * 3, height]);
        let center = (height / 2 * info.width + width / 2) as usize * 4;
        let panel = width as usize * 4;
        assert_eq!(data[center..center + 4], black);
        assert_ne!(data[center + panel..center + panel + 4], black);
        assert_ne!(data[center + 2 * panel..center + 2 * panel + 4], black);
        println!("{} {:?}", montage.display(), scene.frame.scores);

        let best = fs::read(suite.join("golden-best.json"))?;
        save_json(
            &journal,
            &json!({"first_tick": 47, "light": true, "checkpoints": [4, 8]}),
        )?;
        assert_eq!(run(&rejected, &[])?.code(), Some(1));
        let rejected = read_report(&rejected)?;
        let corner = &rejected.scenes[0].masks["corner"];
        assert_eq!(corner.previous_best, Some(PERFECT));
        assert!(!corner.passed);
        assert_eq!(fs::read(suite.join("golden-best.json"))?, best);
        let blessed = root.join("blessed");
        assert!(run(&blessed, &["--bless"])?.success());
        assert_ne!(fs::read(suite.join("golden-best.json"))?, best);
        assert!(run(&blessed, &[])?.success());

        let amper = env!("CARGO_BIN_EXE_amper");
        let kit = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/ui-kit");
        let kit_out = root.join("ui-kit");
        let status = Command::new(amper)
            .arg("golden")
            .arg(&kit)
            .args(["--game", amper, "--backend", &backend, "--out"])
            .arg(&kit_out)
            .status()?;
        assert!(status.success());
        let kit_report = read_report(&kit_out)?;
        assert!(kit_report.passed());
        assert_eq!(kit_report.scenes.len(), 2);

        // The VFX overlap scene has its own adapter in the tool.
        let overlap = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/golden/vfx-overlap");
        let status = Command::new(amper)
            .args(["vfx-sheet", "--check-overlap"])
            .arg(&overlap)
            .arg(root.join("vfx-overlap"))
            .arg(&backend)
            .status()?;
        assert!(status.success());
        let overlap_report = read_report(&root.join("vfx-overlap"))?;
        assert!(overlap_report.passed());
        assert_eq!(overlap_report.scenes.len(), 1);

        let image = root.join("bringup.png");
        let status = Command::new(amper)
            .arg("render-bringup")
            .arg(env::current_exe()?)
            .arg(suite.join("case.scene.json"))
            .arg(&image)
            .arg(&backend)
            .status()?;
        assert!(status.success() && image.is_file());

        capture_sequence(gpu, &root)?;
        Ok(())
    }

    fn read_report(dir: &Path) -> Result<Report, Error> {
        Ok(serde_json::from_slice(&fs::read(dir.join("report.json"))?)?)
    }

    fn save_json(path: &Path, data: &serde_json::Value) -> Result<(), Error> {
        Ok(fs::write(path, serde_json::to_vec(data)?)?)
    }

    fn capture_sequence(gpu: Gpu, root: &Path) -> Result<(), Error> {
        let step = FixedStep::new(10, 0.25, 60, 24)?;
        assert_eq!(step.tick_at(0), (10, 0.25));
        assert_eq!(step.tick_at(1), (12, 0.75));
        assert_eq!(step.tick_at(2), (15, 0.25));
        let mut capture = Capture::new(
            HeadlessConfig {
                gpu,
                size: SIZE,
                ..Default::default()
            },
            step,
            None,
            true,
            |cx| {
                Ok(StandIn::new(
                    step,
                    Journal {
                        first_tick: 10,
                        light: false,
                        checkpoints: vec![4.0; 16],
                    },
                    cx,
                    false,
                ))
            },
        )?;
        let mut video = if env::var_os("AMPER_GOLDEN_VIDEO").is_some() {
            let path = root.join("capture.mp4");
            let pipe = VideoPipe::new(&path, SIZE, step.fps())?;
            println!("Capture video at {}", path.display());
            Some(pipe)
        } else {
            None
        };
        let mut has_triangle = Vec::new();
        let mut consume = |image: Image| -> Result<(), Error> {
            assert_eq!(image.rgba.len(), 65 * 48 * 4);
            let center = (24 * 65 + 32) * 4;
            has_triangle.push(image.rgba[center..center + 4] != [0, 0, 0, 255]);
            if let Some(video) = &mut video {
                video.write_frame(&image)?;
            }
            Ok(())
        };
        for frame in 0..6 {
            capture.set_camera((frame % 2 == 0).then_some(CameraMatrices {
                view: Mat4::IDENTITY,
                projection: Mat4::IDENTITY,
            }))?;
            if let Some(image) = capture.push_frame()? {
                assert!(frame >= 3);
                consume(image)?;
            }
        }
        while let Some(image) = capture.read_frame()? {
            consume(image)?;
        }
        assert_eq!(has_triangle, [true, false, true, false, true, false]);
        if let Some(video) = video {
            video.finish()?;
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), amper_client::Error> {
    native::main()
}
