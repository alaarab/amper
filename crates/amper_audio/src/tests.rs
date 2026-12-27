use super::*;

pub(crate) fn test_wave(frames: u32) -> Arc<[u8]> {
    pcm_wave(frames, 1).into()
}

pub(super) fn pcm_wave(frames: u32, channels: u16) -> Vec<u8> {
    // 48 kHz, unsigned 8-bit PCM.
    let samples = frames * u32::from(channels);
    let mut bytes = Vec::with_capacity(44 + samples as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + samples).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0");
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&48_000_u32.to_le_bytes());
    bytes.extend_from_slice(&(48_000 * u32::from(channels)).to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(b"\x08\0data");
    bytes.extend_from_slice(&samples.to_le_bytes());
    bytes.resize(44 + samples as usize, 160);
    bytes
}

#[test]
fn one_shots_free_capacity_after_their_duration() {
    let mut audio = Audio::with_capacity(1);
    let play = |audio: &mut Audio| audio.play(SoundId(0), Emit::Ui, &PlayParams::default());
    let first = play(&mut audio).unwrap();
    assert!(play(&mut audio).is_none());
    audio.update(
        FrameTime {
            now: 0.5,
            ..FrameTime::default()
        },
        Vec3::ZERO,
        &[],
    );
    assert!(play(&mut audio).is_none());
    audio.update(
        FrameTime {
            now: 1.1,
            ..FrameTime::default()
        },
        Vec3::ZERO,
        &[],
    );
    let second = play(&mut audio).unwrap();
    assert_ne!(first, second);
    audio.stop(first, 0.0);
    assert!(play(&mut audio).is_none());
}

#[test]
fn suspending_the_mixer_silences_it_and_restores_the_sliders() {
    let mut audio = Audio::null(1, 0);
    audio.set_bus_volumes(BusVolumes {
        master: 0.6,
        ..Default::default()
    });
    assert!((audio.bus_volume(Bus::Master) - 0.6).abs() < 1e-6);

    audio.set_suspended(true);
    assert!(audio.is_suspended());
    assert_eq!(audio.bus_volume(Bus::Master), 0.0);
    // A redundant event is not a change.
    audio.set_suspended(true);

    audio.set_suspended(false);
    assert!(!audio.is_suspended());
    assert!((audio.bus_volume(Bus::Master) - 0.6).abs() < 1e-6);

    // The game's own mute survives the round trip instead of being cleared with the suspend.
    audio.set_muted(true);
    audio.set_suspended(true);
    audio.set_suspended(false);
    assert_eq!(audio.bus_volume(Bus::Master), 0.0);
}

#[test]
fn muted_play_preserves_the_voice() {
    let mut audio = Audio::with_capacity(1);
    let bank: &[u8] = br#"{"surf":{"files":["surf.ogg"],"bus":"sfx","loop":true}}"#;
    audio
        .load_bank(&DataPath::from_bytes("bank.json", bank, 0))
        .unwrap();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let observed = calls.clone();
    audio.observer = Observer::new(move |call| observed.borrow_mut().push(call));
    audio.set_muted(true);
    let voice = audio
        .play(SoundId(0), Emit::Ui, &PlayParams::default())
        .unwrap();
    audio.update(
        FrameTime {
            now: 12.0,
            ..FrameTime::default()
        },
        Vec3::ZERO,
        &[],
    );
    audio.set_muted(false);
    assert!(matches!(calls.borrow().as_slice(), [
            AudioCall::MasterVolume(0.0),
            AudioCall::Play(_, _, _, Some(handle)),
            AudioCall::MasterVolume(1.0)
        ] if *handle == voice));
    assert!(
        audio
            .play(SoundId(1), Emit::Ui, &PlayParams::default())
            .is_none()
    );
    audio.stop(voice, 0.0);
    assert!(
        audio
            .play(SoundId(1), Emit::Ui, &PlayParams::default())
            .is_some()
    );
}

fn bank(audio: &mut Audio, document: &[u8]) {
    audio
        .load_bank(&DataPath::from_bytes("bank.json", document, 0))
        .unwrap();
}

fn tick(audio: &mut Audio, now: f64, position: Vec3) {
    audio.update(
        FrameTime {
            now,
            ..FrameTime::default()
        },
        position,
        &[],
    );
}

fn play_named(audio: &mut Audio, name: &str) -> Option<VoiceHandle> {
    audio.play(audio.sound(name).unwrap(), Emit::Ui, &PlayParams::default())
}

fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.0001,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn sliders_restore_after_mute_and_named_events_duck_music() {
    let mut audio = Audio::null(4, 32);
    bank(&mut audio, br#"{
        "sounds": {},
        "ducking": [{"when":"highlight","duck":"music","db":-6,"attack":0.25,"hold":0.25,"release":0.5}]
    }"#);
    audio.set_bus_volumes(BusVolumes {
        master: 0.8,
        music: 0.75,
        sfx: 0.5,
        ui: 0.25,
        voice: 0.5,
    });
    close(audio.bus_volume(Bus::Sfx), 0.5);
    close(audio.bus_volume(Bus::Ui), 0.25);
    close(audio.bus_volume(Bus::Voice), 0.5);
    audio.set_muted(true);
    audio.set_bus_volume(Bus::Master, 0.4);
    close(audio.bus_volume(Bus::Master), 0.0);
    audio.set_muted(false);
    close(audio.bus_volume(Bus::Master), 0.4);
    audio.trigger("other");
    tick(&mut audio, 1.0, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.75);

    audio.trigger("highlight");
    tick(&mut audio, 1.125, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.563);
    tick(&mut audio, 1.25, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.37589043);
    audio.trigger("highlight"); // Extend the hold without restarting the attack.
    tick(&mut audio, 1.5, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.37589043);
    tick(&mut audio, 1.875, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.6564726);
    tick(&mut audio, 2.0, Vec3::ZERO);
    close(audio.bus_volume(Bus::Music), 0.75);
}

#[test]
fn steals_lowest_priority_then_oldest_within_the_full_bus() {
    let mut audio = Audio::null(5, 32);
    for name in ["detail", "world", "signal"] {
        audio
            .register_bus(BusSpec::new(name).parent(Bus::Sfx))
            .unwrap();
    }
    bank(
        &mut audio,
        br#"{
        "old_important":{"files":["tone.ogg"], "bus":"detail", "class":"important", "loop":true},
        "ambient":{"files":["tone.ogg"], "bus":"world", "class":"ambient", "limit":2, "loop":true},
        "critical":{"files":["tone.ogg"], "bus":"signal", "priority":10, "limit":2, "loop":true},
        "ui":{"files":["tone.ogg"], "bus":"ui", "class":"ambient", "loop":true}
    }"#,
    );
    audio.set_voice_limit(Bus::Sfx, 3);
    let ui = play_named(&mut audio, "ui").unwrap();
    let important = play_named(&mut audio, "old_important").unwrap();
    let ambient_first = play_named(&mut audio, "ambient").unwrap();
    let ambient_second = play_named(&mut audio, "ambient").unwrap();
    let critical = play_named(&mut audio, "critical").unwrap();
    assert!(audio.voice_mix(ambient_first).is_none());
    assert!(audio.voice_mix(ambient_second).is_some());
    play_named(&mut audio, "critical").unwrap();
    assert!(audio.voice_mix(ambient_second).is_none());
    assert!(play_named(&mut audio, "ambient").is_none());
    for active in [ui, important, critical] {
        assert!(audio.voice_mix(active).is_some());
    }
    assert_eq!(audio.active_voices(Bus::Sfx), 3);
    assert_eq!(audio.active_voices(Bus::Master), 4);
    assert_eq!(audio.stats().stolen, 2);
    assert_eq!(audio.stats().rejected, 1);
    let victims: Vec<_> = audio
        .drain_calls()
        .filter_map(|call| match call {
            AudioCall::Stolen(handle, _) => Some(handle),
            _ => None,
        })
        .collect();
    assert_eq!(victims, [ambient_first, ambient_second]);
}

