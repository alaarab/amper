//! `amper art check`: hard checks on the exported file. It is read and packed exactly as
//! `amper pack --check` does (the engine's importer, the packer and the round trip), then
//! measured against `art.json`: budgets, clip names and loop flags, and the skeleton.

use std::{collections::BTreeSet, fmt::Write as _, path::Path};

use amper_assets::{Model, read_model, read_zpak, write_zpak};
use amper_client_core::DataPath;
use serde::Serialize;

use super::{Result, Unit, blender::write_json, config::UnitConfig};
/// Unsupported procedural shader mixes can collapse to the same untextured
/// black base and white fallback emission across many distinct materials.
/// Also catch a wholly black opaque model, while allowing black details.
pub(super) fn colour_problem(model: &Model) -> Option<String> {
    let used: BTreeSet<_> = model
        .meshes
        .iter()
        .filter(|m| m.lod == 0)
        .flat_map(|m| &m.primitives)
        .map(|p| p.material)
        .collect();
    let mut lost = Vec::new();
    let mut fallback = 0;
    for index in used.iter().flatten() {
        let mat = &model.materials[*index as usize];
        if mat.base_color[..3] != [0.; 3] || mat.emissive_texture.is_some() {
            continue;
        }
        if mat.emissive == [1.; 3]
            && mat.emissive_strength == 1.
            && mat.base_color_texture.is_none()
        {
            fallback += 1;
        } else if mat.emissive != [0.; 3] && mat.emissive_strength > 0. {
            continue;
        }
        lost.push(if mat.name.is_empty() {
            format!("#{index}")
        } else {
            mat.name.clone()
        });
    }
    if fallback >= 2 || (fallback == 0 && !lost.is_empty() && lost.len() == used.len()) {
        Some(format!(
            "black base colour on material(s) {}: no usable colour or repeated white emission fallback. Procedural shader mixes can lose colour in glTF. Use export.bake or supply a base colour texture.",
            lost.join(", ")
        ))
    } else {
        None
    }
}

/// What the exported file holds, as the engine reads it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Measured {
    /// Over every level-0 mesh.
    pub triangles: u64,
    /// Index zero is level 1. Keep gaps distinct from a level with zero triangles.
    pub lod_triangles: Vec<Option<u64>>,
    /// Longest packed mip dimension in pixels, or zero without textures.
    pub texture_edge: u32,
    /// Sum of imported clip durations in seconds.
    pub clip_seconds: f32,
    /// Number of skin palette joints counted against the bone budget.
    pub joints: u64,
    /// Imported skeleton names used to detect duplicates and missing requirements.
    pub bones: Vec<String>,
    /// Attachment names found in the imported skin.
    pub sockets: Vec<String>,
    /// Imported animation names, durations and sidecar loop flags.
    pub clips: Vec<MeasuredClip>,
    /// GPU bytes of every packed texture, every mip.
    pub texture_bytes: u64,
    /// Byte length of the encoded model including packed textures.
    pub packed_bytes: u64,
    /// Skinned meshes with vertices that no joint moves: (mesh, vertices).
    pub unweighted: Vec<(String, u64)>,
    /// Importer diagnostics retained alongside the measured budgets.
    pub warnings: Vec<String>,
    /// Diagnostic for suspected colour loss in the packed model, absent when the check passes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colour_problem: Option<String>,
}

/// Animation properties observed during import for comparison with the unit specification.
#[derive(Clone, Debug, Serialize)]
pub struct MeasuredClip {
    /// Imported clip identifier matched against the configured list.
    pub name: String,
    /// The sidecar's loop flag; `None` when the sidecar has no entry for the clip.
    pub looped: Option<bool>,
    /// Playback duration in seconds before any looping.
    pub seconds: f32,
}

#[derive(Serialize)]
struct Report<'a> {
    passed: bool,
    problems: &'a [String],
    measured: &'a Measured,
    budgets: &'a super::config::Budgets,
}

pub(super) fn failed(unit: &Unit, summary: &mut super::Summary, error: String) -> Result<()> {
    let report = unit.out.join("check.json");
    write_json(
        &report,
        &serde_json::json!({"passed": false, "error": error}),
    )?;
    summary.artifact("check", &report);
    Err(error)
}

