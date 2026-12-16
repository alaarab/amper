//! `amper art`: the shared art pipeline. A unit is a folder with a Blender `build.py` and an
//! `art.json`; each step reads what the one before it wrote under the unit's output folder.
//!
//! ```text
//! build     build.py in headless Blender            -> out/<name>.blend
//! export    the shared exporter (or the unit's own) -> out/export/<name>.glb, .anim.json, report.json
//! check     budgets, clips, loop flags, skeleton    -> out/check.json   (fails on any problem)
//! review    turntable and key poses, references     -> out/review/sheet.png
//! critique  a packet for an independent critic      -> out/critique/
//! pack      the engine's packer                     -> out/pack/<name>.zpak
//! gameview  the pack through the engine's renderer  -> out/gameview/gameview.png
//! portrait  icons from the pack                    -> out/portrait/
//! ```
//!
//! The Blender side is the Python in `blender/`, compiled into the tool and written next to
//! the output on each run, so the tool and its scripts always match. `docs/art-pipeline.md`
//! is the guide.

mod blender;
mod build;
mod changed;
mod check;
mod config;
mod critique;
mod doctor;
mod export;
#[cfg(feature = "golden")]
mod gameview;
mod kits;
mod pack;
#[cfg(feature = "golden")]
mod portrait;
mod profile;
mod provenance;
mod review;
mod sheet;
mod summary;
mod watch;

use summary::Summary;

use std::{
    fs,
    path::{Path, PathBuf},
};

pub use config::UnitConfig;

/// The file that marks a folder as `amper art` output. The steps replace and delete files in
/// their output folder, so the tool writes only into a folder that has this file, or one it
/// creates or finds empty (and then marks).
const MARKER: &str = ".amper-art-out";

const BACKENDS: [&str; 3] = ["lavapipe", "gl", "any"];

pub(crate) type Result<T> = std::result::Result<T, String>;

fn usage() -> String {
    format!(
        "usage: amper art <step> <unit-dir> [options]
       amper art status    show Blender slots, load and limit
steps in order: {}
  all            run the entire sequence
  watch          rebuild the unit on source edits
  doctor         verify setup without launching Blender or writing files
  --out DIR      use a new, empty or previously marked output folder
  --profile FILE apply overrides and default to out-<profile> instead of out
  --backend lavapipe|gl|any  select the engine renderer (requires golden)
  --changed      skip steps with matching inputs and outputs
  --draft        render a quick sheet and omit the critic packet during a full run
  --json         write one summary to stdout and progress to stderr
  --help, -h     show this usage",
        STEPS.join(" ")
    )
}

const STEPS: [&str; 8] = [
    "build", "export", "check", "review", "critique", "pack", "gameview", "portrait",
];

/// Dispatch arguments following `amper art`. Use `status` alone to inspect Blender slots
/// or pass a step and a unit directory. `all` runs the eight steps above in order.
/// `doctor` checks setup without launching Blender. `watch` polls every 250 ms and
/// runs build, export, check and pack after two matching samples. It rejects `--json`.
///
/// Output defaults to `out` or `out-<profile>` with `--profile FILE`. Override it with
/// `--out DIR`. Use `--changed` to reuse matching inputs and outputs. Only `review`
/// and `all` accept `--draft`, which skips critique during a full run. Engine renders
/// require `golden`. The backend defaults to `any` on macOS and `lavapipe` elsewhere.
/// `--backend` also accepts `gl`. With `--json`, stdout carries one summary.
pub fn command(args: &[String]) -> std::process::ExitCode {
    let mut summary = Summary::new(args.iter().any(|arg| arg == "--json"));
    let result = execute(args, &mut summary);
    summary.finish(result)
}