#[test]
fn cooldown_and_instance_limit_apply_before_voice_stealing() {
    let mut audio = Audio::with_capacity(2);
    bank(&mut audio, br#"{"cue":{"files":["tone.ogg"],"bus":"sfx","cooldown":0.5,"max_instances":1,"duration":2}}"#);
    let first = play_named(&mut audio, "cue").unwrap();
    tick(&mut audio, 0.25, Vec3::ZERO);
    assert!(play_named(&mut audio, "cue").is_none());
    tick(&mut audio, 0.75, Vec3::ZERO);
    assert!(play_named(&mut audio, "cue").is_none());
    audio.stop(first, 0.0);
    let second = play_named(&mut audio, "cue").unwrap();
    audio.stop(second, 0.0);
    tick(&mut audio, 1.0, Vec3::ZERO);
    assert!(play_named(&mut audio, "cue").is_none());
    tick(&mut audio, 1.25, Vec3::ZERO);
    assert!(play_named(&mut audio, "cue").is_some());
    assert_eq!(audio.stats().stolen, 0);
}

#[test]
fn music_keeps_both_tracks_until_the_crossfade_finishes() {
    let mut audio = Audio::with_capacity(0);
    let [a, b, c] = [SoundId(1), SoundId(2), SoundId(3)];
    let check = |audio: &Audio, sound, expected| {
        let actual = audio
            .music_layers()
            .into_iter()
            .flatten()
            .find(|layer| layer.sound == sound);
        match expected {
            Some(gain) => close(actual.unwrap().gain, gain),
            None => assert!(actual.is_none()),
        }
    };
    audio.music(Some(a), 0.0);
    audio.music(Some(b), 2.0);
    check(&audio, a, Some(1.0));
    check(&audio, b, Some(0.0));
    tick(&mut audio, 1.0, Vec3::ZERO);
    check(&audio, a, Some(0.5));
    check(&audio, b, Some(0.5));
    audio.music(Some(c), 1.0);
    check(&audio, a, None);
    check(&audio, b, Some(0.5));
    tick(&mut audio, 1.5, Vec3::ZERO);
    check(&audio, b, Some(0.25));
    check(&audio, c, Some(0.5));
    tick(&mut audio, 2.0, Vec3::ZERO);
    check(&audio, b, None);
    check(&audio, c, Some(1.0));
    audio.music(None, 0.5);
    tick(&mut audio, 2.25, Vec3::ZERO);
    check(&audio, c, Some(0.5));
    tick(&mut audio, 2.5, Vec3::ZERO);
    check(&audio, c, None);
}

struct RigAt(Vec3);

impl Sockets for RigAt {
    fn socket(
        &self,
        _: RigId,
        _: amper_client_core::SocketId,
    ) -> Option<amper_client_core::glam::Affine3A> {
        None
    }

    fn root(&self, rig: RigId) -> Option<amper_client_core::glam::Affine3A> {
        (rig == RigId(1)).then(|| amper_client_core::glam::Affine3A::from_translation(self.0))
    }
}

#[test]
fn moving_listener_and_rig_use_curve_and_camera_right() {
    let mut audio = Audio::with_capacity(4);
    bank(
        &mut audio,
        br#"{"cue":{"files":["tone.ogg"],"bus":"sfx","loop":true,
        "attenuation":{"near":2,"far":10,"exponent":2}}}"#,
    );
    let handle = audio
        .play(
            audio.sound("cue").unwrap(),
            Emit::Rig(RigId(1)),
            &PlayParams::default(),
        )
        .unwrap();
    // Only an update knows where a rig is. With output the cue waits for that update and starts at the mix it
    // computes (mix_tests::a_rig_cue_starts_at_its_real_gain_and_pan); nothing sounds at this placeholder.
    assert_eq!(
        audio.voice_mix(handle),
        Some(Mix {
            gain: 0.0,
            pan: 0.0
        })
    );
    let listener = Listener {
        position: Vec3::ZERO,
        right: Vec3::Z,
    };
    for (position, gain, pan) in [
        (Vec3::Z, 1.0, 1.0),
        (Vec3::NEG_Z * 6.0, 0.25, -1.0),
        (Vec3::X * 6.0, 0.25, 0.0),
        (Vec3::Y * 11.0, 0.0, 0.0),
    ] {
        audio.update_spatial(FrameTime::default(), listener, &RigAt(position), &[]);
        let mix = audio.voice_mix(handle).unwrap();
        close(mix.gain, gain);
        close(mix.pan, pan);
    }
}

#[test]
fn footsteps_use_the_game_surface_and_contact_lookup() {
    let mut audio = Audio::null(4, 8);
    let position = Vec3::new(3.0, 2.0, 1.0);
    audio.set_footstep_surface(Box::new(move |p| SurfaceId(u32::from(p == position))));
    audio.set_footstep_cue(Box::new(|rig, foot, speed, surface| {
        (rig == RigId(1) && foot == 1 && speed == 3.0 && surface == SurfaceId(1))
            .then_some((SoundId(12), PlayParams::default()))
    }));
    audio.update_spatial(
        FrameTime::default(),
        Vec3::ZERO.into(),
        &RigAt(position),
        &[AnimEvent::FootContact {
            rig: RigId(1),
            foot: 1,
            speed: 3.0,
        }],
    );
    assert!(matches!(audio.drain_calls().next(),
        Some(AudioCall::Play(SoundId(12), Emit::World(p), _, Some(_))) if p == position));
}

#[test]
fn null_backend_records_bounded_calls_and_counts_live_voices() {
    let mut audio = Audio::null(2, 2);
    let id = SoundId(3);
    let params = PlayParams::default();
    let voice = audio.play(id, Emit::Ui, &params).unwrap();
    audio.set_muted(true);
    audio.stop(voice, 0.25);
    assert_eq!(audio.active_voices(Bus::Master), 0);
    assert_eq!(audio.stats().unrecorded_calls, 1);
    assert_eq!(
        audio.drain_calls().collect::<Vec<_>>(),
        [
            AudioCall::Play(id, Emit::Ui, params, Some(voice)),
            AudioCall::MasterVolume(0.0),
        ]
    );
    audio.set_muted(false);
    assert_eq!(
        audio.drain_calls().next(),
        Some(AudioCall::MasterVolume(1.0))
    );
}

const TONE: &[u8] = include_bytes!("../tests/fixtures/tone.ogg");

fn same_samples(a: &bank::Clip, b: &bank::Clip) -> bool {
    a.sample_rate == b.sample_rate
        && a.len() == b.len()
        && (0..a.len()).all(|index| frame_bits(a.frame(index)) == frame_bits(b.frame(index)))
}

pub(super) fn same_kira_samples(
    a: &bank::Clip,
    b: &kira::sound::static_sound::StaticSoundData,
) -> bool {
    a.sample_rate == b.sample_rate
        && a.len() == b.frames.len()
        && b.frames
            .iter()
            .enumerate()
            .all(|(index, &frame)| frame_bits(a.frame(index)) == frame_bits(frame))
}

fn frame_bits(frame: kira::Frame) -> [u32; 2] {
    [frame.left.to_bits(), frame.right.to_bits()]
}

#[test]
fn reused_decoders_decode_exactly_as_kira() {
    let fresh = kira::sound::static_sound::StaticSoundData::from_cursor(std::io::Cursor::new(TONE))
        .unwrap();
    let mut decoders = bank::Decoders::default();
    for _ in 0..3 {
        assert!(same_kira_samples(
            &decoders.decode(TONE.into()).unwrap(),
            &fresh
        ));
    }
    assert_eq!(decoders.len(), 1);
}

