//! Only watch explicitly configured playtest inboxes.
use std::{collections::BTreeSet, fs, io::Read, path::PathBuf};
use winit::keyboard::KeyCode;

#[derive(Default)]
pub(super) struct View {
    files: Vec<PathBuf>,
    current: usize,
    lines: Vec<String>,
    top: usize,
}
impl View {
    /// Preview the newest playtest report or show a diagnostic when the inbox is unavailable.
    pub fn open() -> Self {
        let mut view = Self::default();
        let Some(dir) = std::env::var_os("AMPER_PLAYTEST_REPORTS") else {
            view.lines
                .push("Set AMPER_PLAYTEST_REPORTS to the game's crash directory.".into());
            return view;
        };
        Self::from_dir(std::path::Path::new(&dir), &BTreeSet::new())
    }
    fn from_dir(dir: &std::path::Path, arrivals: &BTreeSet<PathBuf>) -> Self {
        let mut view = Self::default();
        let Ok(entries) = fs::read_dir(dir) else {
            view.lines
                .push("Cannot open the playtest crash directory.".into());
            return view;
        };
        view.files = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .filter(|p| {
                matches!(
                    p.extension().and_then(|s| s.to_str()),
                    Some("panic" | "dmp" | "trace")
                )
            })
            .collect();
        view.files.retain(|p| {
            p.extension().is_some_and(|s| s == "trace") || !p.with_extension("trace").exists()
        });
        view.files.sort_by_cached_key(|p| {
            std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok())
        });
        // Keep chronological navigation, but start on the newest arrival.
        view.current = view
            .files
            .iter()
            .position(|p| arrivals.contains(p))
            .unwrap_or(0);
        view.load();
        view
    }
    fn load(&mut self) {
        self.top = 0;
        let Some(path) = self.files.get(self.current) else {
            self.lines = vec!["No playtest crashes recorded.".into()];
            return;
        };
        let mut text = format!(
            "Report {} of {}\n{}\n",
            self.current + 1,
            self.files.len(),
            path.display()
        );
        if path.extension().is_some_and(|e| e == "dmp") {
            text.push_str(
                "Native crash. Check symbolicate.py errors in the editor log. F12 retries.",
            )
        } else {
            let mut data = Vec::new();
            if fs::File::open(path)
                .and_then(|f| f.take(65537).read_to_end(&mut data))
                .is_err()
            {
                text.push_str("Cannot read report.")
            } else {
                text.push_str(&String::from_utf8_lossy(&data));
                if data.len() > 65536 {
                    text.push_str("\nPreview ends at 64 KiB.")
                }
            }
        }
        self.lines = text
            .lines()
            .flat_map(|line| {
                line.chars()
                    .collect::<Vec<_>>()
                    .chunks(80)
                    .map(|c| c.iter().collect())
                    .collect::<Vec<String>>()
            })
            .collect();
    }
    /// Iterate wrapped lines starting at the current scroll position for the host to truncate.
    pub fn visible(&self) -> impl Iterator<Item = &str> {
        self.lines.iter().skip(self.top).map(String::as_str)
    }
    /// Page through text in 15-line steps or use left and right to switch reports.
    pub fn navigate(&mut self, key: KeyCode) {
        match key {
            KeyCode::PageDown => {
                self.top = (self.top + 15).min(self.lines.len().saturating_sub(16))
            }
            KeyCode::PageUp => self.top = self.top.saturating_sub(15),
            KeyCode::ArrowRight if self.current + 1 < self.files.len() => {
                self.current += 1;
                self.load()
            }
            KeyCode::ArrowLeft if self.current > 0 => {
                self.current -= 1;
                self.load()
            }
            _ => {}
        }
    }
}