fn execute(args: &[String], summary: &mut Summary) -> Result<()> {
    let mut draft = false;
    let mut changed = false;
    if matches!(args, [arg] if arg == "status") {
        summary.say(format_args!("{}", blender::status()?));
        return Ok(());
    }
    let mut step = None;
    let mut dir = None;
    let mut out = None;
    let mut profile = None;
    // macOS builds use Metal and have no Vulkan backend.
    let mut backend = if cfg!(target_os = "macos") {
        "any"
    } else {
        "lavapipe"
    }
    .to_owned();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                summary.say(format_args!("{}", usage()));
                return Ok(());
            }
            "--json" => {}
            "--draft" => draft = true,
            "--changed" => changed = true,
            "--out" => out = Some(PathBuf::from(args.next().ok_or("--out needs a folder")?)),
            "--profile" => profile = Some(Path::new(args.next().ok_or("--profile needs a file")?)),
            "--backend" => backend = args.next().ok_or("--backend needs a name")?.clone(),
            flag if flag.starts_with('-') => {
                return Err(format!("unknown option {flag}\n{}", usage()));
            }
            _ if step.is_none() => step = Some(arg.as_str()),
            _ if dir.is_none() => dir = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected argument {arg}\n{}", usage())),
        }
    }
    let (Some(step), Some(dir)) = (step, dir) else {
        return Err(usage());
    };
    if draft && !matches!(step, "review" | "all") {
        return Err("--draft requires review or all".into());
    }
    if !BACKENDS.contains(&backend.as_str()) {
        return Err(format!(
            "unknown backend {backend} (expected lavapipe, gl or any)"
        ));
    }
    if step == "watch" {
        if summary.json {
            return Err("watch prints a line per rebuild and does not support --json".into());
        }
        return watch::run(&dir, out.as_deref(), profile);
    }
    if step == "doctor" {
        return summary.step(step, |summary| {
            doctor::run(&dir, out.as_deref(), profile, summary)
        });
    }
    let steps: &[&str] = match step {
        "all" => &STEPS,
        _ => STEPS
            .iter()
            .position(|known| *known == step)
            .map(|index| &STEPS[index..=index])
            .ok_or_else(|| format!("unknown step {step}\n{}", usage()))?,
    };
    blender::slots_from_env()?;
    let unit = Unit::with_profile(&dir, out.as_deref(), profile)?;
    summary.name = Some(unit.name().into());
    summary.budgets = Some(unit.config.budgets.clone());
    summary.profile = unit.profile_name().map(str::to_owned);
    let _writer = if step != "portrait" || !unit.config.portraits.is_empty() {
        Some(unit.claim_out(false)?)
    } else {
        None
    };
    if summary.json && !matches!(step, "build" | "all") {
        summary.provenance = blender::read_json(&unit.out.join(provenance::FILE)).ok();
    }
    for &step in steps {
        if step == "portrait" && unit.config.portraits.is_empty() {
            summary.skip_silently(step);
            continue;
        }
        if draft && step == "critique" {
            summary.skip(step, "critique requires a final review sheet");
            continue;
        }
        if steps.len() > 1 {
            summary.say(format_args!("== {step}"));
        }
        #[cfg(not(feature = "golden"))]
        if matches!(step, "gameview" | "portrait") {
            summary.skip(
                step,
                "this step renders through the engine, which this build of amper leaves out; \
                 build it with `cargo build -p amper_tools --features golden --bin amper`",
            );
            continue;
        }
        run_step(&unit, step, &backend, draft, changed, summary)?;
    }
    Ok(())
}