/// One-off check on a real corpus: `AMPER_AUDIO_CORPUS=<effects.json>` (clip name to `[start, length]` in the
/// sibling `.bin`), run with `--ignored`.
#[test]
#[ignore]
fn reused_decoders_decode_a_corpus_exactly_as_kira() {
    let index = std::path::PathBuf::from(std::env::var("AMPER_AUDIO_CORPUS").unwrap());
    let ranges: std::collections::BTreeMap<String, [usize; 2]> =
        DataPath::new(index.clone()).json().unwrap();
    let bytes = std::fs::read(index.with_extension("bin")).unwrap();
    let mut decoders = bank::Decoders::default();
    let (mut fresh_time, mut cached_time) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    for (name, [start, length]) in &ranges {
        let clip: std::sync::Arc<[u8]> = bytes[*start..start + length].into();
        // wall-clock: real time, this ignored one-off reports decode cost
        let started = std::time::Instant::now();
        let fresh = kira::sound::static_sound::StaticSoundData::from_cursor(std::io::Cursor::new(
            clip.clone(),
        ))
        .unwrap();
        fresh_time += started.elapsed();
        // wall-clock: real time
        let started = std::time::Instant::now();
        let cached = decoders.decode(clip).unwrap();
        cached_time += started.elapsed();
        assert!(same_kira_samples(&cached, &fresh), "{name}");
    }
    let shared: Arc<[u8]> = bytes.as_slice().into();
    let jobs = ranges
        .values()
        .map(|&[start, length]| {
            let clip = ClipBytes::slice(Arc::clone(&shared), start..start + length).unwrap();
            bank::ClipJob::new(Ok(clip), false)
        })
        .collect();
    // wall-clock: real time
    let started = std::time::Instant::now();
    let decoded = bank::decode_all(
        jobs,
        false,
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    );
    let threaded_time = started.elapsed();
    for ((name, &[start, length]), clip) in ranges.iter().zip(&decoded) {
        let fresh = kira::sound::static_sound::StaticSoundData::from_cursor(std::io::Cursor::new(
            bytes[start..start + length].to_vec(),
        ))
        .unwrap();
        let clip = clip.as_ref().unwrap().samples().unwrap();
        assert!(same_kira_samples(clip, &fresh), "{name}");
    }
    let pcm_bytes: usize = decoded
        .iter()
        .map(|clip| clip.as_ref().unwrap().samples().unwrap().sample_bytes())
        .sum();
    println!(
        "{} clips identical; {} decoders; kira {fresh_time:?}, cached {cached_time:?}, bank threads {threaded_time:?}; \
         decoded {:.1} MB",
        ranges.len(),
        decoders.len(),
        pcm_bytes as f64 / 1e6
    );
}

/// Every way to load a bank, with a mono and a stereo clip that two cues share.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_clips_take_half_the_memory_and_keep_every_sample() {
    let document = br#"{"tone":{"files":["mono.wav","stereo.wav"],"bus":"sfx"},
        "alias":{"files":["mono.wav","stereo.wav"],"bus":"ui"}}"#;
    let clip = |file: &Path| -> Result<Arc<[u8]>, Error> {
        let mut bytes = pcm_wave(480, if file.ends_with("mono.wav") { 1 } else { 2 });
        for (index, sample) in bytes[44..].iter_mut().enumerate() {
            // Both ends of the range too.
            *sample = (index * 37 % 256) as u8;
        }
        Ok(bytes.into())
    };
    let load = |how: usize, compact: bool| {
        let mut audio = Audio::with_capacity(4);
        audio.wants_output = true;
        audio.set_compact_samples(compact);
        let bank = deferred_bank(document);
        match how {
            0 => audio.load_bank_with(&bank, clip).unwrap(),
            1 => audio.load_bank_deferred(&bank, clip).unwrap(),
            _ => {
                audio.load_bank_on_demand(&bank, clip).unwrap();
                let cues = ["tone", "alias"].map(|name| audio.sound(name).unwrap());
                if how == 2 {
                    audio.prepare(cues);
                } else {
                    for cue in cues {
                        audio.decode_held(cue);
                    }
                }
            }
        }
        wait_decoded(&mut audio);
        audio
    };
    for how in 0..4 {
        let (whole, compact) = (load(how, false), load(how, true));
        assert!(whole.sample_bytes() > 0);
        assert_eq!(compact.sample_bytes() * 2, whole.sample_bytes(), "{how}");
        for name in ["tone", "alias"] {
            let media = |audio: &Audio| audio.sounds[name].media.clone();
            for (whole, compact) in media(&whole).iter().zip(media(&compact)) {
                let (whole, compact) = (whole.samples().unwrap(), compact.samples().unwrap());
                assert_eq!((whole.len(), whole.sample_rate), (480, compact.sample_rate));
                assert_eq!(compact.len(), 480);
                for index in 0..480 {
                    assert!(whole.frame(index) == compact.frame(index), "{how} {name}");
                }
                assert!(whole.music_frames().frames == compact.music_frames().frames);
            }
        }
    }
}

/// The 16-bit samples and the scale of a clip as the first, unhurried way to make them computed both.
fn packed(clip: &bank::Clip) -> (Vec<i16>, f32) {
    let stereo = matches!(clip.samples, bank::ClipSamples::Stereo(_));
    let values: Vec<f32> = (0..clip.len())
        .flat_map(|index| {
            let frame = clip.frame(index);
            [Some(frame.left), stereo.then_some(frame.right)]
        })
        .flatten()
        .collect();
    let low = values.iter().copied().fold(0.0_f32, f32::min);
    let high = values.iter().copied().fold(0.0_f32, f32::max);
    let scale = if low >= -1.0 && high <= 32_767.0 / 32_768.0 {
        1.0 / 32_768.0
    } else {
        high.max(-low) / 32_767.0
    };
    let samples = values.iter().map(|value| (value / scale).round() as i16);
    (samples.collect(), scale)
}

fn assert_packed(compact: &bank::Clip, whole: &bank::Clip) {
    let bank::ClipSamples::Compact {
        samples,
        stereo,
        scale,
    } = &compact.samples
    else {
        panic!("not compact");
    };
    let expected = packed(whole);
    assert_eq!(compact.sample_rate, whole.sample_rate);
    assert_eq!(
        *stereo,
        matches!(whole.samples, bank::ClipSamples::Stereo(_))
    );
    assert_eq!(scale.to_bits(), expected.1.to_bits());
    assert!(*samples == expected.0);
}

#[test]
fn a_clip_packed_in_blocks_has_the_samples_of_one_packed_whole() {
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let waves = [1, 2].map(|channels| {
        // More than two blocks and a bit.
        let mut bytes = pcm_wave(20_001, channels);
        for (index, sample) in bytes[44..].iter_mut().enumerate() {
            *sample = (index * 37 % 251) as u8;
        }
        bytes
    });
    for file in [TONE, waves[0].as_slice(), waves[1].as_slice()] {
        let whole = bank::Decoders::default().decode(file.into()).unwrap();
        let job = || bank::ClipJob {
            compact: true,
            ..bank::ClipJob::new(Ok(ClipBytes::from(Arc::<[u8]>::from(file))), false)
        };
        let eager = bank::decode_all(vec![job()], false, Arc::clone(&counter));
        assert_packed(eager[0].as_ref().unwrap().samples().unwrap(), &whole);

        // The browser's way: it stops after every packet and every block.
        let mut decoders = bank::Decoders::default();
        let count = |compact: bool, decoders: &mut bank::Decoders| {
            let job = bank::ClipJob { compact, ..job() };
            let mut part =
                bank::PartialClip::start(job, decoders).unwrap_or_else(|_| panic!("not a clip"));
            let mut pauses = 0;
            loop {
                match part.run(|| true, decoders, &counter) {
                    Ok(media) => return (media.unwrap(), pauses),
                    Err(rest) => part = rest,
                }
                pauses += 1;
            }
        };
        let (_, decoding) = count(false, &mut decoders);
        let (slow, pauses) = count(true, &mut decoders);
        assert_packed(slow.samples().unwrap(), &whole);
        let blocks = whole.len().div_ceil(8192);
        assert_eq!(pauses - decoding, 2 * blocks - 1, "both passes stop");
    }
    // Values that are rounded, within full scale and above it.
    for gain in [0.7_f32, 1.9] {
        let value = |index: usize| (index as f32 * 0.37).sin() * gain;
        for samples in [
            bank::ClipSamples::Mono((0..20_001).map(value).collect()),
            bank::ClipSamples::Stereo(
                (0..20_001)
                    .map(|index| kira::Frame::new(value(index), -value(index + 7)))
                    .collect(),
            ),
        ] {
            let whole = bank::Clip::new(48_000, samples, Arc::clone(&counter));
            assert_packed(&whole.compact().unwrap(), &whole);
        }
    }
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "dropped clips are no longer counted"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn compact_samples_leave_predecoded_stereo_music_as_it_is() {
    let document = br#"{"song":{"files":["stereo.wav","mono.wav"],"bus":"music","stream":false},
        "hit":{"files":["other.wav"],"bus":"sfx"}}"#;
    let mut audio = Audio::with_capacity(4);
    audio.wants_output = true;
    audio.set_compact_samples(true);
    audio
        .load_bank_with(&deferred_bank(document), |file| {
            Ok(pcm_wave(480, if file.ends_with("mono.wav") { 1 } else { 2 }).into())
        })
        .unwrap();
    let clip = |name: &str, at: usize| Arc::clone(audio.sounds[name].media[at].samples().unwrap());
    let is_compact = |clip: &bank::Clip| matches!(clip.samples, bank::ClipSamples::Compact { .. });
    let song = clip("song", 0);
    assert!(!is_compact(&song));
    let before = audio.sample_bytes();
    song.music_frames();
    assert_eq!(audio.sample_bytes(), before, "playing it needs no copy");
    assert!(is_compact(&clip("song", 1)), "mono music");
    assert!(is_compact(&clip("hit", 0)), "a stereo effect");
}

