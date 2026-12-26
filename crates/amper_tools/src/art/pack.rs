//! `amper art pack`: the export packed by the engine's packer into `OUT/pack/<name>.zpak`,
//! with the unit's `pack` options and its `packed_bytes` budget.

use std::{fs, path::Path};

use amper_assets::{read_model, write_zpak};
use amper_client_core::DataPath;

use super::{Result, Unit};

/// Publish a pack atomically after checking its packed byte budget, reusing checked output when
/// unchanged. Run the check step for other resource budgets.
///
/// # Errors
///
/// Reports missing exports, packing or file errors and packed byte budget overruns.
pub fn run(unit: &Unit, changed: bool, summary: &mut super::Summary) -> Result<()> {
    unit.require(&unit.glb(), "export")?;
    let bytes = if changed && super::changed::Step::new(unit, "check", false, "")?.matches() {
        summary.say(format_args!("pack: reusing checked bytes"));
        fs::read(super::changed::checked(unit)).map_err(|e| e.to_string())?
    } else {
        pack(unit)?
    };
    let budget = unit.config.budgets.packed_bytes;
    if bytes.len() as u64 > budget {
        return Err(format!(
            "{} bytes packed, over the budget of {budget}",
            bytes.len()
        ));
    }
    let path = unit.zpak();
    write_atomic(&path, &bytes)?;
    summary.say(format_args!("{} ({} bytes)", path.display(), bytes.len()));
    summary.artifact("zpak", &path);
    Ok(())
}

/// Import the GLB and optional sidecar and encode the model in memory using the configured
/// texture options.
///
/// # Errors
///
/// Reports import, colour encoding and pack serialization errors.
pub fn pack(unit: &Unit) -> Result<Vec<u8>> {
    let glb = unit.glb();
    let sidecar = unit.sidecar();
    let model = read_model(
        &DataPath::new(&glb),
        sidecar.as_ref().map(DataPath::new).as_ref(),
    )
    .map_err(|error| format!("{}: {error}", glb.display()))?;
    let pack = &unit.config.pack;
    write_zpak(&model, pack.max_texture_size, &pack.encoding()?.encoder())
        .map_err(|error| format!("{}: {error}", glb.display()))
}

/// Replaces `path` whole, so a game never loads half a pack.
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let folder = path.parent().ok_or("pack path has no folder")?;
    fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
    let temp = path.with_extension(format!("zpak.{}.tmp", std::process::id()));
    fs::write(&temp, bytes).map_err(|error| format!("{}: {error}", temp.display()))?;
    fs::rename(&temp, path).map_err(|error| format!("{}: {error}", path.display()))
}
