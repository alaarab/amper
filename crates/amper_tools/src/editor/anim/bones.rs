//! Humanoid profile editor. Work on a draft until the retargeter accepts it.
use super::{
    Bounds, Context, Error, Vec2,
    panel::{ACTIVE, GOLD, LINE, MUTED, TEXT},
};
use amper_assets::{
    Model, Skin,
    retarget::profile::{self, BoneMap, CANONICAL, ProfileFile, Sides},
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub(super) struct Panel {
    pub open: bool,
    path: Option<PathBuf>,
    original: Option<Vec<u8>>,
    draft: Option<BoneMap>,
    automatic: Option<BoneMap>,
    undo: Vec<Vec<Option<u32>>>,
    slot: usize,
    offset: [usize; 2],
    status: String,
}
fn sides() -> Sides<'static> {
    Sides {
        as_named: false,
        option: "Check left and right",
    }
}

impl Panel {
    /// Prepare a humanoid mapping draft from skin weights and any saved bones profile.
    ///
    /// # Panics
    ///
    /// Panics for a model without a skin.
    pub fn new(model: &Model, sidecar: Option<&Path>) -> Self {
        let skin = model.skin.as_ref().unwrap();
        let path = sidecar.map(|p| p.with_extension("").with_extension("bones.json"));
        let weights = profile::skin_weights(model);
        let automatic = profile::auto_map(skin, weights.as_deref()).ok();
        let mut original = None;
        let loaded = (|| -> Result<profile::Mapped, Error> {
            if let Some(p) = &path
                && p.try_exists()?
            {
                original = Some(fs::read(p)?);
            }
            let saved = original
                .as_deref()
                .map(ProfileFile::from_json)
                .transpose()?;
            profile::resolve(skin, weights.as_deref(), saved.as_ref(), sides())
        })();
        let (draft, status) = match loaded {
            Ok(mapped) => (
                Some(mapped.map),
                mapped
                    .unsettled
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| "Select a slot, then a rig bone".to_owned()),
            ),
            Err(e) => (automatic.clone(), format!("Auto draft. {e}")),
        };
        Self {
            open: false,
            path,
            original,
            draft,
            automatic,
            undo: vec![],
            slot: 0,
            offset: [0; 2],
            status,
        }
    }
    fn assign(&mut self, bone: Option<u32>) {
        let Some(map) = self.draft.as_mut() else {
            return;
        };
        if let Some(i) = bone.and_then(|b| map.canonical_of(b))
            && i != self.slot
        {
            self.status = format!("Already assigned to {}", CANONICAL[i].name);
            return;
        }
        if map.bones[self.slot] != bone {
            self.undo.push(map.bones.clone());
            map.bones[self.slot] = bone;
            self.status = "Unsaved changes".into();
        }
    }
    fn save(&mut self, skin: &Skin) -> Result<(), Error> {
        let path = self.path.as_ref().ok_or("No model path")?;
        let text = profile::profile_json(skin, self.draft.as_ref().ok_or("Cannot load profile")?)?;
        let file = ProfileFile::from_json(text.as_bytes())?;
        profile::map_rig(skin, None, Some(&file), sides())?;
        let current = if path.try_exists()? {
            Some(fs::read(path)?)
        } else {
            None
        };
        if current != self.original {
            return Err("Profile changed on disk. Reopen the model.".into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        tmp.write_all(text.as_bytes())?;
        tmp.persist(path)?;
        self.original = Some(text.into_bytes());
        self.undo.clear();
        Ok(())
    }
    /// Draw the bone mapping controls within the supplied bounds and handle edits for this skin.
    pub fn show(&mut self, cx: &mut Context<'_>, b: Bounds, skin: &Skin) {
        let p = Vec2::new(b.x + 24., b.y + 22.);
        let w = b.width - 48.;
        let half = w * 0.5;
        cx.label(p, "RETARGET    /    Bone map", TEXT);
        if cx.button(p + Vec2::new(w - 90., -6.), 90., "Back", false) {
            self.open = false;
        }
        let mut detail = None;
        let y = b.height - 136.;
        let count = ((y - 100.) / 36.) as usize;
        if let Some(map) = &self.draft {
            let required = CANONICAL
                .iter()
                .enumerate()
                .filter(|(i, c)| c.required && map.get(*i).is_none())
                .count();
            cx.label(
                p + Vec2::Y * 44.,
                format!("{required} required (*) empty"),
                if required == 0 { ACTIVE } else { GOLD },
            );
            cx.label(
                p + Vec2::new(half, 44.),
                format!("Rig   /   {}", CANONICAL[self.slot].name),
                MUTED,
            );
            let mut assign = None;
            for (col, len) in [CANONICAL.len(), skin.bones.len()].into_iter().enumerate() {
                let start = p + Vec2::new(half * col as f32, 80.);
                let offset = &mut self.offset[col];
                if cx
                    .cursor
                    .is_some_and(|q| q.cmpge(start).all() && q.x < start.x + half && q.y < p.y + y)
                    && cx.wheel != 0.
                {
                    *offset = offset.saturating_add_signed(-cx.wheel.signum() as isize * 3);
                }
                *offset = (*offset).min(len.saturating_sub(count));
                for row in 0..count.min(len) {
                    let i = *offset + row;
                    let pos = start + Vec2::Y * (36. * row as f32);
                    if cx.cursor.is_some_and(|q| {
                        q.cmpge(pos).all() && q.x < pos.x + half && q.y < pos.y + 34.
                    }) {
                        detail = Some(if col == 0 {
                            format!(
                                "{} / {}",
                                CANONICAL[i].name,
                                map.get(i)
                                    .map_or("Unassigned", |j| &skin.bones[j as usize].name)
                            )
                        } else {
                            skin.bones[i].name.clone()
                        });
                    }
                    if col == 0 {
                        let c = &CANONICAL[i];
                        let name = map.get(i).map_or(if c.required { "*" } else { "—" }, |j| {
                            skin.bones[j as usize].name.as_str()
                        });
                        if cx.button(
                            pos,
                            half - 12.,
                            &format!("{}   /   {name}", c.name),
                            self.slot == i,
                        ) {
                            self.slot = i;
                        }
                    } else if cx.button(
                        pos,
                        half - 6.,
                        &skin.bones[i].name,
                        map.get(self.slot) == Some(i as u32),
                    ) {
                        assign = Some(i as u32);
                    }
                }
            }
            if let Some(i) = assign {
                self.assign(Some(i))
            }
            let base = p + Vec2::Y * y;
            cx.line(base - Vec2::Y * 10., base + Vec2::new(w, -10.), 1., LINE);
            for (i, label) in ["Clear", "Undo", "Auto map", "Save"].iter().enumerate() {
                if cx.button(
                    base + Vec2::X * (i as f32 * w / 4.),
                    w / 4. - 6.,
                    label,
                    i == 3,
                ) {
                    match i {
                        0 => self.assign(None),
                        1 => {
                            if let Some(old) = self.undo.pop() {
                                self.draft.as_mut().unwrap().bones = old;
                                self.status = "Undid edit".into()
                            }
                        }
                        2 => {
                            if let Some(auto) = &self.automatic {
                                let map = self.draft.as_mut().unwrap();
                                self.undo.push(map.bones.clone());
                                map.bones.clone_from(&auto.bones);
                                self.status = "Automatic draft".into();
                            }
                        }
                        _ => {
                            self.status = self
                                .save(skin)
                                .map_or_else(|e| e.to_string(), |_| "Saved bone profile".into())
                        }
                    }
                }
            }
        }
        let max = (w / 10.) as usize;
        let message = detail.as_ref().unwrap_or(&self.status);
        let message = if message.starts_with("rig is missing required bones") {
            "Assign the required slots (*) before saving."
        } else {
            message.lines().next().unwrap_or_default()
        };
        let mut lines = [String::new(), String::new()];
        let mut row = 0;
        for word in message.split_whitespace() {
            if lines[row].chars().count() + word.chars().count() + 1 > max {
                if row == 1 {
                    lines[row].push('…');
                    break;
                }
                if !lines[row].is_empty() {
                    row += 1
                }
            }
            if !lines[row].is_empty() {
                lines[row].push(' ')
            }
            lines[row].extend(word.chars().take(max));
        }
        for (i, line) in lines.into_iter().enumerate() {
            cx.label(p + Vec2::Y * (y + 46. + i as f32 * 24.), line, TEXT);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(dead_code, clippy::disallowed_methods)]
    use super::*;
    use amper_assets::{AnimSidecar, Bone, BoneTrack, Clip, ClipMarkers, Marker, Track, Trs};
    use glam::{EulerRot, Quat, Vec3};
    include!("../../../../../tests/retarget/rigs.rs");

    #[test]
    fn profile_round_trip_and_conflict() {
        let model = source_model();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("test.anim.json");
        let mut panel = Panel::new(&model, Some(&path));
        let skin = model.skin.as_ref().unwrap();
        panel.save(skin).unwrap();
        let mut loaded = Panel::new(&model, Some(&path));
        assert_eq!(
            loaded.draft.as_ref().unwrap().bones,
            panel.draft.as_ref().unwrap().bones
        );
        fs::write(temp.path().join("test.bones.json"), "{}").unwrap();
        assert!(loaded.save(skin).is_err());
        let mut repair = Panel::new(&model, Some(&path));
        assert!(repair.status.contains("Auto draft"));
        repair.save(skin).unwrap();
    }
    #[test]
    fn refuses_duplicate_assignments_and_incomplete_save() {
        let model = source_model();
        let temp = tempfile::tempdir().unwrap();
        let mut panel = Panel::new(&model, Some(&temp.path().join("test.anim.json")));
        let slot = profile::canonical("hips").unwrap();
        let hips = panel.draft.as_ref().unwrap().get(slot);
        panel.slot = slot + 1;
        panel.assign(hips);
        assert!(panel.status.contains("Already"));
        panel.slot = slot;
        panel.assign(None);
        assert!(panel.save(model.skin.as_ref().unwrap()).is_err());
        assert!(!temp.path().join("test.bones.json").exists());
    }
}