#[test]
fn a_compact_clip_above_full_scale_keeps_its_peaks() {
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let clip = |samples: Vec<f32>| {
        bank::Clip::new(
            48_000,
            bank::ClipSamples::Mono(samples.into()),
            Arc::clone(&counter),
        )
    };
    let compact = clip(vec![1.5, -0.25, 0.0, -1.2]).compact().unwrap();
    for (index, expected) in [1.5, -0.25, 0.0, -1.2].into_iter().enumerate() {
        assert!((compact.frame(index).left - expected).abs() < 1.5 / 32_767.0);
    }
    assert!(clip(vec![f32::NAN]).compact().is_none());
    assert!(compact.compact().is_none());
}

#[test]
fn decoded_bank_duration_and_seed_variation_drive_playback() {
    let mut audio = Audio::with_capacity(4);
    let bank = DataPath::from_bytes(
        "audio/bank.json",
        br#"{"tone":{
        "files":["tone.ogg"],"bus":"ui","pitch":[0.8,1.2],"volume_range":[0.75,1],"limit":4
    }}"#
        .as_slice(),
        0,
    );
    audio
        .load_bank_with(&bank, |file| {
            assert_eq!(file, Path::new("audio/tone.ogg"));
            Ok(TONE.into())
        })
        .unwrap();
    let id = audio.sound("tone").unwrap();
    let params = PlayParams {
        seed: 25,
        ..PlayParams::default()
    };
    let a = audio.play(id, Emit::Ui, &params).unwrap();
    let b = audio.play(id, Emit::Ui, &params).unwrap();
    let c = audio
        .play(id, Emit::Ui, &PlayParams { seed: 26, ..params })
        .unwrap();
    let pitch = audio.voice_pitch(a).unwrap();
    assert!((0.8..=1.2).contains(&pitch));
    assert_eq!(audio.voice_pitch(a), audio.voice_pitch(b));
    assert_ne!(audio.voice_pitch(a), audio.voice_pitch(c));
    assert_eq!(audio.voice_mix(a), audio.voice_mix(b));
    assert_ne!(audio.voice_mix(a), audio.voice_mix(c));

    let error = audio
        .load_bank_with(&bank, |_| Ok(b"invalid audio".as_slice().into()))
        .unwrap_err();
    assert!(error.to_string().contains("tone.ogg"));
    assert_eq!(audio.sound("tone"), Some(id));
    tick(&mut audio, 0.11, Vec3::ZERO);
    assert_eq!(audio.active_voices(Bus::Master), 0);
}

/// Stops a test whose decode thread never answers. No test checks it: a loaded machine may not schedule that
/// thread for a while.
const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