fn run_step(
    unit: &Unit,
    step: &str,
    backend: &str,
    draft: bool,
    changed: bool,
    summary: &mut Summary,
) -> Result<()> {
    let receipt = if changed {
        match changed::Step::new(unit, step, draft, backend) {
            Ok(receipt) if receipt.matches() => {
                if step == "build" && summary.json {
                    summary.provenance =
                        Some(blender::read_json(&unit.out.join(provenance::FILE))?);
                }
                summary.skip(step, &format!("{step} unchanged"));
                return Ok(());
            }
            Ok(receipt) => Some(receipt),
            Err(error) if step == "check" => {
                return summary.step(step, |summary| check::failed(unit, summary, error));
            }
            Err(error) => return summary.step(step, |_| Err(error)),
        }
    } else {
        None
    };
    summary.step(step, |summary| {
        if let Some(receipt) = &receipt {
            receipt.invalidate()?;
        }
        match step {
            "build" => build::run(unit, summary),
            "export" => export::run(unit, summary),
            "check" => check::run(unit, changed, summary),
            "review" => review::run(unit, draft, summary),
            "critique" => critique::run(unit, summary),
            "pack" => pack::run(unit, changed, summary),
            #[cfg(feature = "golden")]
            "gameview" => gameview::run(unit, backend, summary),
            #[cfg(feature = "golden")]
            "portrait" => portrait::run(unit, backend, summary),
            _ => unreachable!("steps come from STEPS"),
        }?;
        if let Some(receipt) = receipt {
            receipt.save()?;
        }
        Ok(())
    })
}

/// A unit folder, its settings and its output location.
pub struct Unit {
    /// Absolute directory containing `art.json`. The build script may live elsewhere.
    pub dir: PathBuf,
    /// Settings with any selected profile applied. The doctor command can inspect them before
    /// validation.
    pub config: UnitConfig,
    /// Absolute output directory. Keep source inputs outside it because build steps can replace or
    /// delete its contents.
    pub out: PathBuf,
    profile: Option<profile::Profile>,
}

impl Unit {
    /// Resolve paths and validate a unit without profile overrides, defaulting output to `out`
    /// under the unit.
    ///
    /// # Errors
    ///
    /// Reports path resolution, configuration read and validation failures.
    #[cfg(test)]
    pub fn load(dir: &Path, out: Option<&Path>) -> Result<Self> {
        Self::with_profile(dir, out, None)
    }

    fn with_profile(dir: &Path, out: Option<&Path>, file: Option<&Path>) -> Result<Self> {
        let dir = absolute(dir)?;
        let (config, profile) = match file {
            Some(file) => {
                let (config, profile) = profile::load(&dir, file)?;
                (config, Some(profile))
            }
            None => (UnitConfig::load(&dir)?, None),
        };
        Self::from_config(dir, out, config, profile)
    }

    fn from_config(
        dir: PathBuf,
        out: Option<&Path>,
        config: UnitConfig,
        profile: Option<profile::Profile>,
    ) -> Result<Self> {
        let folder = profile
            .as_ref()
            .map_or_else(|| "out".into(), |p| format!("out-{}", p.name));
        let out = absolute(out.unwrap_or(&dir.join(folder)))?;
        Ok(Self {
            dir,
            config,
            out,
            profile,
        })
    }

    fn profile_name(&self) -> Option<&str> {
        self.profile.as_ref().map(|p| p.name.as_str())
    }

