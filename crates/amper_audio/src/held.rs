//! Banks whose clips stay encoded until a game prepares or plays them.

use crate::{
    Audio, Bus, SoundId, attach,
    bank::{self, Bank, ClipBytes, ClipJob},
};
use amper_client_core::{DataPath, Error};
use std::{collections::BTreeSet, path::Path, sync::Arc};

/// The encoded clips of one [`Audio::load_bank_on_demand`].
pub(crate) struct Held {
    path: DataPath,
    /// By job. `None` for a clip none of this bank's held cues uses.
    clips: Vec<Option<ClipBytes>>,
    cues: Vec<HeldCue>,
}

struct HeldCue {
    sound: SoundId,
    jobs: Vec<usize>,
    /// Frame-clock time of the last preparation or play.
    used: f64,
    /// Decoded, or handed to a decoder.
    asked: bool,
}

/// Picks the jobs that `cues` use out of `clip` and numbers them anew.
fn select<'a>(
    cues: impl Iterator<Item = (SoundId, &'a [usize])>,
    mut clip: impl FnMut(usize) -> ClipJob,
) -> (Vec<ClipJob>, Vec<(SoundId, Vec<usize>)>) {
    let mut picked: Vec<usize> = Vec::new();
    let mut jobs = Vec::new();
    let cues = cues
        .map(|(sound, uses)| {
            let uses = uses
                .iter()
                .map(|&job| {
                    picked
                        .iter()
                        .position(|&known| known == job)
                        .unwrap_or_else(|| {
                            picked.push(job);
                            jobs.push(clip(job));
                            picked.len() - 1
                        })
                })
                .collect();
            (sound, uses)
        })
        .collect();
    (jobs, cues)
}

impl Audio {
    /// Loads a bank and keeps its clips encoded. Cue names and ids are final at once. A clip decodes when the game
    /// names its cue in [`Self::prepare`], or at once when the cue is played first, which costs that frame the
    /// decode. [`Self::set_prepared_budget`] bounds the memory of what has been decoded.
    ///
    /// Use it for a bank of which one match needs only a part. Music on the music bus and clips that could not be
    /// read are handled as in [`Self::load_bank_deferred`]. So is the whole bank without output, so recorded runs
    /// keep their clip durations.
    ///
    /// # Errors
    /// Reports an invalid bank, as the other loaders do. A clip that does not decode leaves its cue silent.
    pub fn load_bank_on_demand(
        &mut self,
        path: &DataPath,
        mut read: impl FnMut(&Path) -> Result<Arc<[u8]>, Error>,
    ) -> Result<(), Error> {
        self.load_bank_on_demand_shared(path, move |file| read(file).map(ClipBytes::from))
    }

