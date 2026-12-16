use super::*;
#[path = "../../export/process.rs"]
mod process;
pub(super) use self::process::{Job, arguments};
pub(super) fn rows(w: &Workspace) -> Vec<Row> {
    let mut rows = vec![];
    for platform in ["linux", "windows", "macos", "web", "android", "ios"] {
        let args = w.settings["export"][platform].as_str().unwrap_or_default();
        rows.push(Row::new(
            if platform == "ios" {
                "amper export ios (experimental)".to_owned()
            } else {
                format!("amper export {platform}")
            },
            if platform == "ios" {
                format!("Unverified steps in amper export ios --help  {args}")
            } else {
                args.to_owned()
            },
            Op::Run(platform),
        ));
        rows.push(Row::new(
            "Edit preset",
            platform,
            Op::Edit(format!("{platform}={args}")),
        ));
    }
    rows
}
pub(super) fn launch(w: &Workspace, platform: &str) -> Result<Job, Error> {
    if w.job.is_some() {
        return Err("An export is already running".into());
    }
    let args = w.settings["export"][platform].as_str().unwrap_or_default();
    let program = std::env::var_os("AMPER_EXPORT_CLI")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_exe()?);
    if !program.is_absolute() {
        return Err("AMPER_EXPORT_CLI needs an absolute executable path".into());
    }

    process::start(w.root(), platform, args, program)
}

#[test]
fn ios_export_is_labelled_experimental() -> Result<(), Error> {
    let root = tempfile::tempdir()?;
    let manifest = root.path().join("project.json");
    fs::write(&manifest, b"{}")?;
    let w = Workspace::new(manifest)?;
    assert!(rows(&w).iter().any(|r| matches!(r.op, Op::Run("ios"))
        && r.title.contains("experimental")
        && r.hint.contains("amper export ios --help")));
    Ok(())
}
