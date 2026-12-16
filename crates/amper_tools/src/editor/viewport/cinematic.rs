//! Bind the sequencer's current frame to editor-owned rigs and audio voices.
use super::*;
use amper_anim::{GraphId, RigConfig, RigId};
use amper_audio::VoiceHandle;
type Instance = (String, i64, usize);

#[derive(Default)]
pub(crate) struct Requests {
    pub animations: BTreeMap<String, Vec<(String, f32, f32)>>,
    pub sounds: BTreeMap<Instance, amper_audio::CueWindow>,
    /// Allow crossed excerpts to finish during playback and after a natural end.
    pub keep_short: bool,
    pub starts: Vec<(Instance, amper_audio::CueWindow)>,
}
impl Requests {
    pub(crate) fn cancel_short(&mut self) {
        // Ruler seeks and clip drags can interrupt a tick after it queued audio.
        // Clear only earlier starts so a replay can enqueue its own first tick.
        self.starts.clear();
        self.keep_short = false;
    }
}

#[derive(Default)]
pub(crate) struct Playback {
    graphs: BTreeMap<String, GraphId>,
    rigs: BTreeMap<String, (ModelId, String, RigId)>,
    poses: BTreeMap<String, amper_anim::sequence::SequencePose>,
    voices: BTreeMap<Instance, VoiceHandle>,
    short: Vec<VoiceHandle>,
    bank: Option<String>,
    bank_names: BTreeSet<String>,
}
impl Playback {
    pub(super) fn rig(&self, node: &str) -> Option<RigId> {
        self.rigs.get(node).map(|v| v.2)
    }
    pub(super) fn present(
        &mut self,
        cx: &mut PresentCx<'_>,
        requests: &mut Requests,
        models: &BTreeMap<String, ModelId>,
        root: &Path,
    ) -> Result<(), Error> {
        self.rigs.retain(|id, (model, name, rig)| {
            let keep = models.get(id) == Some(model)
                && requests
                    .animations
                    .get(id)
                    .and_then(|v| v.iter().find(|v| cx.anim.clip(*model, &v.0).is_some()))
                    .is_some_and(|v| v.0 == *name);
            if !keep {
                cx.anim.remove_rig(*rig)
            }
            keep
        });
        let mut warning = None;
        self.poses
            .retain(|id, _| requests.animations.contains_key(id));
        for (id, clips) in &requests.animations {
            let Some(&model) = models.get(id) else {
                warning = Some(format!("No animated model on {id}"));
                continue;
            };
            if let Some((missing, _, _)) =
                clips.iter().find(|v| cx.anim.clip(model, &v.0).is_none())
            {
                warning = Some(format!("Missing clip {id} / {missing}"));
            }
            let Some((name, seconds, _)) =
                clips.iter().find(|v| cx.anim.clip(model, &v.0).is_some())
            else {
                continue;
            };
            if !self.rigs.contains_key(id) {
                let graph = *self
                    .graphs
                    .entry(name.clone())
                    .or_insert_with(|| cx.anim.single_clip_graph(name));
                let rig = cx.anim.add_rig(model, graph, &RigConfig::default());
                if rig.0 == u32::MAX {
                    warning = Some(format!("Cannot bind {id} / {name}"));
                    continue;
                }
                self.rigs.insert(id.clone(), (model, name.clone(), rig));
            }
            self.poses.entry(id.clone()).or_default().sample(
                cx.anim,
                model,
                clips.iter().map(|(name, t, w)| (name.as_str(), *t, *w)),
            );
            if let Some(rig) = self.rig(id) {
                cx.anim.rig(rig).set_time(*seconds)
            }
        }
        self.present_audio(cx.audio, requests, root)?;
        if let Some(w) = warning {
            return Err(w.into());
        }
        Ok(())
    }

    pub(crate) fn present_audio(
        &mut self,
        audio: &mut amper_audio::Audio,
        requests: &mut Requests,
        root: &Path,
    ) -> Result<(), Error> {
        let mut warning = None;
        self.short.retain(|h| {
            if !requests.keep_short {
                audio.stop(*h, 0.02);
                return false;
            }
            audio.voice_mix(*h).is_some()
        });
        self.voices.retain(|key, handle| {
            if requests.sounds.contains_key(key) {
                return true;
            }
            audio.stop(*handle, 0.02);
            false
        });
        let mut play = |key: &str, window: amper_audio::CueWindow| -> Result<_, Error> {
            let (file, sound) = key.split_once('#').ok_or("Use bank.json#sound for audio")?;
            if !file.ends_with(".json") || file.contains(['/', '\\']) {
                return Err("Choose a sibling audio bank".into());
            }
            if self.bank.as_deref() != Some(file) {
                let path = root.join(file);
                let bytes = std::fs::read(&path)?;
                let json: serde_json::Value = serde_json::from_slice(&bytes)?;
                let names = json["sounds"]
                    .as_object()
                    .ok_or("Missing bank sounds")?
                    .keys()
                    .cloned()
                    .collect();
                audio.load_bank(&DataPath::from_bytes(path, bytes, 0))?;
                self.bank_names = names;
                self.bank = Some(file.to_owned());
            }
            if !self.bank_names.contains(sound) {
                return Err(format!("Missing sound {sound} in {file}").into());
            }
            let sound = audio.sound(sound).ok_or("Missing bank sound")?;
            Ok(audio.play_window(sound, window, 1.).map(|v| v.0))
        };
        for (key, window) in requests.starts.drain(..) {
            if requests.sounds.contains_key(&key) || self.voices.contains_key(&key) {
                continue;
            }
            match play(&key.0, window) {
                Ok(Some(h)) => self.short.push(h),
                Ok(None) => {}
                Err(e) => warning = Some(e.to_string()),
            }
        }
        for (key, window) in &requests.sounds {
            if !self.voices.contains_key(key) {
                match play(&key.0, window.clone()) {
                    Ok(Some(handle)) => {
                        self.voices.insert(key.clone(), handle);
                    }
                    Ok(None) => {}
                    Err(e) => warning = Some(e.to_string()),
                }
            }
        }
        if let Some(w) = warning {
            return Err(w.into());
        }
        Ok(())
    }
}

impl amper_anim::PoseHooks for Playback {
    fn edit_pose(&mut self, edit: &mut amper_anim::PoseEdit<'_>) {
        if let Some((id, _)) = self.rigs.iter().find(|(_, v)| v.2 == edit.rig)
            && let Some(pose) = self.poses.get(id)
        {
            pose.apply(edit)
        }
    }
}
