//! Sample before each synchronous build so a save during Blender queues another pass.
use super::{Result, Summary, Unit, blender, kits, run_step};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

type Inputs = BTreeMap<PathBuf, (SystemTime, u64)>;

fn collect(path: &Path, files: &mut Inputs, visited: &mut BTreeSet<PathBuf>) -> Result<()> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let meta = fs::metadata(path).map_err(fail)?;
    if meta.is_file() {
        files.insert(
            path.to_owned(),
            (meta.modified().map_err(fail)?, meta.len()),
        );
    } else if meta.is_dir()
        && !path.join(super::MARKER).is_file()
        && visited.insert(path.canonicalize().map_err(fail)?)
    {
        for entry in fs::read_dir(path).map_err(fail)? {
            let entry = entry.map_err(fail)?;
            let name = entry.file_name();
            if name != "__pycache__" && !name.to_string_lossy().starts_with('.') {
                collect(&entry.path(), files, visited)?;
            }
        }
    }
    Ok(())
}

fn inputs(unit: &Unit, profile: Option<&Path>) -> Result<Inputs> {
    let mut files = Inputs::new();
    let mut visited = BTreeSet::new();
    let build = &unit.config.build;
    collect(&unit.dir, &mut files, &mut visited)?;
    if let Some(path) = profile {
        collect(path, &mut files, &mut visited)?;
    }
    for input in build
        .inputs
        .iter()
        .chain(&build.python_path)
        .chain([&build.script])
    {
        collect(&unit.dir.join(input), &mut files, &mut visited)?;
    }
    if let Some(script) = &unit.config.export.script {
        collect(&unit.dir.join(script), &mut files, &mut visited)?;
    }
    if let Some(folder) = std::env::var_os("AMPER_ART_PYTHON") {
        collect(Path::new(&folder), &mut files, &mut visited)?;
    }
    if let Some(path) = unit.texture()?
        && !path.starts_with(&unit.out)
    {
        collect(&path, &mut files, &mut visited)?;
    }
    for kit in kits::resolve(&build.kits)? {
        collect(&kit.folder, &mut files, &mut visited)?;
        for path in kit.imports {
            collect(&path, &mut files, &mut visited)?;
        }
    }
    Ok(files)
}

#[derive(Default)]
struct Changes {
    last: Option<Result<Inputs>>,
    pending: bool,
}

impl Changes {
    // Require two identical samples, including after atomic renames and read failures.
    fn ready(&mut self, sample: Result<Inputs>) -> bool {
        if self.last.as_ref() != Some(&sample) {
            self.last = Some(sample);
            self.pending = true;
            false
        } else {
            std::mem::take(&mut self.pending)
        }
    }
}

/// Runs each step with `--changed`: a step whose inputs and outputs are unchanged is skipped.
fn rebuild(unit: &Unit) -> Result<String> {
    let _writer = unit.claim_out(true)?;
    let mut summary = Summary::quiet();
    for step in ["build", "export", "check", "pack"] {
        run_step(unit, step, "any", false, true, &mut summary)?;
    }
    Ok(unit.zpak().display().to_string())
}

#[allow(
    clippy::disallowed_methods,
    reason = "report elapsed time for each art rebuild"
)]
pub(super) fn run(dir: &Path, out: Option<&Path>, profile: Option<&Path>) -> Result<()> {
    blender::slots_from_env()?;
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    // One OS lock per source tree, even across watchers using different output folders.
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut key = DefaultHasher::new();
    dir.hash(&mut key);
    let lock_path = std::env::temp_dir().join(format!("amper-watch-{:016x}.lock", key.finish()));
    let lock = fs::File::options()
        .create(true)
        .append(true)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    lock.try_lock()
        .map_err(|e| format!("cannot watch {} exclusively: {e}", dir.display()))?;
    let mut changes = Changes::default();
    loop {
        let start = Instant::now();
        let unit = Unit::with_profile(&dir, out, profile);
        let sample = unit
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|unit| inputs(unit, profile));
        if changes.ready(sample) {
            let result = match changes.last.as_ref() {
                Some(Err(error)) => format!("failed: {error}"),
                _ => unit
                    .and_then(|unit| rebuild(&unit))
                    .unwrap_or_else(|e| format!("failed: {e}")),
            };
            println!(
                "art watch {:.2}s {}",
                start.elapsed().as_secs_f64(),
                result.replace(['\r', '\n'], " ")
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_quiet_and_reports_each_error_once() {
        let mut changes = Changes::default();
        assert!(!changes.ready(Ok(Inputs::new())));
        assert!(!changes.ready(Err("partial".into())));
        assert!(changes.ready(Err("partial".into())));
        assert!(!changes.ready(Err("partial".into())));
        assert!(!changes.ready(Ok(Inputs::new())));
        assert!(changes.ready(Ok(Inputs::new())));
        assert!(!changes.ready(Ok(Inputs::new())));
    }

    #[test]
    fn detects_unit_and_kit_edits_but_ignores_outputs() {
        let root = std::env::temp_dir().join(format!("art-watch-{}", std::process::id()));
        let out = root.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join(super::super::MARKER), "").unwrap();
        let snapshot = || {
            let mut files = Inputs::new();
            collect(&root, &mut files, &mut BTreeSet::new()).unwrap();
            files
        };
        for source in [
            "art.json",
            "build.py",
            "kit/helper.py",
            "textures/paint.png",
        ] {
            let path = root.join(source);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "first").unwrap();
            let before = snapshot();
            fs::write(path, "edited").unwrap();
            assert_ne!(before, snapshot());
        }
        let before = snapshot();
        fs::write(out.join("actor.zpak"), "packed").unwrap();
        assert_eq!(before, snapshot());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn watches_external_export_script() {
        let path = std::env::temp_dir().join(format!("export-{}.py", std::process::id()));
        fs::write(&path, "export").unwrap();
        let mut unit = Unit::load(&super::super::sample_dir(), None).unwrap();
        unit.config.export.script = Some(path.clone());
        let sample = inputs(&unit, None).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(sample.contains_key(&path));
    }
}