    /// File stem shared by the Blender scene, exported model and packed asset.
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// Readies OUT for the steps: a folder holding [`MARKER`] is used as it is; a missing or
    /// empty one is created and marked; any other folder is refused, untouched.
    fn claim_out(&self, wait: bool) -> Result<fs::File> {
        let marker = self.out.join(MARKER);
        if !marker.is_file() {
            Self::check_out(&self.dir, &self.out, self.profile_name())?;
        }
        fs::create_dir_all(&self.out)
            .map_err(|error| format!("{}: {error}", self.out.display()))?;
        let fail = |error: std::io::Error| format!("{}: {error}", marker.display());
        let (mut file, new) = match fs::File::create_new(&marker) {
            Ok(file) => (file, true),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                (fs::File::open(&marker).map_err(fail)?, false)
            }
            Err(e) => return Err(fail(e)),
        };
        // Watch must not lose a save while a one-shot command owns the output.
        if wait {
            file.lock().map_err(fail)?;
        } else {
            file.try_lock()
                .map_err(|e| format!("cannot lock art output {}: {e}", self.out.display()))?;
        }
        if !new {
            use std::io::Read;
            let mut text = String::new();
            file.read_to_string(&mut text).map_err(fail)?;
            Self::check_profile(&self.out, self.profile_name(), &text)?;
            return Ok(file);
        }
        let mut text = String::from(
            "amper art output: amper art replaces and deletes files in this folder.\n",
        );
        if let Some(name) = self.profile_name() {
            text.push_str(&format!("profile: {name}\n"));
        }
        use std::io::Write;
        file.write_all(text.as_bytes()).map_err(fail)?;
        Ok(file)
    }

    fn check_profile(out: &Path, profile: Option<&str>, text: &str) -> Result<()> {
        let previous = text.lines().find_map(|line| line.strip_prefix("profile: "));
        if previous != profile {
            return Err(format!(
                "{} was made with {}. Choose another --out folder",
                out.display(),
                previous.map_or_else(|| "no profile".into(), |name| format!("profile {name}"))
            ));
        }
        Ok(())
    }

    fn check_out(dir: &Path, out: &Path, profile: Option<&str>) -> Result<()> {
        let marker = out.join(MARKER);
        if marker.is_file() {
            let text =
                fs::read_to_string(&marker).map_err(|e| format!("{}: {e}", marker.display()))?;
            return Self::check_profile(out, profile, &text);
        }
        let has_files = match fs::read_dir(out) {
            Ok(mut entries) => entries.next().is_some(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(format!("{}: {error}", out.display())),
        };
        if has_files {
            let way_out = if out == dir.join("out") {
                "delete it, or give --out a new or empty folder"
            } else {
                "give --out a new or empty folder, or leave --out off to use <unit>/out"
            };
            return Err(format!(
                "{} has files in it and was not made by amper art (it has no {MARKER} file). \
                 The steps replace and delete files in their output folder, so {way_out}",
                out.display()
            ));
        }
        Ok(())
    }

    /// Blender scene written by the build step and consumed by export and review.
    pub fn blend(&self) -> PathBuf {
        self.out.join(format!("{}.blend", self.name()))
    }

    /// Directory for the exported model, optional sidecar and export report.
    pub fn export_dir(&self) -> PathBuf {
        self.out.join("export")
    }

    /// Binary glTF path read by the check and pack steps.
    pub fn glb(&self) -> PathBuf {
        self.export_dir().join(format!("{}.glb", self.name()))
    }

    /// The sidecar the export writes; a static unit has none.
    pub fn sidecar(&self) -> Option<PathBuf> {
        let path = self.export_dir().join(format!("{}.anim.json", self.name()));
        (!self.config.clips.is_empty()).then_some(path)
    }

    /// Packed model destination under the output's `pack` directory.
    pub fn zpak(&self) -> PathBuf {
        self.out.join("pack").join(format!("{}.zpak", self.name()))
    }

    /// Directory containing the draft and final review images.
    pub fn review_dir(&self) -> PathBuf {
        self.out.join("review")
    }

    /// Quick preview path kept separate from the final review sheet.
    pub fn draft(&self) -> PathBuf {
        self.review_dir().join("draft.png")
    }

    /// Final review PNG used to prepare the critique packet.
    pub fn sheet(&self) -> PathBuf {
        self.review_dir().join("sheet.png")
    }

    /// Directory for the critic's prompt, review sheet and reference images.
    pub fn critique_dir(&self) -> PathBuf {
        self.out.join("critique")
    }

    /// Job files, logs and the Blender scripts.
    pub fn work_dir(&self) -> PathBuf {
        self.out.join(".work")
    }

    fn texture(&self) -> Result<Option<PathBuf>> {
        let export = &self.config.export;
        if export.script.is_some() {
            return Ok(None);
        }
        export
            .texture
            .as_ref()
            .map(|text| {
                self.expand(text, &|path| Ok(path.display().to_string()))
                    .map(|path| self.dir.join(path))
            })
            .transpose()
    }

    /// Resolve configured reference paths against the unit directory in display order.
    pub fn references(&self) -> Vec<PathBuf> {
        self.config
            .references
            .iter()
            .map(|path| self.dir.join(path))
            .collect()
    }

    /// Replaces `{out}`, `{export}`, `{unit}` and `{name}`, writing paths with `path`.
    pub fn expand(&self, text: &str, path: &dyn Fn(&Path) -> Result<String>) -> Result<String> {
        let mut text = text.to_owned();
        for (token, value) in [
            ("{out}", path(&self.out)?),
            ("{export}", path(&self.export_dir())?),
            ("{unit}", path(&self.dir)?),
            ("{name}", self.name().to_owned()),
        ] {
            text = text.replace(token, &value);
        }
        Ok(text)
    }

    fn require(&self, path: &Path, made_by: &str) -> Result<()> {
        if path.is_file() {
            Ok(())
        } else {
            Err(format!(
                "no {}; run `amper art {made_by} {}` first",
                path.display(),
                self.dir.display()
            ))
        }
    }
}