pub(super) struct Watch {
    dir: PathBuf,
    next: Option<std::time::Instant>,
    seen: BTreeSet<PathBuf>,
}
impl Watch {
    /// Snapshot existing reports so only arrivals trigger alerts. Unset `AMPER_PLAYTEST_REPORTS`
    /// disables the watcher.
    pub fn new() -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os("AMPER_PLAYTEST_REPORTS")?);
        let mut watch = Self {
            dir,
            next: None,
            seen: Default::default(),
        };
        watch.scan();
        Some(watch)
    }
    /// Poll at most once every two seconds and open the newest arrival, if any.
    pub fn changed(&mut self) -> Option<View> {
        if self
            .next
            .is_some_and(|next| next > std::time::Instant::now())
        {
            return None;
        }
        let arrivals = self.scan();
        (!arrivals.is_empty()).then(|| View::from_dir(&self.dir, &arrivals))
    }
    fn scan(&mut self) -> BTreeSet<PathBuf> {
        self.next = Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return BTreeSet::new();
        };
        let mut arrivals = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for file in entries.flatten() {
            let path = file.path();
            if !file.file_type().is_ok_and(|t| t.is_file())
                || !matches!(
                    path.extension().and_then(|s| s.to_str()),
                    Some("panic" | "trace" | "dmp")
                )
            {
                continue;
            }
            if !self.seen.contains(&path) {
                let trace = path.with_extension("trace");
                arrivals.insert(if trace.is_file() { trace } else { path.clone() });
                if path.extension().is_some_and(|s| s == "dmp" || s == "panic")
                    && !path.with_extension("trace").exists()
                    && let Some(symbols) = std::env::var_os("AMPER_PLAYTEST_SYMBOLS")
                {
                    let dump = path.clone();
                    std::thread::spawn(move || {
                        let result = std::process::Command::new("python3")
                            .arg("-I")
                            .arg("-c")
                            .arg(include_str!(
                                "../../../../examples/crash-collector/symbolicate.py"
                            ))
                            .arg(symbols)
                            .arg(dump)
                            .status();
                        if !result.as_ref().is_ok_and(|s| s.success()) {
                            eprintln!(
                                "Playtest symbolication failed: {result:?}. Check AMPER_PLAYTEST_SYMBOLS, python3 and minidump-stackwalk."
                            );
                        }
                    });
                }
            }
            seen.insert(path);
        }
        self.seen = seen;
        arrivals
    }
}

#[test]
fn browse_playtest_reports() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.panic");
    let second = dir.path().join("second.trace");
    fs::write(&first, format!("{}game::load", "frame\n".repeat(20))).unwrap();
    fs::write(&second, "game::start").unwrap();
    let mut view = View {
        files: vec![first, second],
        ..Default::default()
    };
    view.load();
    view.navigate(KeyCode::PageDown);
    assert!(view.visible().take(16).any(|line| line == "game::load"));
    view.navigate(KeyCode::ArrowRight);
    assert!(view.visible().any(|line| line == "game::start"));
}

impl super::Desktop {
    pub(super) fn refresh_reports(&mut self) {
        self.crash_watch = Watch::new();
        self.open_reports(View::open());
    }

    pub(super) fn open_reports(&mut self, report: View) {
        self.script.release_input.set(true);
        self.camera.keys.clear();
        self.editor.release_keys();
        self.buttons = 0;
        self.tap = false;
        if let Some(w) = &mut self.workspace {
            w.release_input(&mut self.editor);
        }
        self.crash_view = Some(report);
    }
}

#[cfg(test)]
mod desktop_tests {
    use super::super::*;
    use amper_client::headless::{Gpu, Headless, HeadlessConfig};

    fn desktop(root: &Path, page: &str, gpu: Gpu) -> Result<Headless<Desktop>, Error> {
        let manifest =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/editor/project.json");
        let project = EditorProject::load(&manifest)?;
        let scene = JsonScene::new(
            root.join("test.json"),
            [("a".into(), Default::default())].into(),
        );
        Headless::new(
            HeadlessConfig {
                size: [1024, 768],
                gpu,
                ..Default::default()
            },
            |cx| {
                let mut d = Desktop::new(cx, project, Box::new(scene), vec![])?;
                d.attach_workspace(manifest, page)?;
                d.editor.select_many(["a".into()]);
                Ok(d)
            },
        )
    }

    fn tap(host: &mut Headless<Desktop>, code: KeyCode) {
        host.key(&KeyStroke::text(code, "", true));
        host.step(1);
        host.key(&KeyStroke::text(code, "", false));
    }

