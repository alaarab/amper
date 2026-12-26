//! Bind registered engine handles to script names. No script can construct a handle.
use super::{Effect, Error, Host, Runtime};
use amper_client::{
    anim::{Anim, ClipId, LayerId, Play, RigId},
    app::{PresentCx, SimCx},
    audio::{Audio, Emit, PlayParams, SoundId},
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
    /// How many voices there may be before the ones that ended are taken out.
    sweep: usize,
    frame: Frame,
}
#[derive(Default)]
struct Frame {
    input: BTreeMap<String, i64>,
    pending: Vec<(String, Effect)>,
    /// What to play or stop for objects that don't exist. It only gets reported.
    vacant: Vec<Effect>,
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
    fn vacant(&mut self, effect: Effect) {
        match effect {
            Effect::Impulse(..) | Effect::Signal(_) | Effect::Scene(_) => self.effect("", effect),
            _ => self.vacant.push(effect),
        }
    }
}
impl Bindings {
    /// Forward impulses and signals at the simulation boundary, before drawing.
    pub fn simulate(
        &mut self,
        cx: &SimCx<'_>,
        scene: &mut dyn SceneAdapter,
        dispatch: impl FnMut(&str, &Effect),
    ) -> Result<(), Error> {
        self.sample(cx);
        self.runtime.tick(scene, &mut self.frame)?;
        self.dispatch(dispatch);
        Ok(())
    }

    /// Read the registered actions before ticking rules with [Self::host].
    pub fn sample(&mut self, cx: &SimCx<'_>) {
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
    }

    /// The same input and effect queue used by [Self::simulate].
    pub fn host(&mut self) -> &mut dyn Host {
        &mut self.frame
    }

    /// Deliver simulation effects after a tick, leaving presentation requests queued.
    pub fn dispatch(&mut self, mut dispatch: impl FnMut(&str, &Effect)) {
        self.frame.pending.retain(|(id, e)| match e {
            Effect::Impulse(..) | Effect::Signal(_) | Effect::Scene(_) => {
                dispatch(id, e);
                false
            }
            _ => true,
        });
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
    pub fn present(&mut self, cx: &mut PresentCx<'_>, unknown: impl FnMut(&str, &Effect)) {
        self.present_to(cx.audio, cx.anim, unknown);
    }

    /// Resolve requests without a window, including with [Audio::null].
    pub fn present_to(
        &mut self,
        audio: &mut Audio,
        anim: &mut Anim,
        mut unknown: impl FnMut(&str, &Effect),
    ) {
        for effect in self.frame.vacant.drain(..) {
            unknown("", &effect);
        }
        for (id, effect) in self.frame.pending.drain(..) {
            match &effect {
                Effect::Audio(key) | Effect::Spatial(key, _)
                    if self.sounds.contains_key(key) =>
                {
                    let at = if let Effect::Spatial(_, position) = &effect {
                        Emit::World(*position)
                    } else {
                        Emit::Ui
                    };
                    if let Some(voice) = audio.play(self.sounds[key], at, &PlayParams::default()) {
                        self.voices.insert((id, key.clone()), voice);
                        if self.voices.len() > self.sweep {
                            self.voices.retain(|_, v| audio.voice_mix(*v).is_some());
                            self.sweep = 64.max(self.voices.len() * 2);
                        }
                    }
                }
                Effect::Stop(key) => {
                    if let Some(v) = self.voices.remove(&(id.clone(), key.clone())) {
                        audio.stop(v, 0.0)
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
                        anim.rig(rig).play(layer, clip, &play);
                    } else {
                        unknown(&id, &effect)
                    }
                }
                _ => unknown(&id, &effect),
            }
        }
    }
}