    /// [`Self::load_bank_on_demand`] for clips that share buffers, as [`Self::load_bank_shared`] is to
    /// [`Self::load_bank_with`]. A shared buffer stays alive as long as one of its cues is installed.
    ///
    /// # Errors
    /// As [`Self::load_bank_on_demand`].
    pub fn load_bank_on_demand_shared(
        &mut self,
        path: &DataPath,
        read: impl FnMut(&Path) -> Result<ClipBytes, Error>,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Audio);
        if !self.wants_output {
            return self.load_bank_shared(path, read);
        }
        let (bank, clips) = Bank::read(path, Some(read), &self.buses)?;
        bank.validate(path)?;
        let names: Vec<String> = bank.sounds.iter().map(|(name, _)| name.clone()).collect();
        self.install(bank)?;
        let mut on_demand = Vec::new();
        let mut now = Vec::new();
        for (name, jobs) in names.iter().zip(clips.uses) {
            let Some(sound) = self.sound(name) else {
                continue;
            };
            if self.sounds[name.as_str()].bus != Bus::Music.into()
                && jobs.iter().all(|&job| clips.jobs[job].bytes.is_ok())
            {
                on_demand.push(HeldCue {
                    sound,
                    jobs,
                    used: self.now,
                    asked: false,
                });
            } else {
                now.push((sound, jobs));
            }
        }
        let mut encoded: Vec<Option<ClipBytes>> = vec![None; clips.jobs.len()];
        for &job in on_demand.iter().flat_map(|cue| &cue.jobs) {
            encoded[job] = clips.jobs[job].bytes.as_ref().ok().cloned();
        }
        if !on_demand.is_empty() {
            self.held.push(Held {
                path: path.clone(),
                clips: encoded,
                cues: on_demand,
            });
        }
        if now.is_empty() {
            return Ok(());
        }
        let mut jobs: Vec<Option<ClipJob>> = clips.jobs.into_iter().map(Some).collect();
        let (jobs, cues) = select(
            now.iter().map(|(sound, uses)| (*sound, uses.as_slice())),
            |job| jobs[job].take().expect("each job is picked once"),
        );
        self.start_decoding(path, jobs, cues)
    }

    /// Decodes the clips of these cues ahead of their first play: natively on a thread, in the browser between
    /// frames. Call it when a match knows its units, and again with cues still in use so they stay. Cues that are
    /// ready, or not from [`Self::load_bank_on_demand`], cost nothing. Name cues that share a clip together, so it
    /// decodes once. [`Self::decoded`] tells when everything asked for is ready.
    pub fn prepare(&mut self, sounds: impl IntoIterator<Item = SoundId>) {
        amper_client_core::heap_scope!(Audio);
        let sounds: Vec<SoundId> = sounds.into_iter().collect();
        let now = self.now;
        let mut batches = Vec::new();
        for held in &mut self.held {
            let mut wanted = Vec::new();
            for (index, cue) in held.cues.iter_mut().enumerate() {
                if sounds.contains(&cue.sound) {
                    cue.used = now;
                    if !cue.asked {
                        cue.asked = true;
                        wanted.push(index);
                    }
                }
            }
            if wanted.is_empty() {
                continue;
            }
            let clips = &held.clips;
            let (jobs, cues) = select(
                wanted
                    .iter()
                    .map(|&index| (held.cues[index].sound, held.cues[index].jobs.as_slice())),
                |job| ClipJob::new(Ok(clips[job].clone().expect("held clip")), false),
            );
            batches.push((held.path.clone(), jobs, cues));
        }
        for (path, jobs, cues) in batches {
            let sounds: Vec<SoundId> = cues.iter().map(|(sound, _)| *sound).collect();
            if let Err(error) = self.start_decoding(&path, jobs, cues) {
                log::warn!("{}: {error}", path.as_path().display());
                // They decode when they are played.
                for cue in self.held.iter_mut().flat_map(|held| &mut held.cues) {
                    cue.asked &= !sounds.contains(&cue.sound);
                }
            }
        }
    }

    /// Bounds the decoded memory of cues from [`Self::load_bank_on_demand`], in bytes. Above it, the cues used
    /// longest ago drop their samples at the next frame and decode again when they are next needed; a cue with a
    /// playing voice keeps them. `None`, the default, keeps everything. Choose a budget that holds what one match
    /// prepares, or cues decode over and over.
    pub fn set_prepared_budget(&mut self, bytes: Option<usize>) {
        self.prepared_budget = bytes;
    }

    /// Immediately discard decoded samples of idle on-demand cues. Playing
    /// voices and the prepared budget are unchanged. A discarded cue can be
    /// prepared again or decoded at its next play.
    pub fn release_idle_samples(&mut self) {
        for held in self.held.iter_mut().flat_map(|bank| &mut bank.cues) {
            if let Some((_, cue)) = self.sounds.get_index_mut(held.sound.0 as usize)
                && !cue.media.is_empty()
                && !self.voices.iter().any(|voice| voice.sound == held.sound)
            {
                cue.media.clear();
                held.asked = false;
            }
        }
    }

    /// The decoded memory of cues from [`Self::load_bank_on_demand`], in bytes. A clip counts for every cue that
    /// uses it.
    pub fn prepared_bytes(&self) -> usize {
        self.held
            .iter()
            .flat_map(|held| &held.cues)
            .map(|cue| self.media_bytes(cue.sound))
            .sum()
    }

    fn media_bytes(&self, sound: SoundId) -> usize {
        self.sounds
            .get_index(sound.0 as usize)
            .map_or(0, |(_, cue)| {
                let clips = cue.media.iter().filter_map(bank::Media::samples);
                clips.map(|clip| clip.buffer_bytes()).sum()
            })
    }

    /// Decodes a held cue that is about to play, if nothing has yet.
    pub(crate) fn decode_held(&mut self, sound: SoundId) {
        let Some((at, index)) = self.held.iter().enumerate().find_map(|(at, held)| {
            let index = held.cues.iter().position(|cue| cue.sound == sound)?;
            Some((at, index))
        }) else {
            return;
        };
        self.held[at].cues[index].used = self.now;
        if self
            .sounds
            .get_index(sound.0 as usize)
            .is_none_or(|(_, cue)| !cue.media.is_empty())
        {
            return;
        }
        // A worker that still has this cue is too late for it.
        self.forget_pending(|id| id == sound);
        let held = &mut self.held[at];
        let cue = &mut held.cues[index];
        cue.asked = true;
        let clips = &held.clips;
        let compact = self.compact;
        let (jobs, cues) = select(std::iter::once((sound, cue.jobs.as_slice())), |job| {
            ClipJob {
                compact,
                ..ClipJob::new(Ok(clips[job].clone().expect("held clip")), false)
            }
        });
        let mut logged = vec![false; jobs.len()];
        let decoded: Vec<_> = bank::decode_all(
            jobs,
            cfg!(target_arch = "wasm32"),
            Arc::clone(&self.decoded_bytes),
        )
        .into_iter()
        .map(Some)
        .collect();
        attach(
            &mut self.sounds,
            &held.path,
            sound,
            &cues[0].1,
            &decoded,
            &mut logged,
            &mut self.stats.decode_errors,
        );
        self.stats.decoded_late += 1;
    }

    /// Drops what no longer decodes, then the least recently used samples above the budget.
    pub(crate) fn trim_held(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let mut held = std::mem::take(&mut self.held);
        let decoding: BTreeSet<u32> = (self.decoding.iter())
            .flat_map(|decoding| decoding.cues.iter().map(|(sound, _)| sound.0))
            .collect();
        for bank in &mut held {
            // Asked for, not under way and still without samples: a clip failed. The cue stays silent.
            bank.cues.retain(|cue| {
                !cue.asked || self.media_bytes(cue.sound) > 0 || decoding.contains(&cue.sound.0)
            });
        }
        held.retain(|bank| !bank.cues.is_empty());
        self.held = held;
        let Some(budget) = self.prepared_budget else {
            return;
        };
        let mut bytes = self.prepared_bytes();
        while bytes > budget {
            let oldest = self
                .held
                .iter()
                .flat_map(|held| &held.cues)
                .filter(|cue| {
                    self.media_bytes(cue.sound) > 0
                        && !self.voices.iter().any(|voice| voice.sound == cue.sound)
                })
                .min_by(|a, b| a.used.total_cmp(&b.used))
                .map(|cue| cue.sound);
            let Some(sound) = oldest else {
                break;
            };
            bytes -= self.media_bytes(sound);
            self.release_media(sound);
        }
    }

    /// A released cue decodes again when it is next needed.
    pub(crate) fn release_held(&mut self, sound: SoundId) {
        for cue in self.held.iter_mut().flat_map(|held| &mut held.cues) {
            if cue.sound == sound {
                cue.asked = false;
            }
        }
    }

    /// Drop replaced cues together so each affected bank rebuilds clip usage only once.
    pub(crate) fn disown_held(&mut self, mut replaced: impl FnMut(SoundId) -> bool) {
        self.held.retain_mut(|held| {
            let before = held.cues.len();
            held.cues.retain(|cue| !replaced(cue.sound));
            if held.cues.is_empty() {
                return false;
            }
            if held.cues.len() != before {
                let mut used = vec![false; held.clips.len()];
                for &job in held.cues.iter().flat_map(|cue| &cue.jobs) {
                    used[job] = true;
                }
                for (clip, keep) in held.clips.iter_mut().zip(used) {
                    if !keep {
                        *clip = None;
                    }
                }
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Emit, PlayParams, tests::test_wave};
    use amper_client_core::{FrameTime, glam::Vec3};

    /// Bytes of one decoded clip of [`test_wave`]`(480)`.
    const CLIP: usize = 480 * size_of::<f32>();

    fn tick(audio: &mut Audio, now: f64) {
        let index = audio.last_decode_frame.map_or(0, |last| last + 1);
        let time = FrameTime {
            index,
            now,
            ..FrameTime::default()
        };
        audio.update(time, Vec3::ZERO, &[]);
    }

    fn wait_decoded(audio: &mut Audio) {
        // wall-clock: hang guard for the decode thread
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !audio.decoded() {
            // wall-clock: hang guard for the decode thread
            assert!(std::time::Instant::now() < deadline);
            let now = audio.now;
            tick(audio, now);
            std::thread::yield_now();
        }
    }

    /// Three cues with a clip each. The clip of `broken` does not decode.
    fn on_demand() -> Audio {
        let bank = DataPath::from_bytes(
            "audio/bank.json",
            br#"{"ann":{"files":["ann.wav"],"bus":"sfx"},"bo":{"files":["bo.wav"],"bus":"sfx"},
            "broken":{"files":["broken.wav"],"bus":"sfx"}}"#
                .as_slice(),
            0,
        );
        let mut audio = Audio::with_capacity(4);
        audio.wants_output = true;
        audio.ready = true;
        audio
            .load_bank_on_demand(&bank, |file| {
                Ok(if file.ends_with("broken.wav") {
                    Arc::from(*b"not a sound")
                } else {
                    test_wave(480)
                })
            })
            .unwrap();
        audio
    }

    fn play(audio: &mut Audio, sound: SoundId) -> bool {
        audio
            .play(sound, Emit::Ui, &PlayParams::default())
            .is_some()
    }

    #[test]
    fn a_bank_on_demand_decodes_only_what_is_prepared() {
        let mut audio = on_demand();
        let ann = audio.sound("ann").unwrap();
        assert!(audio.decoded());
        assert_eq!(audio.sample_bytes(), 0);
        audio.prepare([ann]);
        assert!(!audio.decoded());
        wait_decoded(&mut audio);
        assert_eq!((audio.sample_bytes(), audio.prepared_bytes()), (CLIP, CLIP));
        assert!(play(&mut audio, ann));
        assert_eq!(audio.stats().decoded_late, 0);
        // Asking again for a ready cue starts nothing.
        audio.prepare([ann]);
        assert!(audio.decoded());
    }

    #[test]
    fn an_unprepared_cue_plays_at_once_even_while_a_worker_has_it() {
        let mut audio = on_demand();
        let (ann, bo) = (audio.sound("ann").unwrap(), audio.sound("bo").unwrap());
        assert!(play(&mut audio, ann));
        assert_eq!(audio.stats().decoded_late, 1);
        audio.prepare([bo]);
        // Nothing attaches before the next frame, so the worker is too late for this play.
        assert!(play(&mut audio, bo));
        assert_eq!(audio.stats().decoded_late, 2);
        assert!(audio.decoded());
        assert_eq!(audio.prepared_bytes(), 2 * CLIP);
    }

    #[test]
    fn memory_pressure_drops_only_idle_samples_and_preserves_the_budget() {
        let mut audio = on_demand();
        let (ann, bo) = (audio.sound("ann").unwrap(), audio.sound("bo").unwrap());
        audio.set_prepared_budget(Some(2 * CLIP));
        assert!(play(&mut audio, ann));
        audio.decode_held(bo);
        assert_eq!(audio.prepared_bytes(), 2 * CLIP);
        audio.release_idle_samples();
        assert_eq!(audio.prepared_budget, Some(2 * CLIP));
        assert_eq!(audio.media_bytes(ann), CLIP);
        assert_eq!(audio.media_bytes(bo), 0);
        assert!(play(&mut audio, bo));
        assert_eq!(audio.prepared_bytes(), 2 * CLIP);
    }

    #[test]
    fn the_budget_drops_the_cue_used_longest_ago_but_none_that_plays() {
        let mut audio = on_demand();
        let (ann, bo) = (audio.sound("ann").unwrap(), audio.sound("bo").unwrap());
        audio.prepare([ann, bo]);
        wait_decoded(&mut audio);
        tick(&mut audio, 1.0);
        audio.prepare([ann]);
        audio.set_prepared_budget(Some(CLIP));
        tick(&mut audio, 1.0);
        assert!(audio.media_bytes(ann) > 0 && audio.media_bytes(bo) == 0);
        assert_eq!(audio.prepared_bytes(), CLIP);

        // A playing voice keeps its cue, over the budget. Once it has ended the cue can go.
        audio.set_prepared_budget(Some(0));
        assert!(play(&mut audio, ann));
        // No mixer takes the sample here, and a voice that still waits for one never ends.
        for voice in audio.voices.iter_mut() {
            voice.pending = None;
        }
        tick(&mut audio, 1.0);
        assert_eq!(audio.prepared_bytes(), CLIP);
        tick(&mut audio, 5.0);
        tick(&mut audio, 5.0);
        assert_eq!(audio.prepared_bytes(), 0);
        // It comes back when it is needed.
        assert!(play(&mut audio, ann));
        assert_eq!(audio.stats().decoded_late, 1);
    }

    #[test]
    fn a_clip_that_does_not_decode_is_logged_once_and_stays_silent() {
        for prepared in [false, true] {
            let mut audio = on_demand();
            let broken = audio.sound("broken").unwrap();
            if prepared {
                audio.prepare([broken]);
                wait_decoded(&mut audio);
            }
            for _ in 0..3 {
                assert!(!play(&mut audio, broken));
                tick(&mut audio, 0.0);
            }
            assert_eq!(audio.stats().decode_errors, 1, "prepared {prepared}");
        }
    }

    #[test]
    fn bulk_replacement_visits_each_held_cue_once_and_keeps_shared_clips() {
        let mut audio = on_demand();
        let bank = &mut audio.held[0];
        const COUNT: usize = 4096;
        let clip = bank.clips[0].clone();
        bank.clips = vec![clip; COUNT];
        bank.cues = (0..COUNT)
            .map(|i| HeldCue {
                sound: SoundId(i as u32),
                jobs: vec![i, 0],
                used: 0.,
                asked: false,
            })
            .collect();
        let mut visits = 0;
        audio.disown_held(|sound| {
            visits += 1;
            sound.0 % 2 == 0
        });
        assert_eq!(visits, COUNT);
        let bank = &audio.held[0];
        assert_eq!(bank.cues.len(), COUNT / 2);
        for (i, clip) in bank.clips.iter().enumerate() {
            assert_eq!(clip.is_some(), i == 0 || i % 2 == 1);
        }
        audio.disown_held(|_| true);
        assert!(audio.held.is_empty());
    }

    #[test]
    fn a_later_bank_takes_a_cue_over() {
        let mut audio = on_demand();
        let ann = audio.sound("ann").unwrap();
        audio.prepare([ann]);
        let bank = DataPath::from_bytes(
            "audio/bank.json",
            br#"{"ann":{"files":["ann.wav"],"bus":"sfx"}}"#.as_slice(),
            0,
        );
        audio.load_bank_with(&bank, |_| Ok(test_wave(960))).unwrap();
        assert!(audio.decoded());
        audio.set_prepared_budget(Some(0));
        tick(&mut audio, 0.0);
        assert_eq!(audio.sound("ann"), Some(ann));
        assert_eq!(audio.media_bytes(ann), 2 * CLIP);
        assert_eq!(audio.prepared_bytes(), 0);
    }
}
