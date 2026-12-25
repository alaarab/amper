//! `amper art export`: the `.glb` and animation sidecar from the saved `.blend`, through the
//! shared exporter, or through the unit's own `export.script` when it bakes or thins the model
//! in ways the shared one does not.

use std::path::Path;

use serde::Serialize;

use super::{
    Result, Unit,
    blender::Blender,
    config::{ClipSpec, Event},
};

#[derive(Serialize)]
struct Job<'a> {
    name: &'a str,
    export_dir: String,
    fps: u16,
    clips: Vec<Clip<'a>>,
    armature: Option<&'a str>,
    bake: Option<&'a super::config::Bake>,
    lods: Option<&'a [u32]>,
    texture: Option<String>,
    material_extras: &'a serde_json::Map<String, serde_json::Value>,
    feet: Option<&'a [String; 2]>,
    toes: Option<&'a [String; 2]>,
    result: String,
}

#[derive(Serialize)]
pub(super) struct Clip<'a> {
    action: &'a str,
    name: &'a str,
    #[serde(rename = "loop")]
    looped: bool,
    events: &'a [Event],
    strike: Option<[f32; 2]>,
    cycle_speed: Option<f32>,
}

impl<'a> From<&'a ClipSpec> for Clip<'a> {
    fn from(clip: &'a ClipSpec) -> Self {
        Self {
            name: &clip.name,
            action: clip.action(),
            looped: clip.looped,
            events: &clip.events,
            strike: clip.strike,
            cycle_speed: clip.cycle_speed,
        }
    }
}

/// Convert the built scene to a GLB and any animation sidecar using the selected Blender
/// exporter.
///
/// # Errors
///
/// Reports missing inputs, exporter failures and output errors.
pub fn run(unit: &Unit, summary: &mut super::Summary) -> Result<()> {
    unit.require(&unit.blend(), "build")?;
    let blender = Blender::find()?;
    let path = |path: &Path| blender.path(path);
    let config = &unit.config;
    let export_dir = unit.export_dir();
    std::fs::create_dir_all(&export_dir)
        .map_err(|error| format!("{}: {error}", export_dir.display()))?;
    clear_previous_export(unit)?;
    if let Some(script) = &config.export.script {
        let args = config
            .export
            .args
            .iter()
            .map(|arg| unit.expand(arg, &path))
            .collect::<Result<Vec<_>>>()?;
        blender.run_own_script(
            unit,
            "export",
            &unit.blend(),
            &unit.dir.join(script),
            &args,
            summary,
        )?;
        summary.say(format_args!("export: ran {}", script.display()));
    } else {
        let texture = match unit.texture()? {
            Some(file) => {
                unit.require(&file, "build")?;
                Some(path(&file)?)
            }
            None => None,
        };
        let job = Job {
            name: unit.name(),
            export_dir: path(&export_dir)?,
            fps: config.fps,
            clips: config.clips.iter().map(Clip::from).collect(),
            armature: config.export.armature.as_deref(),
            bake: config.export.bake.as_ref(),
            lods: config.export.lods.as_deref(),
            texture,
            material_extras: &config.export.material_extras,
            feet: config.skeleton.feet.as_ref(),
            toes: config.skeleton.toes.as_ref(),
            result: path(&export_dir.join("report.json"))?,
        };
        let done = blender.run_script(
            unit,
            "export",
            Some(&unit.blend()),
            "export_unit.py",
            &job,
            summary,
        )?;
        summary.say(format_args!("{done}"));
    }
    unit.require(&unit.glb(), "export")?;
    if let Some(sidecar) = unit.sidecar() {
        unit.require(&sidecar, "export")?;
    }
    summary.say(format_args!("{}", unit.glb().display()));
    summary.artifact("glb", &unit.glb());
    if let Some(path) = unit.sidecar() {
        summary.artifact("sidecar", &path);
    }
    if config.export.script.is_none() {
        summary.artifact("report", &export_dir.join("report.json"));
    }
    Ok(())
}

fn clear_previous_export(unit: &Unit) -> Result<()> {
    // A static export must also remove the sidecar discovered by the model reader.
    let glb = unit.glb();
    for stale in [glb.with_extension("anim.json"), glb] {
        if let Err(error) = std::fs::remove_file(&stale)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("{}: {error}", stale.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn removing_the_last_clip_clears_the_previous_sidecar() {
        let out = std::env::temp_dir().join(format!("static-export-{}", std::process::id()));
        let mut unit = Unit::load(&super::super::sample_dir(), Some(&out)).unwrap();
        fs::create_dir_all(unit.export_dir()).unwrap();
        let sidecar = unit.sidecar().unwrap();
        fs::write(&sidecar, "old animation").unwrap();
        fs::write(unit.glb(), "old mesh").unwrap();
        unit.config.clips.clear();
        assert!(unit.sidecar().is_none());
        clear_previous_export(&unit).unwrap();
        assert!(!sidecar.exists());
        assert!(!unit.glb().exists());
        fs::remove_dir_all(out).unwrap();
    }
}