/// Advances frames until `done`: clips decode on another thread. Each frame uses a new index, since the decode
/// pass runs once per index.
fn wait_for(audio: &mut Audio, mut done: impl FnMut(&Audio) -> bool) {
    // wall-clock: hang guard
    let deadline = std::time::Instant::now() + HANG_GUARD;
    let mut index = audio.last_decode_frame.map_or(0, |last| last + 1);
    // wall-clock: hang guard
    while std::time::Instant::now() < deadline {
        if done(audio) {
            return;
        }
        audio.update(
            FrameTime {
                index,
                ..FrameTime::default()
            },
            Vec3::ZERO,
            &[],
        );
        index += 1;
        // wall-clock: poll backoff, the decode thread has no signal the frame loop can block on
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    panic!("audio condition was not met within {HANG_GUARD:?}");
}

/// Advances frames until every deferred bank has attached.
fn wait_decoded(audio: &mut Audio) {
    wait_for(audio, Audio::decoded);
}

fn deferred_bank(document: &[u8]) -> DataPath {
    DataPath::from_bytes("audio/bank.json", document, 0)
}

/// Holds a native decode worker at its start, so a test controls when its results arrive.
#[cfg(not(target_arch = "wasm32"))]
struct DecodeHold {
    release: std::sync::mpsc::Sender<()>,
    started: std::sync::mpsc::Receiver<()>,
    finished: std::sync::mpsc::Receiver<()>,
}

#[cfg(not(target_arch = "wasm32"))]
impl DecodeHold {
    fn install(audio: &mut Audio) -> Self {
        let (started, waiting) = std::sync::mpsc::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let (finished, done) = std::sync::mpsc::channel();
        audio.decode_gate = Some(DecodeGate {
            started,
            release: blocked,
            finished,
        });
        Self {
            release,
            started: waiting,
            finished: done,
        }
    }

    fn wait_started(&self) {
        self.started
            .recv_timeout(HANG_GUARD)
            .expect("decode thread started");
    }

    fn release(&self) {
        let _ = self.release.send(());
    }

    fn wait_finished(&self) {
        self.finished
            .recv_timeout(HANG_GUARD)
            .expect("decode thread finished");
    }
}

#[test]
fn bank_media_paths_stay_under_the_bank_parent() {
    for deferred in [false, true] {
        let mut audio = Audio::with_capacity(1);
        audio.wants_output = deferred;
        for file in [
            "/absolute.wav",
            "../outside.wav",
            "sub/%2e%2e/outside.wav",
            "%2f%2fexample.com/wrong.wav",
            "a%5cb.wav",
            "clip.wav?query",
            "bad%0apath.wav",
            "raw space.wav",
        ] {
            let document = format!(r#"{{"cue":{{"files":["{file}"],"bus":"ui"}}}}"#);
            let bank = deferred_bank(document.as_bytes());
            let read = |_: &Path| panic!("invalid media path reached the reader: {file}");
            let result = if deferred {
                audio.load_bank_deferred(&bank, read)
            } else {
                audio.load_bank_with(&bank, read)
            };
            assert!(result.unwrap_err().to_string().contains(file));
            assert!(audio.sound("cue").is_none());
        }

        let bank =
            deferred_bank(br#"{"cue":{"files":["./nested/Open(U)%20tone.ogg"],"bus":"ui"}}"#);
        let read = |path: &Path| {
            let expected = if cfg!(target_arch = "wasm32") {
                "audio/nested/Open(U)%20tone.ogg"
            } else {
                "audio/nested/Open(U) tone.ogg"
            };
            assert_eq!(path, Path::new(expected));
            Ok(TONE.into())
        };
        if deferred {
            audio.load_bank_deferred(&bank, read).unwrap();
        } else {
            audio.load_bank_with(&bank, read).unwrap();
        }
        assert!(audio.sound("cue").is_some());
    }
}

#[test]
#[cfg(target_arch = "wasm32")]
fn timeline_playback_decodes_a_deferred_browser_cue_before_its_turn() {
    for windowed in [false, true] {
        let mut audio = Audio::with_capacity(1);
        audio.wants_output = true;
        audio.ready = true;
        let bank = deferred_bank(br#"{"tone":{"files":["tone.wav"],"bus":"ui","stream":false}}"#);
        audio
            .load_bank_deferred(&bank, |_| Ok(test_wave(480)))
            .unwrap();
        let sound = audio.sound("tone").unwrap();
        assert!(!audio.decoded());
        let voice = if windowed {
            audio.play_window(
                sound,
                CueWindow {
                    duration: 0.005,
                    ..Default::default()
                },
                1.,
            )
        } else {
            audio.play_at(sound, 0.001, 1.)
        };
        assert!(voice.is_some());
        assert!(audio.decoded());
    }
}

#[test]
fn deferred_load_attaches_the_same_media_as_eager_load() {
    let bank = deferred_bank(
        br#"{"tone":{"files":["tone.ogg"],"bus":"ui","pitch":[0.8,1.2]},
        "looped":{"files":["tone.ogg"],"bus":"sfx","loop":true}}"#,
    );
    let mut eager = Audio::with_capacity(4);
    eager
        .load_bank_with(&bank, |file| {
            assert_eq!(file, Path::new("audio/tone.ogg"));
            Ok(TONE.into())
        })
        .unwrap();

    let mut deferred = Audio::with_capacity(4);
    deferred.wants_output = true; // Deferred decoding only happens with output wanted.
    assert!(deferred.decoded());
    deferred
        .load_bank_deferred(&bank, |file| {
            assert_eq!(file, Path::new("audio/tone.ogg"));
            Ok(TONE.into())
        })
        .unwrap();
    assert!(!deferred.decoded());
    wait_decoded(&mut deferred);
    assert!(deferred.decoded());

    // Both expected cues resolve and keep their clips; zipping the maps alone would hide a dropped cue.
    assert_eq!(deferred.sounds.len(), eager.sounds.len());
    for name in ["tone", "looped"] {
        assert!(eager.sound(name).is_some(), "{name}");
        assert_eq!(deferred.sound(name), eager.sound(name), "{name}");
    }
    for (name, eager_cue) in eager.sounds.iter() {
        let deferred_cue = deferred.sounds.get(name).expect(name);
        assert_eq!(eager_cue.media.len(), deferred_cue.media.len(), "{name}");
        assert!(!deferred_cue.media.is_empty(), "{name}");
        for (a, b) in eager_cue.media.iter().zip(&deferred_cue.media) {
            // Both cues share one decoded file, so compare the samples bit for bit.
            assert!(
                same_samples(a.samples().unwrap(), b.samples().unwrap()),
                "{name}"
            );
        }
    }
}

// Native: the browser decodes a played cue's clips synchronously, so it is never silent before attach.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_cue_played_before_attach_is_silent_then_plays() {
    let mut audio = Audio::with_capacity(4);
    audio.wants_output = true;
    audio.ready = true;
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"tone":{"files":["tone.ogg"],"bus":"ui"}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    let tone = audio.sound("tone").unwrap();
    // Attaching happens in begin_frame only, so before any tick the cue deterministically has no clips:
    // it plays nothing, leaves no stale voice, and is not yet reported as decoded.
    assert!(audio.play(tone, Emit::Ui, &PlayParams::default()).is_none());
    assert_eq!(audio.active_voices(Bus::Master), 0);
    assert!(!audio.decoded());
    wait_decoded(&mut audio);
    assert!(audio.play(tone, Emit::Ui, &PlayParams::default()).is_some());
    assert_eq!(audio.active_voices(Bus::Master), 1);
    assert_eq!(audio.stats().rejected, 1);
}

#[test]
fn superseded_or_empty_deferred_banks_do_not_hold_decoded_back() {
    let mut audio = Audio::with_capacity(0);
    audio.wants_output = true;
    audio
        .load_bank_deferred(&deferred_bank(br#"{}"#), |_| unreachable!())
        .unwrap();
    assert!(audio.decoded());
    let path = deferred_bank(br#"{"tone":{"files":["tone.ogg"],"bus":"ui"}}"#);
    audio
        .load_bank_deferred(&path, |_| Ok(TONE.into()))
        .unwrap();
    assert!(!audio.decoded());
    // The eager reload replaces the only deferred cue: nothing is left to attach, so decoded() must not wait for
    // the superseded worker.
    audio.load_bank_with(&path, |_| Ok(TONE.into())).unwrap();
    assert!(audio.decoded());
}

#[test]
fn music_requested_before_unlock_plays_once_the_output_is_ready() {
    let mut audio = Audio::with_capacity(0);
    audio.wants_output = true; // Output requested but not unlocked yet.
    audio
        .load_bank_with(
            &deferred_bank(br#"{"track":{"files":["track.ogg"],"bus":"music","loop":true}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    let track = audio.sound("track").unwrap();
    audio.music(Some(track), 0.0);
    assert_eq!(audio.stats().rejected, 0);
    audio.update(FrameTime::default(), Vec3::ZERO, &[]);
    assert!(audio.music_layers().iter().all(Option::is_none));

    // Unlocking the output lets the next frame start the queued track.
    audio.ready = true;
    audio.update(
        FrameTime {
            index: 1,
            ..FrameTime::default()
        },
        Vec3::ZERO,
        &[],
    );
    let layer = audio
        .music_layers()
        .into_iter()
        .flatten()
        .find(|layer| layer.sound == track)
        .expect("queued track started once the output was ready");
    close(layer.gain, 1.0);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn deferred_attachment_runs_once_per_frame_index() {
    let mut audio = Audio::with_capacity(0);
    audio.wants_output = true;
    let hold = DecodeHold::install(&mut audio);
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"tone":{"files":["tone.ogg"],"bus":"ui"}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    hold.wait_started();

    // The frame's first begin_frame finds nothing to attach; the worker's result arrives afterwards.
    let frame = FrameTime {
        index: 1,
        ..FrameTime::default()
    };
    audio.begin_frame(frame);
    hold.release();
    hold.wait_finished();

    // The client's second begin_frame for the same frame must not attach; the next frame index does.
    audio.update(frame, Vec3::ZERO, &[]);
    assert!(!audio.decoded());
    audio.update(
        FrameTime {
            index: 2,
            ..FrameTime::default()
        },
        Vec3::ZERO,
        &[],
    );
    assert!(audio.decoded());
}

// Native: the browser decodes the track's clips synchronously when it is requested.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn music_requested_before_its_media_attaches_plays_afterwards() {
    let mut audio = Audio::with_capacity(0);
    audio.wants_output = true;
    audio.ready = true; // Output enabled, as natively: only the clips still wait.
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"track":{"files":["tone.ogg"],"bus":"music","loop":true}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    let track = audio.sound("track").unwrap();
    // Requested before the first begin_frame, so the clips cannot be attached yet: the request waits for them
    // instead of being rejected.
    audio.music(Some(track), 0.0);
    assert_eq!(audio.stats().rejected, 0);
    assert!(audio.music_layers().iter().all(Option::is_none));
    wait_decoded(&mut audio);
    let layers = audio.music_layers();
    let layer = layers
        .into_iter()
        .flatten()
        .find(|layer| layer.sound == track)
        .expect("queued track started after its clips attached");
    close(layer.gain, 1.0);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_later_music_command_cancels_a_track_waiting_for_deferred_media() {
    let mut audio = Audio::with_capacity(0);
    audio.wants_output = true;
    audio.ready = true; // Output enabled, as natively: a queued track must not outlive a later command.
    audio
        .load_bank_with(
            &deferred_bank(br#"{"ready":{"files":["ready.ogg"],"bus":"music","loop":true}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    let ready = audio.sound("ready").unwrap();

    // Stopping while the deferred track still waits leaves it stopped.
    let hold = DecodeHold::install(&mut audio);
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"stopped":{"files":["stopped.ogg"],"bus":"music","loop":true}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    hold.wait_started();
    let stopped = audio.sound("stopped").unwrap();
    audio.music(Some(stopped), 0.0);
    audio.music(None, 0.0);
    hold.release();
    hold.wait_finished();
    wait_decoded(&mut audio);
    assert!(audio.music_layers().iter().all(Option::is_none));

    // Switching to a track whose media is ready also cancels the waiting one.
    let hold = DecodeHold::install(&mut audio);
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"replaced":{"files":["replaced.ogg"],"bus":"music","loop":true}}"#),
            |_| Ok(TONE.into()),
        )
        .unwrap();
    hold.wait_started();
    let replaced = audio.sound("replaced").unwrap();
    audio.music(Some(replaced), 0.0);
    audio.music(Some(ready), 0.0);
    hold.release();
    hold.wait_finished();
    wait_decoded(&mut audio);
    let layers = audio.music_layers();
    assert!(layers.iter().flatten().all(|layer| layer.sound == ready));
    let layer = layers
        .into_iter()
        .flatten()
        .find(|layer| layer.sound == ready)
        .expect("switched track plays");
    close(layer.gain, 1.0);
}

#[test]
fn a_failing_clip_logs_once_and_leaves_only_its_cues_silent() {
    let mut audio = Audio::with_capacity(4);
    audio.wants_output = true;
    audio.ready = true;
    audio
        .load_bank_deferred(
            &deferred_bank(
                br#"{"broken":{"files":["broken.ogg","also_broken.ogg"],"bus":"sfx"},
                "shared":{"files":["broken.ogg"],"bus":"sfx"},
                "fine":{"files":["tone.ogg"],"bus":"sfx"}}"#,
            ),
            |file| {
                Ok(if file == Path::new("audio/tone.ogg") {
                    TONE.into()
                } else {
                    b"not audio".as_slice().into()
                })
            },
        )
        .unwrap();
    wait_decoded(&mut audio);
    // "broken" has two distinct corrupt clips and "shared" uses one of them: each clip is logged once, so two
    // errors, not one per cue or one per cue-with-a-failure.
    assert_eq!(audio.stats().decode_errors, 2);
    for name in ["broken", "shared"] {
        assert!(
            audio
                .play(audio.sound(name).unwrap(), Emit::Ui, &PlayParams::default())
                .is_none(),
            "{name}"
        );
    }
    assert!(
        audio
            .play(
                audio.sound("fine").unwrap(),
                Emit::Ui,
                &PlayParams::default()
            )
            .is_some()
    );
    assert_eq!(audio.stats().rejected, 2);
}

#[test]
fn corrupt_variants_decoded_in_separate_passes_are_both_logged_and_stay_silent() {
    // The browser decodes one clip per pass; here a cue's two corrupt variants arrive in different attach calls.
    let path = deferred_bank(
        br#"{"broken":{"files":["broken.ogg","also_broken.ogg"],"bus":"sfx"},
        "fine":{"files":["fine.ogg"],"bus":"sfx"}}"#,
    );
    let (bank, clips) = Bank::read(
        &path,
        Some::<fn(&Path) -> Result<ClipBytes, Error>>(|_| Ok(Arc::<[u8]>::from(TONE).into())),
        &Buses::default(),
    )
    .unwrap();
    let uses = clips.uses;
    let mut audio = Audio::with_capacity(4);
    audio.wants_output = true;
    audio.ready = true;
    audio.install(bank).unwrap();
    let broken = audio.sound("broken").unwrap();
    let fine = audio.sound("fine").unwrap();
    let mut decoded: Vec<Option<Result<Media, String>>> = clips.jobs.iter().map(|_| None).collect();
    let mut logged = vec![false; clips.jobs.len()];
    let mut errors = 0_u64;

    decoded[uses[0][0]] = Some(Err("first variant".into()));
    assert!(!attach(
        &mut audio.sounds,
        &path,
        broken,
        &uses[0],
        &decoded,
        &mut logged,
        &mut errors
    ));
    assert_eq!(errors, 1);
    assert!(audio.sounds.get("broken").unwrap().media.is_empty());

    decoded[uses[0][1]] = Some(Err("second variant".into()));
    assert!(attach(
        &mut audio.sounds,
        &path,
        broken,
        &uses[0],
        &decoded,
        &mut logged,
        &mut errors
    ));
    assert_eq!(errors, 2);
    assert!(audio.sounds.get("broken").unwrap().media.is_empty());

    decoded[uses[1][0]] = Some(Ok(Media::Samples(Arc::new(
        bank::Decoders::default().decode(TONE.into()).unwrap(),
    ))));
    assert!(attach(
        &mut audio.sounds,
        &path,
        fine,
        &uses[1],
        &decoded,
        &mut logged,
        &mut errors
    ));
    assert!(
        audio
            .play(broken, Emit::Ui, &PlayParams::default())
            .is_none()
    );
    assert!(audio.play(fine, Emit::Ui, &PlayParams::default()).is_some());
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn reloading_a_cue_while_decoding_keeps_ids_and_attaches_the_newest_media() {
    let first = DataPath::from_bytes(
        "audio/first.json",
        br#"{"tone":{"files":["tone.ogg"],"bus":"ui"},"kept":{"files":["tone.ogg"],"bus":"ui"}}"#
            .as_slice(),
        0,
    );
    let second = DataPath::from_bytes(
        "audio/second.json",
        br#"{"tone":{"files":["short.wav"],"bus":"ui"},"added":{"files":["short.wav"],"bus":"ui"}}"#
            .as_slice(),
        0,
    );
    let mut audio = Audio::with_capacity(4);
    audio.wants_output = true;
    audio.ready = true;
    // Hold the first bank's worker before it decodes, so the replacement bank can attach first and the order is
    // not left to the scheduler.
    let (started, old_started) = std::sync::mpsc::channel();
    let (release, old_release) = std::sync::mpsc::channel();
    let (finished, old_finished) = std::sync::mpsc::channel();
    audio.decode_gate = Some(DecodeGate {
        started,
        release: old_release,
        finished,
    });
    audio
        .load_bank_deferred(&first, |_| Ok(TONE.into()))
        .unwrap();
    old_started
        .recv_timeout(HANG_GUARD)
        .expect("old decode thread started");
    let (tone, kept) = (audio.sound("tone").unwrap(), audio.sound("kept").unwrap());
    audio
        .load_bank_deferred(&second, |_| Ok(test_wave(240)))
        .unwrap();
    // Sound ids are final: redefining and adding cues keeps every id the game already holds.
    assert_eq!(audio.sound("tone"), Some(tone));
    assert_eq!(audio.sound("kept"), Some(kept));
    assert_eq!(audio.sound("added").unwrap().0, 2);

    // The second bank owns "tone" and "added"; the first bank still owns "kept". The replacement attaches first.
    wait_for(&mut audio, |audio| {
        ["tone", "added"]
            .iter()
            .all(|name| !audio.sounds.get(*name).unwrap().media.is_empty())
    });
    let newest = eager(&second, |_| Ok(test_wave(240)));
    let oldest = eager(&first, |_| Ok(TONE.into()));
    let newest_media = ["tone", "added"].map(|name| {
        let samples = audio.sounds.get(name).unwrap().media[0].samples().unwrap();
        let expected = newest.sounds.get(name).unwrap().media[0].samples().unwrap();
        assert!(same_samples(samples, expected), "{name}");
        Arc::clone(samples)
    });
    assert!(audio.sounds.get("kept").unwrap().media.is_empty());

    // Releasing the old bank's worker attaches only the cue it still owns.
    let before_old = audio.sample_bytes();
    let _ = release.send(());
    old_finished
        .recv_timeout(HANG_GUARD)
        .expect("old decode thread finished");
    // The finished decode is charged while its result waits for the next frame to attach it.
    let waiting = audio.sample_bytes();
    assert!(waiting > before_old);
    wait_for(&mut audio, Audio::decoded);
    assert_eq!(audio.sample_bytes(), waiting);
    for (name, media) in ["tone", "added"].into_iter().zip(&newest_media) {
        let samples = audio.sounds.get(name).unwrap().media[0].samples().unwrap();
        assert!(Arc::ptr_eq(media, samples), "{name} was replaced");
    }
    let kept_media = audio.sounds.get("kept").unwrap().media[0]
        .samples()
        .unwrap();
    let expected = oldest.sounds.get("kept").unwrap().media[0]
        .samples()
        .unwrap();
    assert!(same_samples(kept_media, expected), "kept");

    assert!(audio.play(tone, Emit::Ui, &PlayParams::default()).is_some());
    assert!(audio.play(kept, Emit::Ui, &PlayParams::default()).is_some());

    // Superseding a waiting worker before it sends drops its result without leaving its bytes counted.
    let stale = DataPath::from_bytes(
        "audio/stale.json",
        br#"{"stale":{"files":["stale.wav"],"bus":"ui"}}"#.as_slice(),
        0,
    );
    let hold = DecodeHold::install(&mut audio);
    audio
        .load_bank_deferred(&stale, |_| Ok(test_wave(480)))
        .unwrap();
    hold.wait_started();
    let before_superseded = audio.sample_bytes();
    audio
        .load_bank_with(&stale, |_| Ok(test_wave(480)))
        .unwrap();
    assert_eq!(audio.sample_bytes(), before_superseded + 480 * 4);
    hold.release();
    hold.wait_finished();
    assert!(audio.decoded());
    assert_eq!(audio.sample_bytes(), before_superseded + 480 * 4);
}

#[test]
fn sample_bytes_counts_clips_until_their_last_voice_drops() {
    let first = DataPath::from_bytes(
        "audio/first.json",
        br#"{"cue":{"files":["first.wav"],"bus":"ui"}}"#.as_slice(),
        0,
    );
    let second = DataPath::from_bytes(
        "audio/second.json",
        br#"{"cue":{"files":["second.wav"],"bus":"ui"}}"#.as_slice(),
        0,
    );
    let mut audio = Audio::with_capacity(1);
    audio.wants_output = true; // Voices keep their clips until the output starts.
    audio
        .load_bank_with(&first, |_| Ok(test_wave(240)))
        .unwrap();
    assert_eq!(audio.sample_bytes(), 240 * 4);
    let old = audio
        .play_loop(SoundId(0), Emit::Ui, &PlayParams::default())
        .unwrap();
    assert!(audio.voice_mix(old).is_some());

    // The cue now owns the new clip while the old voice still owns the first one.
    audio
        .load_bank_with(&second, |_| Ok(test_wave(480)))
        .unwrap();
    assert_eq!(audio.sample_bytes(), (240 + 480) * 4);

    audio.stop(old, 0.0);
    assert!(audio.voice_mix(old).is_none());
    assert_eq!(audio.sample_bytes(), 480 * 4);
}

#[cfg(not(target_arch = "wasm32"))]
fn eager(path: &DataPath, read: fn(&Path) -> Result<Arc<[u8]>, Error>) -> Audio {
    let mut audio = Audio::with_capacity(4);
    audio.load_bank_with(path, read).unwrap();
    audio
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn dropping_audio_while_a_decode_thread_runs_returns() {
    let mut audio = Audio::with_capacity(2);
    audio.wants_output = true;
    // The hold keeps the worker at its start, so the test knows it runs when Audio drops.
    let hold = DecodeHold::install(&mut audio);
    audio
        .load_bank_deferred(
            &deferred_bank(br#"{"tone":{"files":["tone.wav"],"bus":"ui"}}"#),
            |_| Ok(test_wave(240)),
        )
        .unwrap();
    hold.wait_started();
    // Dropping the receiver neither hangs this thread nor makes the worker panic. A Drop that joined the blocked
    // worker would hang the test, so a watchdog releases it after 30 s and fails the test with a message.
    let (cancel, cancelled) = std::sync::mpsc::channel();
    let release_watchdog = hold.release.clone();
    let watchdog = std::thread::spawn(move || {
        if cancelled.recv_timeout(HANG_GUARD).is_err() {
            let _ = release_watchdog.send(());
            true
        } else {
            false
        }
    });
    drop(audio);
    let _ = cancel.send(());
    assert!(
        !watchdog.join().expect("watchdog thread"),
        "dropping Audio did not return while a decode worker was blocked"
    );
    hold.release();
    hold.wait_finished();
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn a_fading_voice_holds_its_slot_until_the_mixer_reports_the_fade_done() {
    use mix_tests::{frame, play, render, rendered};
    let mut audio = rendered(
        2,
        br#"{"half":{"files":["half.wav"],"bus":"ui","loop":true,"limit":2}}"#,
    );
    let first = play(&mut audio, "half", Emit::Ui);
    render(&mut audio);
    audio.stop(first, 0.01);
    assert_eq!(audio.fading.len(), 1);
    let other = play(&mut audio, "half", Emit::Ui);
    assert_ne!(other.slot(), first.slot());
    // 480 frames of fade: three blocks leave it unfinished, the fourth ends it.
    for _ in 0..3 {
        render(&mut audio);
    }
    frame(&mut audio, 0.0);
    assert_eq!(audio.fading.len(), 1);
    render(&mut audio);
    frame(&mut audio, 0.0);
    assert!(audio.fading.is_empty());
    assert_eq!(play(&mut audio, "half", Emit::Ui).slot(), first.slot());

    // Without a mixer report (a device or browser context that is not running) the frame clock releases it.
    audio.stop(other, 0.25);
    frame(&mut audio, 0.74);
    assert_eq!(audio.fading.len(), 1);
    frame(&mut audio, 0.75);
    assert!(audio.fading.is_empty());

    // A cut and a headless mixer have no fade to wait for.
    let mut headless = Audio::with_capacity(1);
    let voice = headless.play(SoundId(0), Emit::Ui, &PlayParams::default());
    headless.stop(voice.unwrap(), 1.0);
    assert!(headless.fading.is_empty());
    assert!(
        headless
            .play(SoundId(0), Emit::Ui, &PlayParams::default())
            .is_some()
    );
}

#[test]
fn updates_and_reuses_64_active_voices_without_allocating() {
    let mut audio = Audio::null(64, 64);
    bank(
        &mut audio,
        br#"{"cue":{"files":["tone.ogg"],"bus":"sfx","loop":true,"limit":64}}"#,
    );
    let id = audio.sound("cue").unwrap();
    let play = |audio: &mut Audio| {
        audio
            .play(id, Emit::World(Vec3::X * 10.0), &PlayParams::default())
            .unwrap()
    };
    let mut last = play(&mut audio);
    for _ in 1..64 {
        play(&mut audio);
    }
    audio.drain_calls().for_each(drop);
    let count = allocations(|| {
        for i in 0..120 {
            audio.stop(last, 0.0);
            last = play(&mut audio);
            tick(&mut audio, i as f64 / 60.0, Vec3::X * (i % 8) as f32);
            audio.drain_calls().for_each(drop);
        }
    });
    assert_eq!(count, 0);
    assert_eq!(audio.active_voices(Bus::Master), 64);
}

pub(crate) fn allocations(run: impl FnOnce()) -> usize {
    COUNT.with(|count| count.set(Some(0)));
    run();
    COUNT.with(|count| count.replace(None).unwrap())
}

thread_local! {
    static COUNT: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// The test executable wraps System without changing allocation behavior.
#[allow(unsafe_code)]
unsafe impl std::alloc::GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get().map(|n| n + 1)));
        unsafe { std::alloc::System.alloc(layout) }
    }

    unsafe fn dealloc(&self, address: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(address, layout) }
    }

    unsafe fn realloc(&self, address: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        let _ = COUNT.try_with(|count| count.set(count.get().map(|n| n + 1)));
        unsafe { std::alloc::System.realloc(address, layout, size) }
    }
}

/// The encoded bytes a music cue streams from.
fn streamed(media: &Media) -> &ClipBytes {
    match media {
        #[cfg(not(target_arch = "wasm32"))]
        Media::Stream { bytes, .. } => bytes,
        #[cfg(target_arch = "wasm32")]
        Media::WebStream(bytes, _) => bytes,
        _ => panic!("music streams from its encoded bytes"),
    }
}

#[test]
fn clips_cut_from_one_shared_buffer_load_without_being_copied() {
    let (first, second) = (pcm_wave(240, 1), pcm_wave(480, 2));
    let split = first.len();
    let shared: Arc<[u8]> = [first.clone(), second.clone()].concat().into();
    let bank = DataPath::from_bytes(
        "bank.json",
        br#"{
            "a":{"files":["a.wav"],"bus":"sfx"},
            "b":{"files":["b.wav"],"bus":"sfx"},
            "theme":{"files":["b.wav"],"bus":"music"}
        }"#
        .as_slice(),
        0,
    );
    let mut ranged = Audio::with_capacity(4);
    ranged.wants_output = true;
    ranged
        .load_bank_shared(&bank, |file| {
            let range = if file.ends_with("a.wav") {
                0..split
            } else {
                split..shared.len()
            };
            Ok(ClipBytes::slice(Arc::clone(&shared), range).unwrap())
        })
        .unwrap();
    // The decoded clips released the buffer; the streamed cue reads from it in place.
    assert_eq!(Arc::strong_count(&shared), 2);
    assert!(streamed(&ranged.sounds["theme"].media[0]).shares(&shared));

    // The same bank from one buffer per clip decodes to the same samples.
    let mut copied = Audio::with_capacity(4);
    copied.wants_output = true;
    copied
        .load_bank_with(&bank, |file| {
            Ok(if file.ends_with("a.wav") {
                first.clone()
            } else {
                second.clone()
            }
            .into())
        })
        .unwrap();
    assert_eq!(ranged.sample_bytes(), copied.sample_bytes());
    assert_ne!(ranged.sample_bytes(), 0);
    for name in ["a", "b"] {
        let clip = |audio: &Audio| audio.sounds[name].media[0].samples().unwrap().clone();
        let (ranged, copied) = (clip(&ranged), clip(&copied));
        assert_eq!(ranged.len(), copied.len());
        assert!((0..ranged.len()).all(|frame| ranged.frame(frame) == copied.frame(frame)));
    }

    assert!(ClipBytes::slice(Arc::clone(&shared), 0..shared.len() + 1).is_none());
    assert!(ClipBytes::slice(Arc::clone(&shared), 9..shared.len()).is_some());
}

#[test]
fn clips_built_into_the_program_are_read_in_place() {
    static VOICE: &[u8] = include_bytes!("../tests/fixtures/tone-stereo.opus");
    let bank = DataPath::from_bytes(
        "bank.json",
        br#"{
            "voice":{"files":["voice.opus"],"bus":"sfx"},
            "theme":{"files":["voice.opus"],"bus":"music"}
        }"#
        .as_slice(),
        0,
    );
    let mut built_in = Audio::with_capacity(4);
    built_in.wants_output = true;
    built_in
        .load_bank_shared(&bank, |_| Ok(VOICE.into()))
        .unwrap();
    let bytes = streamed(&built_in.sounds["theme"].media[0]);
    assert!(std::ptr::eq(bytes.as_ref(), VOICE));

    let mut copied = Audio::with_capacity(4);
    copied.wants_output = true;
    copied.load_bank_with(&bank, |_| Ok(VOICE.into())).unwrap();
    let copy = streamed(&copied.sounds["theme"].media[0]);
    assert_eq!(copy.as_ref(), VOICE);
    assert!(!std::ptr::eq(copy.as_ref(), VOICE));
    let clip = |audio: &Audio| audio.sounds["voice"].media[0].samples().unwrap().clone();
    let (built_in, copied) = (clip(&built_in), clip(&copied));
    assert_ne!(built_in.len(), 0);
    assert_eq!(built_in.len(), copied.len());
    assert!((0..built_in.len()).all(|frame| built_in.frame(frame) == copied.frame(frame)));
}

#[test]
fn bus_registration_rejects_invalid_parents_duplicates_and_overflow() {
    let mut audio = Audio::with_capacity(8);
    let mut other = Audio::with_capacity(8);
    let unknown = other.register_bus(BusSpec::new("other")).unwrap();

    let error = audio
        .register_bus(BusSpec::new("child").parent(unknown))
        .unwrap_err();
    assert!(error.to_string().contains("unknown parent"));
    assert_eq!(audio.bus("child"), None);

    let error = audio.register_bus(BusSpec::new("music")).unwrap_err();
    assert!(error.to_string().contains("duplicate"));
    assert_eq!(audio.bus("music"), Some(Bus::Music.into()));

    for i in 0..MAX_BUSES - Bus::NAMES.len() {
        audio
            .register_bus(BusSpec::new(format!("extra{i}")))
            .unwrap();
    }
    assert!(audio.register_bus(BusSpec::new("overflow")).is_err());
    assert_eq!(audio.bus("overflow"), None);
}

#[test]
fn a_bank_with_an_unknown_bus_leaves_its_declarations_uninstalled() {
    let mut audio = Audio::with_capacity(8);
    let bank = DataPath::from_bytes(
        "bank.json",
        br#"{
            "buses":[{"name":"staged"}],
            "sounds":{"hit":{"files":["hit.wav"],"bus":"missing"}}
        }"#
        .as_slice(),
        0,
    );
    let error = audio.load_bank(&bank).unwrap_err();
    assert!(error.to_string().contains("unknown audio bus \"missing\""));
    assert_eq!(audio.bus("staged"), None);
    assert_eq!(audio.sound("hit"), None);
}

#[test]
fn a_reloaded_bank_reuses_the_buses_it_declared() {
    let mut audio = Audio::with_capacity(8);
    let bank = |parent: &str| {
        DataPath::from_bytes(
            "bank.json",
            format!(r#"{{"buses":[{{"name":"impacts","parent":"{parent}"}}],"sounds":{{}}}}"#)
                .into_bytes(),
            0,
        )
    };
    audio.load_bank(&bank("sfx")).unwrap();
    let impacts = audio.bus("impacts").unwrap();
    audio.load_bank(&bank("sfx")).unwrap();
    assert_eq!(audio.bus("impacts"), Some(impacts));
    let error = audio.load_bank(&bank("music")).unwrap_err();
    assert!(error.to_string().contains("another parent"), "{error}");
}

#[test]
fn score_boundaries_follow_the_current_downbeat() {
    let mut a = Audio::null(4, 16);
    tick(&mut a, 0.25, Vec3::ZERO);
    a.music(Some(SoundId(0)), 0.);
    tick(&mut a, 0.4, Vec3::ZERO);
    assert_eq!(
        a.music_on(Some(SoundId(1)), 1., 120., Boundary::Beat),
        Some(0.75)
    );
    tick(&mut a, 0.749, Vec3::ZERO);
    assert!(a.music_layers()[1].is_none());
    tick(&mut a, 0.75, Vec3::ZERO);
    close(a.music_layers()[1].unwrap().gain, 0.);
    tick(&mut a, 1.25, Vec3::ZERO);
    close(a.music_layers()[0].unwrap().gain, 0.5);
    assert_eq!(a.music_on(None, 0., 120., Boundary::Bar(3)), Some(2.25));
    tick(&mut a, 2.249, Vec3::ZERO);
    assert!(a.music_layers()[1].is_some());
    tick(&mut a, 2.25, Vec3::ZERO);
    assert_eq!(a.music_layers(), [None, None]);
    // Immediate commands still take effect in the calling frame and supersede queued ones.
    a.music(Some(SoundId(2)), 0.);
    a.music_on(None, 0., 60., Boundary::Beat);
    a.music(Some(SoundId(3)), 0.);
    tick(&mut a, 4., Vec3::ZERO);
    assert_eq!(
        a.music_layers().into_iter().flatten().next().unwrap().sound,
        SoundId(3)
    );
}

#[test]
fn intensity_and_voice_duck_are_independent() {
    let mut a = Audio::with_capacity(4);
    bank(&mut a,br#"{"stem":{"files":["pad.wav"],"bus":"music","stream":false,"volume":0.8},"line":{"files":["voice.wav"],"bus":"voice"}}"#);
    let stem = a.music_stem(a.sound("stem").unwrap(), 0.25, 0.75).unwrap();
    close(a.voice_mix(stem).unwrap().gain, 0.);
    a.set_intensity(0.75, 2.);
    a.duck_music(Some(Bus::Voice.into()), 0.25, 0.5, 1.);
    let line = a
        .play_loop(a.sound("line").unwrap(), Emit::Ui, &PlayParams::default())
        .unwrap();
    tick(&mut a, 0.25, Vec3::ZERO);
    close(a.bus_volume(Bus::Music), 0.625);
    tick(&mut a, 1., Vec3::ZERO);
    close(a.voice_mix(stem).unwrap().gain, 0.2);
    close(a.bus_volume(Bus::Music), 0.25);
    a.stop(line, 0.);
    tick(&mut a, 1.5, Vec3::ZERO);
    close(a.bus_volume(Bus::Music), 0.625);
    tick(&mut a, 2., Vec3::ZERO);
    close(a.bus_volume(Bus::Music), 1.);
    close(a.voice_mix(stem).unwrap().gain, 0.8);
}

#[test]
fn bank_reuse_cannot_hide_duplicates_or_invalid_settings() {
    let mut audio = Audio::with_capacity(4);
    let radio = audio
        .register_bus(BusSpec::new("radio").volume(0.8))
        .unwrap();
    for (rows, expected) in [
        (r#"{"name":"new"},{"name":"new"}"#, "duplicate"),
        (r#"{"name":"radio"},{"name":"radio"}"#, "duplicate"),
        (r#"{"name":"radio","volume":2}"#, "invalid volume"),
        (r#"{"name":"music","low_pass_hz":0}"#, "invalid volume"),
        (r#"{"name":"radio","gain":-1}"#, "invalid name or gain"),
    ] {
        let json = format!(r#"{{"buses":[{{"name":"staged"}},{rows}],"sounds":{{}}}}"#);
        let err = audio
            .load_bank(&DataPath::from_bytes("bank.json", json.into_bytes(), 0))
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
        assert!(audio.bus("staged").is_none());
        assert!(audio.bus("new").is_none());
        assert_eq!(audio.bus_volume(radio), 0.8);
    }
}