fn absolute(path: &Path) -> Result<PathBuf> {
    std::path::absolute(path).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
pub(crate) fn sample_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/art/bobbin")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_output_writers_are_excluded() {
        let out = std::env::temp_dir().join(format!("art-owner-{}", std::process::id()));
        let unit = Unit::load(&sample_dir(), Some(&out)).unwrap();
        let writer = unit.claim_out(false).unwrap();
        assert!(unit.claim_out(false).is_err());
        drop(writer);
        // A test elsewhere in this binary can fork a child process while the
        // writer is open; the child holds a copy of the lock until it execs.
        let mut relock = unit.claim_out(false);
        // Hang guard: give up after 60 s.
        for _ in 0..3000 {
            if relock.is_ok() {
                break;
            }
            // wall-clock: poll backoff until the child execs and drops its copy of the lock.
            std::thread::sleep(std::time::Duration::from_millis(20));
            relock = unit.claim_out(false);
        }
        relock.unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn changed_missing_input_records_failed_step() {
        let out = std::env::temp_dir().join(format!("art-json-{}", std::process::id()));
        let mut summary = Summary::new(true);
        let error = execute(
            &[
                "export".into(),
                sample_dir().display().to_string(),
                "--out".into(),
                out.display().to_string(),
                "--changed".into(),
            ],
            &mut summary,
        )
        .unwrap_err();
        let data = serde_json::to_value(summary).unwrap();
        fs::remove_dir_all(out).unwrap();
        assert_eq!(data["steps"][0]["status"], "failed");
        assert!(error.contains("amper art build"), "{error}");
    }

    #[test]
    fn tokens_expand_to_the_unit_paths() {
        let unit = Unit::load(&sample_dir(), Some(Path::new("/tmp/art-out"))).unwrap();
        let plain = |path: &Path| Ok(path.display().to_string());
        assert_eq!(
            unit.expand("{out}/x {export} {name}", &plain).unwrap(),
            "/tmp/art-out/x /tmp/art-out/export bobbin"
        );
        assert!(
            unit.expand("{unit}", &plain)
                .unwrap()
                .ends_with("tests/art/bobbin")
        );
    }

    #[test]
    fn usage_lists_each_step_and_option_once() {
        let help = usage();
        assert_eq!(help.matches(&STEPS.join(" ")).count(), 1);
        for name in STEPS.into_iter().chain([
            "doctor",
            "watch",
            "all",
            "status",
            "--out",
            "--backend",
            "--draft",
            "--json",
            "--profile",
            "--help",
            "-h",
        ]) {
            assert_eq!(
                help.split_whitespace()
                    .filter(|word| word.trim_end_matches(',') == name)
                    .count(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn an_unknown_step_lists_the_steps() {
        let error = execute(
            &["polish".into(), sample_dir().display().to_string()],
            &mut Summary::default(),
        )
        .unwrap_err();
        assert!(error.contains("unknown step polish"), "{error}");
        assert!(
            error.contains("build export check review critique pack gameview"),
            "{error}"
        );
    }
}
