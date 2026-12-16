//! Bind registered engine handles to script names. No script can construct a handle.
use super::{Effect, Error, Host, Runtime};
use amper_client::{
    anim::{ClipId, LayerId, Play, RigId},
    app::{PresentCx, SimCx},
    audio::{Emit, PlayParams, SoundId},
    input::ActionId,
};
use amper_edit::SceneAdapter;
use std::collections::BTreeMap;

/// Call once per simulation tick, then drain presentation effects in present.
/// Use separate instances for independently clocked game worlds.
#[derive(Default)]
pub struct Bindings {
    pub runtime: Runtime,
    pub actions: BTreeMap<String, ActionId>,
    pub sounds: BTreeMap<String, SoundId>,
    pub animations: BTreeMap<String, BTreeMap<String, (RigId, LayerId, ClipId)>>,
    voices: BTreeMap<(String, String), amper_client::audio::VoiceHandle>,
    frame: Frame,
}
#[derive(Default)]
struct Frame {
    input: BTreeMap<String, i64>,
    pending: Vec<(String, Effect)>,
}
impl Host for Frame {
    fn actions(&self) -> Vec<String> {
        self.input.keys().cloned().collect()
    }
    fn input(&self, name: &str) -> i64 {
        self.input.get(name).copied().unwrap_or_default()
    }
    fn effect(&mut self, id: &str, effect: Effect) {
        self.pending.push((id.to_owned(), effect))
    }
}
impl Bindings {
    /// Forward impulses and signals at the simulation boundary, before drawing.
    pub fn simulate(
        &mut self,
        cx: &SimCx<'_>,
        scene: &mut dyn SceneAdapter,
        mut dispatch: impl FnMut(&str, &Effect),
    ) -> Result<(), Error> {
        self.frame.input.clear();
        for (key, action) in &self.actions {
            let state = cx.input.state().get(*action);
            self.frame.input.insert(key.clone(), i64::from(state.held));
            self.frame
                .input
                .insert(format!("{key}_pressed"), state.edges.pressed.into());
            self.frame
                .input
                .insert(format!("{key}_released"), state.edges.released.into());
        }
        self.runtime.tick(scene, &mut self.frame)?;
        self.frame.pending.retain(|(id, e)| match e {
            Effect::Impulse(..) | Effect::Signal(_) | Effect::Scene(_) => {
                dispatch(id, e);
                false
            }
            _ => true,
        });
        Ok(())
    }
    /// Native development only. Report a failed edit but keep the last good program running.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn live(
        &mut self,
        path: &std::path::Path,
        cx: &SimCx<'_>,
        scene: &mut dyn SceneAdapter,
        dispatch: impl FnMut(&str, &Effect),
        mut diagnostic: impl FnMut(String),
    ) -> Result<(), Error> {
        if let Err(e) = self.runtime.poll(path) {
            diagnostic(e.to_string());
            if self.runtime.source.is_empty() {
                return Ok(());
            }
        }
        self.simulate(cx, scene, dispatch)
    }
    /// Resolve presentation requests once. Report missing registrations to the caller.
    pub fn present(&mut self, cx: &mut PresentCx<'_>, mut unknown: impl FnMut(&str, &Effect)) {
        for (id, effect) in self.frame.pending.drain(..) {
            match &effect {
                Effect::Audio(key) | Effect::Spatial(key, _) if self.sounds.contains_key(key) => {
                    let at = if let Effect::Spatial(_, position) = &effect {
                        Emit::World(*position)
                    } else {
                        Emit::Ui
                    };
                    if let Some(voice) = cx.audio.play(self.sounds[key], at, &PlayParams::default())
                    {
                        self.voices.insert((id, key.clone()), voice);
                    }
                }
                Effect::Stop(key) => {
                    if let Some(v) = self.voices.remove(&(id.clone(), key.clone())) {
                        cx.audio.stop(v, 0.0)
                    } else {
                        unknown(&id, &effect)
                    }
                }
                Effect::Animate(key) | Effect::Blend(key, _) => {
                    if let Some(&(rig, layer, clip)) =
                        self.animations.get(&id).and_then(|clips| clips.get(key))
                    {
                        let mut play = Play::default();
                        if let Effect::Blend(_, seconds) = effect {
                            play.blend = seconds.max(0.) as f32;
                        }
                        cx.anim.rig(rig).play(layer, clip, &play);
                    } else {
                        unknown(&id, &effect)
                    }
                }
                _ => unknown(&id, &effect),
            }
        }
    }
}
