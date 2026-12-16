//! Humanoid bone mapping and rest-pose alignment shared with the offline tool.

// The command also uses the detailed solve data for its quality report.
#[doc(hidden)]
pub mod profile;
#[doc(hidden)]
pub mod solve;

use amper_client_core::Error;

use self::profile::{BoneMap, ProfileFile, Sides, map_rig, skin_weights};
use crate::{AnimSidecar, Clip, Model, Skin};

/// An immutable source animation snapshot and its solved target animations.
/// Build once at load time. Drop the set to evict all entries or replace the source.
pub struct RetargetSet {
    skin: Skin,
    map: BoneMap,
    clips: Vec<Clip>,
    sidecar: AnimSidecar,
    targets: Vec<Bound>,
}

struct Bound {
    bones: Vec<Option<u32>>,
    original: AnimSidecar,
    animation: Model,
}

fn mapped<'a>(model: &'a Model, json: Option<&[u8]>) -> Result<(&'a Skin, BoneMap), Error> {
    let skin = model.skin.as_ref().ok_or("missing skeleton")?;
    if model.sidecar.fps == 0 {
        return Err("zero sidecar sample rate".into());
    }
    if skin.bones.iter().enumerate().any(|(i, bone)| {
        bone.parent.is_some_and(|p| p as usize >= i)
            || !bone.rest.rotation.is_normalized()
            || !bone.rest.translation.is_finite()
            || !bone.rest.scale.is_finite()
            || bone.rest.scale.abs().min_element() < 1e-8
    }) {
        return Err("invalid skeleton hierarchy or rest transform".into());
    }
    let profile = json.map(ProfileFile::from_json).transpose()?;
    let map = map_rig(
        skin,
        skin_weights(model).as_deref(),
        profile.as_ref(),
        Sides {
            as_named: false,
            option: "--sides-as-named",
        },
    )?;
    Ok((skin, map))
}

impl RetargetSet {
    /// Snapshot the source clips and bind an optional `amper retarget map --write-profile` JSON file.
    /// Pass `None` for automatic mapping. Requires a skeleton, a nonzero sidecar
    /// sample rate in frames per second and at least one clip with valid bone indices.
    pub fn new(source: &Model, profile: Option<&[u8]>) -> Result<Self, Error> {
        let (skin, map) = mapped(source, profile).map_err(|e| format!("retarget source: {e}"))?;
        if source.clips.is_empty() {
            return Err("retarget source has no clips".into());
        }
        for clip in &source.clips {
            if clip
                .tracks
                .iter()
                .any(|t| t.bone as usize >= skin.bones.len())
            {
                return Err(format!("{}: invalid source bone", clip.name).into());
            }
        }
        Ok(Self {
            skin: skin.clone(),
            map,
            clips: source.clips.clone(),
            sidecar: source.sidecar.clone(),
            targets: Vec::new(),
        })
    }

    /// Return the target skeleton, original clips and mapped clips for animation registration.
    /// No render resources are copied. The target is unchanged even on a name collision.
    /// Pass target profile JSON or `None` for automatic mapping. Resample at the
    /// target sidecar’s nonzero frames per second. A duplicate clip or sidecar name
    /// is an error. Matching skeleton, resolved map, clips and sidecar reuse the result.
    pub fn bind(&mut self, target: &Model, profile: Option<&[u8]>) -> Result<&Model, Error> {
        let (skin, map) = mapped(target, profile).map_err(|e| format!("retarget target: {e}"))?;
        // Compare the resolved map too. Identical skeletons with different skin weights
        // or profile overrides can choose different bones.
        if let Some(index) = self.targets.iter().position(|entry| {
            entry.bones == map.bones
                && entry.animation.skin.as_ref() == Some(skin)
                && entry.original == target.sidecar
                && entry.animation.clips.len() == target.clips.len() + self.clips.len()
                && entry.animation.clips.starts_with(&target.clips)
        }) {
            return Ok(&self.targets[index].animation);
        }
        let plan = solve::Plan::new(&self.skin, &self.map, skin, &map)?;
        let mut animation = Model {
            skin: Some(skin.clone()),
            clips: target.clips.clone(),
            sidecar: target.sidecar.clone(),
            ..Default::default()
        };
        for clip in &self.clips {
            let name = &clip.name;
            if animation.sidecar.clips.contains_key(name) || animation.clip(name).is_some() {
                return Err(format!("retarget: duplicate clip {name}").into());
            }
            let solved = plan.clip(&self.skin, skin, clip, target.sidecar.fps, name)?;
            let markers = plan.markers(
                &self.skin,
                skin,
                self.sidecar.clips.get(name),
                self.sidecar.fps,
                &solved,
                &mut Vec::new(),
            )?;
            animation.sidecar.clips.insert(name.clone(), markers);
            animation.clips.push(solved);
        }
        self.targets.push(Bound {
            bones: map.bones,
            original: target.sidecar.clone(),
            animation,
        });
        Ok(&self.targets.last().expect("just cached").animation)
    }
}
