//! Read-only setup checks. Keep checking independent inputs after an error.
use std::path::Path;

use super::{Result, Unit, UnitConfig, absolute, blender::Blender};

/// Check unit configuration, dependencies and output readiness without launching Blender or
/// writing files.
///
/// # Errors
///
/// Reports setup problems found by the independent checks.
pub fn run(
    dir: &Path,
    out: Option<&Path>,
    profile: Option<&Path>,
    summary: &mut super::Summary,
) -> Result<()> {
    let dir = absolute(dir)?;
    let mut config = UnitConfig::read(&dir);
    let mut selected = None;
    let mut profile_error = None;
    if let Some(file) = profile {
        match super::profile::load(&dir, file) {
            Ok((merged, info)) => {
                config = Ok(merged);
                selected = Some(info);
            }
            Err(error) => profile_error = Some(error),
        }
    }
    let unit = config.and_then(|cfg| Unit::from_config(dir.clone(), out, cfg, selected));
    let mut out = absolute(out.unwrap_or(&dir.join("out")))?;
    let mut kit_error = None;
    if let Ok(unit) = &unit {
        out = unit.out.clone();
        summary.profile = unit.profile_name().map(str::to_owned);
        summary.name = Some(unit.name().into());
        summary.budgets = Some(unit.config.budgets.clone());
        match super::kits::resolve(&unit.config.build.kits) {
            Ok(kits) => {
                if let Some(missing) = kits
                    .iter()
                    .flat_map(|kit| &kit.imports)
                    .find(|path| !path.is_dir())
                {
                    kit_error = Some(format!("missing python_path folder {}", missing.display()));
                }
                if summary.json {
                    match super::provenance::snapshot(unit, &kits) {
                        Ok(record) => summary.provenance = Some(record),
                        Err(error) => summary.say(format_args!("provenance unavailable: {error}")),
                    }
                }
            }
            Err(error) => kit_error = Some(error),
        }
    }
    let output_error = Unit::check_out(&dir, &out, summary.profile.as_deref()).err();
    let mut failed = false;
    let mut line = |label: &str, problem: Option<String>| {
        if let Some(message) = problem {
            failed = true;
            summary.say(format_args!(
                "problem: {label} ({})",
                message.replace(['\r', '\n'], " ")
            ));
        } else {
            summary.say(format_args!("ok: {label}"));
        }
    };
    match super::blender::status() {
        Ok(status) => summary.say(format_args!("{status}")),
        Err(error) => line("slots", Some(error)),
    }
    if let Some(file) = profile {
        line(&format!("profile {}", file.display()), profile_error);
    }
    match unit {
        Err(error) => line("art.json", Some(error)),
        Ok(unit) => {
            let texture = unit.texture()?.filter(|path| !path.starts_with(&unit.out));
            let config = unit.config;
            line("build.kits", kit_error);
            for path in &config.build.inputs {
                line(
                    &format!("build.inputs {}", path.display()),
                    (!dir.join(path).exists()).then(|| "missing input".into()),
                );
            }
            let problems = config.validate(None);
            line(
                "art.json",
                (!problems.is_empty()).then(|| problems.join(", ")),
            );
            let mut input = |label: &str, path: &Path, folder: bool| {
                let path = dir.join(path);
                let issue = if folder {
                    (!path.is_dir()).then(|| "missing folder".into())
                } else {
                    (!path.is_file()).then(|| "missing file".into())
                };
                line(&format!("{label} {}", path.display()), issue);
            };
            input("build.script", &config.build.script, false);
            if let Some(script) = &config.export.script {
                input("export.script", script, false);
            }
            for path in &config.build.python_path {
                input("build.python_path", path, true);
            }
            if let Some(path) = texture {
                input("export.texture", &path, false);
            }
            for path in &config.references {
                input("reference", path, false);
            }
        }
    }
    match Blender::find() {
        Ok(blender) => {
            let path = blender.exe;
            #[cfg(unix)]
            let issue = {
                use std::os::unix::fs::PermissionsExt;
                (!path
                    .metadata()
                    .is_ok_and(|m| m.permissions().mode() & 0o111 != 0))
                .then(|| "not executable".into())
            };
            #[cfg(not(unix))]
            let issue = None;
            line(&format!("Blender {}", path.display()), issue);
        }
        Err(error) => line("Blender", Some(error)),
    }
    line(&format!("output {}", out.display()), output_error);
    line(
        "gameview (golden)",
        (!cfg!(feature = "golden")).then(|| "build with --features golden".into()),
    );
    if failed {
        Err("setup checks failed".into())
    } else {
        Ok(())
    }
}
