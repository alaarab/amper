//! Adding a clips file written by `amper retarget` to a model at pack time.

use amper_assets::{Model, Skin};
use amper_client_core::Error;

/// Adds the clips and sidecar markers of `clips`, a clips-only pack from `amper retarget`, to
/// `model`. The clips file must have been made for this model's skeleton: the same bones,
/// parents and rest pose, and the same sample rate. A clip name the model already has is an
/// error, so a retargeted clip never silently replaces an authored one.
pub(crate) fn merge_clips(model: &mut Model, clips: Model, label: &str) -> Result<(), Error> {
    if !clips.meshes.is_empty() || !clips.textures.is_empty() || !clips.materials.is_empty() {
        return Err(format!(
            "{label}: not a clips file (it has meshes, materials or textures); write one with amper retarget"
        )
        .into());
    }
    let (Some(skin), Some(theirs)) = (model.skin.as_ref(), clips.skin.as_ref()) else {
        return Err(format!("{label}: the model or the clips file has no skeleton").into());
    };
    if let Some(difference) = skeleton_difference(skin, theirs) {
        return Err(format!(
            "{label}: retargeted for a different skeleton ({difference}); run amper retarget again"
        )
        .into());
    }
    if clips.sidecar.fps != model.sidecar.fps {
        return Err(format!(
            "{label}: clips are at {} fps but the model's sidecar is at {} fps",
            clips.sidecar.fps, model.sidecar.fps
        )
        .into());
    }
    for clip in &clips.clips {
        if model.clip(&clip.name).is_some() || model.sidecar.clips.contains_key(&clip.name) {
            return Err(format!(
                "{label}: the model already has a clip named {}; rename it with amper retarget --clip SOURCE=NEW",
                clip.name
            )
            .into());
        }
    }
    let mut markers = clips.sidecar.clips;
    for clip in clips.clips {
        let entry = markers
            .remove(&clip.name)
            .ok_or_else(|| format!("{label}: no sidecar markers for clip {}", clip.name))?;
        model.sidecar.clips.insert(clip.name.clone(), entry);
        model.clips.push(clip);
    }
    Ok(())
}

/// Why two skeletons differ, or `None` when they match.
fn skeleton_difference(ours: &Skin, theirs: &Skin) -> Option<String> {
    if ours.bones.len() != theirs.bones.len() {
        return Some(format!(
            "{} bones against {}",
            theirs.bones.len(),
            ours.bones.len()
        ));
    }
    for (a, b) in ours.bones.iter().zip(&theirs.bones) {
        if a.name != b.name || a.parent != b.parent {
            return Some(format!("bone {} against {}", b.name, a.name));
        }
        let (r, s) = (a.rest, b.rest);
        if !r.translation.abs_diff_eq(s.translation, 1e-4)
            || !r.scale.abs_diff_eq(s.scale, 1e-4)
            || r.rotation.dot(s.rotation).abs() < 1.0 - 1e-6
        {
            return Some(format!("the rest pose of {}", a.name));
        }
    }
    None
}