/// Validate the export and its pack round trip against the unit requirements, writing
/// `check.json`.
///
/// # Errors
///
/// Reports missing or invalid assets, failed checks and output file errors.
pub fn run(unit: &Unit, changed: bool, summary: &mut super::Summary) -> Result<()> {
    let report = unit.out.join("check.json");
    // An earlier pass must not outlive this run.
    if report.exists() {
        std::fs::remove_file(&report).map_err(|error| format!("{}: {error}", report.display()))?;
    }
    let measured = unit
        .require(&unit.glb(), "export")
        // The Khronos glTF Validator first, as `amper pack --check` runs it.
        .and_then(|()| {
            crate::pack::validate_glb(&unit.glb(), !amper_tools::in_ci(), summary.quiet)
                .map_err(|error| error.to_string())
        })
        .and_then(|()| measure_pack(&unit.config, &unit.glb(), unit.sidecar().as_deref()));
    let (measured, bytes) = match measured {
        Ok(measured) => measured,
        Err(error) => return failed(unit, summary, error),
    };
    let mut problems = problems(&unit.config, &measured);
    match super::provenance::problems(unit) {
        Ok(extra) => problems.extend(extra),
        Err(error) => problems.push(error),
    }
    write_json(
        &report,
        &Report {
            passed: problems.is_empty(),
            problems: &problems,
            measured: &measured,
            budgets: &unit.config.budgets,
        },
    )?;
    summary.artifact("check", &report);
    let budgets = &unit.config.budgets;
    summary.say(format_args!(
        "{}: {}/{} triangles, {}/{} bones, {}/{} texture bytes, {}/{} packed bytes, {} clips",
        unit.name(),
        measured.triangles,
        budgets.triangles,
        measured.joints,
        budgets.bones,
        measured.texture_bytes,
        budgets.texture_bytes,
        measured.packed_bytes,
        budgets.packed_bytes,
        measured.clips.len()
    ));
    for warning in &measured.warnings {
        summary.say(format_args!("warning: {warning}"));
    }
    let result = verdict(&problems);
    if result.is_ok() {
        if changed {
            super::pack::write_atomic(&super::changed::checked(unit), &bytes)?;
        }
        summary.say(format_args!("check: ok"));
    }
    summary.measured = Some(measured);
    summary.problems = problems;
    result
}

/// Reads, packs and measures the file. Fails only when the engine cannot read or pack it.
#[cfg(test)]
pub fn measure(config: &UnitConfig, glb: &Path, sidecar: Option<&Path>) -> Result<Measured> {
    measure_pack(config, glb, sidecar).map(|(m, _)| m)
}

fn measure_pack(
    config: &UnitConfig,
    glb: &Path,
    sidecar: Option<&Path>,
) -> Result<(Measured, Vec<u8>)> {
    let fail = |error: amper_client_core::Error| format!("{}: {error}", glb.display());
    let mut model =
        read_model(&DataPath::new(glb), sidecar.map(DataPath::new).as_ref()).map_err(fail)?;
    let max = config.pack.max_texture_size;
    let bytes = write_zpak(&model, max, &config.pack.encoding()?.encoder()).map_err(fail)?;
    let mut decoded = read_zpak(&bytes).map_err(fail)?;
    let mut measured = count(&model);
    measured.colour_problem = colour_problem(&decoded);
    measured.packed_bytes = bytes.len() as u64;
    measured.texture_edge = decoded
        .textures
        .iter()
        .flat_map(|texture| &texture.mips)
        .map(|mip| mip.width.max(mip.height))
        .max()
        .unwrap_or_default();
    measured.texture_bytes = decoded
        .textures
        .iter()
        .flat_map(|texture| &texture.mips)
        .map(|mip| mip.bytes.len() as u64)
        .sum();
    crate::pack::check_round_trip(glb, &mut model, &mut decoded, max).map_err(fail)?;
    Ok((measured, bytes))
}