    #[test]
    fn fx5_unfocused_script_preserves_panel_cycle() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let mut host = desktop(dir.path(), "", Gpu::None)?;
        tap(&mut host, F3);
        host.game().editor.clear_panel_focus();
        host.step(1);
        assert!(host.game().script.get());
        assert!(!host.game().script.focused.get());
        host.key(&KeyStroke::text(F4, "", true));
        assert!(host.game().editor.editing_text());
        assert!(host.game().editor.terrain_shortcuts()); // First panel.
        host.key(&KeyStroke::text(F4, "", false));
        host.key(&KeyStroke::text(F4, "", true));
        assert!(!host.game().editor.terrain_shortcuts()); // Second panel.
        Ok(())
    }

    #[test]
    #[allow(unsafe_code)]
    fn fx5_script_step() -> Result<(), Error> {
        for imported in [false, true] {
            for hot in [false, true] {
                let dir = tempfile::tempdir()?;
                let body = "let flag = true;\n\n// Skip this comment.\nlet x = 1;\nlet y = x + 1;";
                let source = if imported {
                    std::fs::write(
                        dir.path().join("math.rhai"),
                        format!("fn twice() {{\n{body}\n}}"),
                    )?;
                    "import \"math\" as m;\nfn physics_process(dt) { m::twice(); }".to_owned()
                } else {
                    format!("fn physics_process(dt) {{\n{body}\n}}")
                };
                let path = dir.path().join("test.amp");
                std::fs::write(&path, &source)?;
                let mut host = desktop(dir.path(), "", Gpu::None)?;
                let mut entity = host.game().scene.read("a").unwrap();
                amper_script::Program::modules(
                    &source,
                    &amper_script::load_modules(&path, &source)?,
                )?
                .attach(&mut entity);
                host.game().scene.apply("a", entity)?;
                if hot {
                    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/hot");
                    std::fs::create_dir(dir.path().join("src"))?;
                    for file in ["Cargo.toml", "src/lib.rs", "src/api.rs"] {
                        std::fs::copy(example.join(file), dir.path().join(file))?;
                    }
                    // SAFETY: the repository's trusted example implements the hot ABI.
                    host.game().hot = Some(unsafe { amper_hot::Reload::watch(dir.path()) }?);
                    for _ in 0..6000 {
                        host.step(1);
                        let game = host.game().hot.as_ref().unwrap();
                        if game.generation > 0 || game.error.is_some() {
                            break;
                        }
                        // wall-clock: poll backoff for the asynchronous frame API.
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    let game = host.game().hot.as_ref().unwrap();
                    assert!(
                        game.generation > 0,
                        "hot load failed or timed out: {:?}",
                        game.error
                    );
                }
                tap(&mut host, F3);
                if imported {
                    // Cycling from math would open z, so F6 must follow F12 history.
                    std::fs::write(dir.path().join("z.rhai"), "")?;
                    tap(&mut host, ArrowDown);
                    tap(&mut host, Home);
                    for _ in 0.."fn physics_process(dt) { m::t".len() {
                        tap(&mut host, ArrowRight);
                    }
                    tap(&mut host, F12);
                }
                tap(&mut host, ArrowDown);
                tap(&mut host, Home);
                for _ in 0..11 {
                    tap(&mut host, ArrowRight);
                }
                host.key(&KeyStroke::text(ShiftLeft, "", true));
                for _ in 0..4 {
                    tap(&mut host, ArrowRight);
                }
                host.key(&KeyStroke::text(ShiftLeft, "", false));
                host.key(&KeyStroke::text(ControlLeft, "", true));
                tap(&mut host, KeyB);
                host.key(&KeyStroke::text(ControlLeft, "", false));
                assert!(
                    host.game().script.points.borrow()[if imported { "math" } else { "" }]
                        .contains(&2)
                );
                if imported {
                    tap(&mut host, F6);
                }
                for (key, line) in [(F10, 2), (F4, 5), (F4, 6)] {
                    tap(&mut host, key);
                    for _ in 0..1000 {
                        if host.game().script.stop.get().0 == line {
                            break;
                        }
                        // wall-clock: poll backoff for the asynchronous frame API.
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        host.step(1);
                    }
                    host.step(1);
                    assert_eq!(
                        host.game().script.stop.get(),
                        (line, imported, true),
                        "{key:?} hot={hot} imported={imported}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn fx4_script_definition() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("test.amp"),
            "import \"math\" as m;\nm::twice(2);",
        )?;
        std::fs::write(dir.path().join("math.rhai"), "fn twice(x) { x+x }")?;
        let mut host = desktop(dir.path(), "", Gpu::None)?;
        tap(&mut host, F3);
        for code in [
            ArrowDown, Home, ArrowRight, ArrowRight, ArrowRight, ArrowRight, F12,
        ] {
            tap(&mut host, code);
        }
        assert!(host.game().crash_view.is_none());
        // Publish a conditional breakpoint in the document F12 opened.
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        tap(&mut host, ArrowRight);
        host.key(&KeyStroke::text(ShiftLeft, "", false));
        host.key(&KeyStroke::text(ControlLeft, "", true));
        tap(&mut host, KeyB);
        assert!(host.game().script.points.borrow()["math"].contains(&1));
        Ok(())
    }

    #[test]
    fn fx4_plugin_and_fallback() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        let mut host = desktop(dir.path(), "", Gpu::None)?;
        tap(&mut host, F12);
        assert!(host.game().crash_view.is_some());
        tap(&mut host, Escape);
        let plugin = dir.path().join("selection");
        std::fs::create_dir(&plugin)?;
        std::fs::write(
            plugin.join("plugin.json"),
            include_str!("../../../amper_plugin/samples/selection/plugin.json")
                .replace("F10", "F12"),
        )?;
        host.game().plugins.registry.reload(&plugin)?;
        tap(&mut host, F1);
        assert!(host.game().help.visible);
        tap(&mut host, F12);
        assert_eq!(
            host.game().scene.read("a").unwrap().transform.translation,
            Vec3::ZERO
        );
        tap(&mut host, Escape);
        tap(&mut host, F12);
        assert_eq!(
            host.game().scene.read("a").unwrap().transform.translation,
            Vec3::Y * 0.25
        );
        assert!(host.game().crash_view.is_none());
        Ok(())
    }

    fn trigger_report(host: &mut Headless<Desktop>, dir: &Path) -> Result<(), Error> {
        let existing = dir.join("previous.trace");
        std::fs::write(&existing, "previous")?;
        host.game().crash_watch = Some(super::Watch {
            dir: dir.into(),
            next: None,
            seen: [existing].into(),
        });
        std::fs::write(dir.join("new.trace"), "test")?;
        // A copied report can retain a timestamp older than the last report.
        std::fs::File::options()
            .write(true)
            .open(dir.join("new.trace"))?
            .set_modified(std::time::SystemTime::UNIX_EPOCH)?;
        host.step(1);
        assert!(
            host.game()
                .crash_view
                .as_ref()
                .unwrap()
                .visible()
                .any(|line| line == "test")
        );
        Ok(())
    }

    #[test]
    fn fx4_script_modifiers() -> Result<(), Error> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("test.amp"), "let x = 1;")?;
        let mut host = desktop(dir.path(), "", Gpu::None)?;
        tap(&mut host, F3);
        host.key(&KeyStroke::text(ShiftLeft, "", true));
        tap(&mut host, ArrowRight);
        host.key(&KeyStroke::text(ShiftLeft, "", false));
        host.key(&KeyStroke::text(ControlLeft, "", true));
        host.step(1);
        trigger_report(&mut host, dir.path())?;
        host.key(&KeyStroke::text(ControlLeft, "", false));
        tap(&mut host, Escape);
        tap(&mut host, KeyB);
        assert!(host.game().script.points.borrow().is_empty());
        Ok(())
    }

    #[test]
    fn fx4_automatic_report() -> Result<(), Error> {
        for page in ["", "xy"] {
            let dir = tempfile::tempdir()?;
            let mut host = desktop(dir.path(), page, Gpu::Any)?;
            host.step(2);
            trigger_report(&mut host, dir.path())?;
            host.step(2);
            assert!(host.game().crash_view.is_some());
            let image = host.try_screenshot()?;
            let cyan = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .enumerate()
                .filter(|(i, p)| {
                    (44..73).contains(&(i / 1024))
                        && i % 1024 > 44
                        && p[2] > 190
                        && p[1] > 170
                        && p[0] < 170
                })
                .count();
            assert!(cyan > 250, "{page}: {cyan} cyan header pixels");
            tap(&mut host, Escape);
            assert!(host.game().crash_view.is_none());
        }
        Ok(())
    }
}
