//! `amper art build`: the unit's `build.py` in headless Blender, saved as `OUT/<name>.blend`.

use serde::Serialize;
use serde_json::json;

use super::{
    Result, Unit,
    blender::{Blender, write_json},
    export::Clip,
    kits,
};

#[derive(Serialize)]
struct Job {
    name: String,
    script: String,
    context: String,
    out: String,
    args: Vec<String>,
    python_path: Vec<String>,
    fps: u16,
    /// `export.armature`: the rig to summarize when the scene has several.
    armature: Option<String>,
    result: String,
}

/// Run the build script in headless Blender and record the saved scene and input provenance.
///
/// # Errors
///
/// Reports missing dependencies, script failures and output errors.
pub fn run(unit: &Unit, summary: &mut super::Summary) -> Result<()> {
    let kits = kits::resolve(&unit.config.build.kits)?;
    let blender = Blender::find()?;
    let record = super::provenance::snapshot(unit, &kits)?;
    let path = |path: &std::path::Path| blender.path(path);
    let config = &unit.config;
    let result = unit.work_dir().join("build.json");
    // A failed build must not leave the last one's summary for `review` to read.
    if result.exists() {
        std::fs::remove_file(&result).map_err(|error| format!("{}: {error}", result.display()))?;
    }
    let context = unit.work_dir().join("context.json");
    let folders = kits
        .iter()
        .map(|kit| Ok(json!({"name":kit.name,"version":kit.version,"folder":path(&kit.folder)?})))
        .collect::<Result<Vec<_>>>()?;
    write_json(
        &context,
        &json!({
            "unit":unit.name(),"profile":unit.profile_name(),"palette":config.palette,
            "clips":config.clips.iter().map(Clip::from).collect::<Vec<_>>(),"kits":folders
        }),
    )?;
    let script = unit.dir.join(&config.build.script);
    let mut imports = vec![path(script.parent().unwrap_or(&unit.dir))?];
    for folder in &config.build.python_path {
        imports.push(path(&unit.dir.join(folder))?);
    }
    for folder in kits.iter().flat_map(|kit| &kit.imports) {
        imports.push(path(folder)?);
    }
    let job = Job {
        context: path(&context)?,
        name: unit.name().into(),
        script: path(&script)?,
        out: path(&unit.out)?,
        args: config
            .build
            .args
            .iter()
            .map(|arg| unit.expand(arg, &path))
            .collect::<Result<_>>()?,
        python_path: imports,
        fps: config.fps,
        armature: config.export.armature.clone(),
        result: path(&result)?,
    };
    let done = blender.run_script(unit, "build", None, "run_build.py", &job, summary)?;
    unit.require(&unit.blend(), "build")?;
    write_json(&unit.out.join(super::provenance::FILE), &record)?;
    summary.provenance = Some(record);
    summary.artifact("provenance", &unit.out.join(super::provenance::FILE));
    summary.say(format_args!("{done}: {}", unit.blend().display()));
    summary.artifact("blend", &unit.blend());
    Ok(())
}