fn count(model: &Model) -> Measured {
    let mut measured = Measured {
        warnings: model.warnings.clone(),
        ..Measured::default()
    };
    for mesh in &model.meshes {
        if mesh.lod > 0 {
            let level = usize::from(mesh.lod);
            if measured.lod_triangles.len() < level {
                measured.lod_triangles.resize(level, None);
            }
            *measured.lod_triangles[level - 1].get_or_insert(0) += mesh
                .primitives
                .iter()
                .map(|p| p.indices.len() as u64 / 3)
                .sum::<u64>();
            continue;
        }
        let mut unweighted = 0;
        for primitive in &mesh.primitives {
            measured.triangles += primitive.indices.len() as u64 / 3;
            if mesh.skinned {
                unweighted += primitive
                    .vertices
                    .iter()
                    .filter(|vertex| vertex.weights.iter().all(|&weight| weight == 0))
                    .count() as u64;
            }
        }
        if unweighted > 0 {
            measured.unweighted.push((mesh.name.clone(), unweighted));
        }
    }
    if let Some(skin) = &model.skin {
        measured.joints = skin.joints.len() as u64;
        measured.bones = skin.bones.iter().map(|bone| bone.name.clone()).collect();
        measured.sockets = skin
            .sockets
            .iter()
            .map(|socket| socket.name.clone())
            .collect();
    }
    measured.clip_seconds = model.clips.iter().map(|clip| clip.duration).sum();
    measured.clips = model
        .clips
        .iter()
        .map(|clip| MeasuredClip {
            name: clip.name.clone(),
            looped: model
                .sidecar
                .clips
                .get(&clip.name)
                .map(|markers| markers.looped),
            seconds: clip.duration,
        })
        .collect();
    measured
}

/// Every way the file breaks `art.json`, each a sentence that names what to fix.
pub fn problems(config: &UnitConfig, measured: &Measured) -> Vec<String> {
    let mut problems = Vec::new();
    problems.extend(measured.colour_problem.iter().cloned());
    let budgets = &config.budgets;
    let mut over = |what: &str, value: u64, budget: u64, note: &str| {
        if value > budget {
            problems.push(format!(
                "{what}: {value} is over the budget of {budget}{note}"
            ));
        }
    };
    over(
        "triangles",
        measured.triangles,
        budgets.triangles,
        " (level-0 meshes)",
    );
    over(
        "bones",
        measured.joints,
        budgets.bones,
        " (joints in the skin)",
    );
    over(
        "texture bytes",
        measured.texture_bytes,
        budgets.texture_bytes,
        " (packed, every mip)",
    );
    over(
        "packed bytes",
        measured.packed_bytes,
        budgets.packed_bytes,
        "",
    );

    if let Some(edge) = budgets.texture_edge {
        over(
            "texture_edge",
            measured.texture_edge.into(),
            edge.into(),
            " (packed pixels)",
        );
    }
    if let Some(min) = budgets.min_triangles
        && measured.triangles < min
    {
        problems.push(format!(
            "min_triangles: {} is below {min} (level-0 meshes)",
            measured.triangles
        ));
    }
    if let Some(limits) = &budgets.lod_triangles {
        for (index, &limit) in limits.iter().enumerate() {
            let level = index + 1;
            match measured.lod_triangles.get(index).copied().flatten() {
                None => problems.push(format!("lod_triangles: missing level {level}")),
                Some(n) if n > limit => problems.push(format!(
                    "lod_triangles: level {level} has {n} triangles, over the budget of {limit}"
                )),
                Some(_) => {}
            }
        }
    }
    if let Some(seconds) = budgets.clip_seconds
        && measured.clip_seconds > seconds
    {
        problems.push(format!(
            "clip_seconds: {} is over the budget of {seconds}",
            measured.clip_seconds
        ));
    }

    let exported: BTreeSet<&str> = measured
        .clips
        .iter()
        .map(|clip| clip.name.as_str())
        .collect();
    for spec in &config.clips {
        match measured.clips.iter().find(|clip| clip.name == spec.name) {
            None => problems.push(format!(
                "clip {}: missing from the exported file (it has: {})",
                spec.name,
                list(&exported)
            )),
            Some(clip) => match clip.looped {
                None => problems.push(format!(
                    "clip {}: the sidecar has no entry for it, so it has no loop flag",
                    spec.name
                )),
                Some(looped) if looped != spec.looped => problems.push(format!(
                    "clip {}: loop is {looped} in the sidecar but {} in art.json",
                    spec.name, spec.looped
                )),
                Some(_) => {}
            },
        }
    }
    for clip in &measured.clips {
        if config.clip(&clip.name).is_none() {
            problems.push(format!(
                "clip {}: in the exported file but not listed in art.json, so its loop flag is not stated",
                clip.name
            ));
        }
    }

    if budgets.bones == 0 && measured.joints > 0 {
        problems.push(format!(
            "bones: the file has a skin with {} joints but budgets.bones is 0 (a static model)",
            measured.joints
        ));
    }
    if budgets.bones > 0 && measured.joints == 0 {
        problems.push("bones: the file has no skin, but budgets.bones expects a skeleton".into());
    }
    let mut seen = BTreeSet::new();
    for bone in &measured.bones {
        if !seen.insert(bone.as_str()) {
            problems.push(format!("bones: two bones are named {bone}"));
        }
    }
    for bone in &config.skeleton.required_bones {
        if !seen.contains(bone.as_str()) {
            problems.push(format!("bones: no bone named {bone}"));
        }
    }
    for socket in &config.skeleton.sockets {
        if !measured.sockets.contains(socket) {
            problems.push(format!(
                "sockets: no {socket} (the file has: {})",
                list(&measured.sockets.iter().map(String::as_str).collect())
            ));
        }
    }
    for (mesh, count) in &measured.unweighted {
        problems.push(format!(
            "skin: {count} vertices of mesh {mesh} have no joint weight, so they stay behind when it moves"
        ));
    }
    problems
}

fn list(names: &BTreeSet<&str>) -> String {
    if names.is_empty() {
        "none".into()
    } else {
        names.iter().copied().collect::<Vec<_>>().join(", ")
    }
}

fn verdict(problems: &[String]) -> Result<()> {
    if problems.is_empty() {
        return Ok(());
    }
    let mut message = format!("{} problem(s):", problems.len());
    for problem in problems {
        let _ = write!(message, "\n  {problem}");
    }
    Err(message)
}

/// The result `amper art check` gives, for tests: the measure and the verdict together.
#[cfg(test)]
fn check_files(config: &UnitConfig, glb: &Path, sidecar: Option<&Path>) -> Result<Measured> {
    let measured = measure(config, glb, sidecar)?;
    verdict(&problems(config, &measured))?;
    Ok(measured)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::art::{config::ClipSpec, sample_dir};
    #[test]
    fn repeated_shader_fallback_names_materials_but_allows_black_details() {
        let (_, glb, _) = sample();
        let mut model = read_model(&DataPath::new(glb), None).unwrap();
        let indices: BTreeSet<_> = model
            .meshes
            .iter()
            .flat_map(|m| &m.primitives)
            .filter_map(|p| p.material)
            .collect();
        let mut names = Vec::new();
        for index in indices.into_iter().take(2) {
            let mat = &mut model.materials[index as usize];
            mat.base_color = [0., 0., 0., 1.];
            mat.base_color_texture = None;
            mat.emissive_texture = None;
            mat.emissive = [1.; 3];
            mat.emissive_strength = 1.;
            names.push(mat.name.clone());
        }
        let error = colour_problem(&model).unwrap();
        assert!(error.contains("export.bake") && names.iter().all(|name| error.contains(name)));
        for mat in &mut model.materials {
            mat.emissive = [0.; 3];
        }
        assert!(colour_problem(&model).is_none());
        for mat in &mut model.materials {
            mat.base_color = [0., 0., 0., 1.];
        }
        assert!(colour_problem(&model).is_some());
    }

    fn sample() -> (UnitConfig, std::path::PathBuf, std::path::PathBuf) {
        let dir = sample_dir();
        let config = UnitConfig::load(&dir).unwrap();
        let export = dir.join("export");
        (
            config,
            export.join("bobbin.glb"),
            export.join("bobbin.anim.json"),
        )
    }

    #[test]
    fn the_sample_export_passes_its_own_budgets() {
        let (config, glb, sidecar) = sample();
        let measured = check_files(&config, &glb, Some(&sidecar)).unwrap();
        assert!(measured.triangles > 0 && measured.triangles <= config.budgets.triangles);
        assert_eq!(measured.clips.len(), 1);
        assert_eq!(measured.clips[0].looped, Some(true));
        assert!(
            measured.texture_bytes > 0,
            "the sample's colours are textures"
        );
        assert!(measured.sockets.contains(&"socket_head".to_owned()));
        assert!(measured.unweighted.is_empty());
    }

    #[test]
    fn a_triangle_budget_violation_fails_with_the_numbers() {
        let (mut config, glb, sidecar) = sample();
        config.budgets.triangles = 100;
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        assert!(error.starts_with("1 problem(s):"), "{error}");
        assert!(error.contains("triangles: "), "{error}");
        assert!(
            error.contains(" is over the budget of 100 (level-0 meshes)"),
            "{error}"
        );
    }

    #[test]
    fn every_budget_is_checked() {
        let (mut config, glb, sidecar) = sample();
        config.budgets.bones = 2;
        config.budgets.texture_bytes = 16;
        config.budgets.packed_bytes = 64;
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        for expected in [
            "bones: 5 is over the budget of 2 (joints in the skin)",
            "texture bytes: ",
            "packed bytes: ",
        ] {
            assert!(error.contains(expected), "missing {expected:?} in {error}");
        }
    }

    #[test]
    fn a_missing_clip_fails_and_names_what_the_file_has() {
        let (mut config, glb, sidecar) = sample();
        config.clips.push(ClipSpec {
            action: None,
            name: "walk".into(),
            looped: true,
            events: Vec::new(),
            strike: None,
            cycle_speed: None,
        });
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        assert!(
            error.contains("clip walk: missing from the exported file (it has: idle)"),
            "{error}"
        );
    }

    #[test]
    fn a_wrong_loop_flag_and_an_unlisted_clip_fail() {
        let (mut config, glb, sidecar) = sample();
        config.clips[0].looped = false;
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        assert!(
            error.contains("clip idle: loop is true in the sidecar but false in art.json"),
            "{error}"
        );
        config.clips.clear();
        config.budgets.bones = 8;
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        assert!(
            error.contains("clip idle: in the exported file but not listed in art.json"),
            "{error}"
        );
    }

    #[test]
    fn skeleton_names_and_sockets_are_checked() {
        let (mut config, glb, sidecar) = sample();
        config.skeleton.required_bones = vec!["root".into(), "jaw".into()];
        config.skeleton.sockets = vec!["socket_head".into(), "socket_tool".into()];
        let error = check_files(&config, &glb, Some(&sidecar)).unwrap_err();
        assert!(error.contains("bones: no bone named jaw"), "{error}");
        assert!(!error.contains("no bone named root"), "{error}");
        assert!(
            error.contains("sockets: no socket_tool (the file has: socket_head)"),
            "{error}"
        );
    }

    #[test]
    fn unweighted_vertices_in_a_skinned_mesh_are_counted() {
        let (config, glb, sidecar) = sample();
        let mut model = read_model(&DataPath::new(&glb), Some(&DataPath::new(&sidecar))).unwrap();
        let skinned = model.meshes.iter_mut().find(|mesh| mesh.skinned).unwrap();
        let name = skinned.name.clone();
        for vertex in skinned.primitives[0].vertices.iter_mut().take(3) {
            vertex.weights = [0; 4];
        }
        let problems = problems(&config, &count(&model));
        assert_eq!(
            problems,
            [format!(
                "skin: 3 vertices of mesh {name} have no joint weight, so they stay behind when it moves"
            )]
        );
    }
    #[test]
    fn optional_limits_are_inclusive_and_missing_levels_fail() {
        let (mut config, glb, sidecar) = sample();
        let mut measured = measure(&config, &glb, Some(&sidecar)).unwrap();
        assert!(problems(&config, &measured).is_empty());
        let mut model = read_model(&DataPath::new(&glb), Some(&DataPath::new(&sidecar))).unwrap();
        for mesh in &mut model.meshes {
            mesh.lod = 1;
        }
        measured.lod_triangles = count(&model).lod_triangles;
        assert_eq!(measured.lod_triangles, [Some(measured.triangles)]);
        assert!(measured.texture_edge > 0);
        assert_eq!(measured.clip_seconds, measured.clips[0].seconds);
        let b = &mut config.budgets;
        b.min_triangles = Some(measured.triangles);
        b.lod_triangles = Some(vec![measured.triangles]);
        b.texture_edge = Some(measured.texture_edge);
        b.clip_seconds = Some(measured.clip_seconds);
        assert!(problems(&config, &measured).is_empty());
        measured.triangles -= 1;
        measured.lod_triangles[0] = Some(config.budgets.min_triangles.unwrap() + 1);
        measured.texture_edge += 1;
        measured.clip_seconds += 0.01;
        config.budgets.lod_triangles.as_mut().unwrap().push(0);
        let errors = problems(&config, &measured);
        for label in [
            "min_triangles",
            "level 1",
            "level 2",
            "texture_edge",
            "clip_seconds",
        ] {
            assert!(errors.iter().any(|s| s.contains(label)), "{errors:?}");
        }
        config.budgets = sample().0.budgets;
        assert!(problems(&config, &measured).is_empty());
    }
}
