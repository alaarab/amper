//! Tests of the mix through the public calls. Most render what [Audio] plays, through the offline backend.
use super::*;

/// 240 frames of 48 kHz mono 8-bit PCM at one level: 192 is 0.5 and 128 is silence.
pub(super) fn level_wave(byte: u8) -> Arc<[u8]> {
    let mut bytes = tests::pcm_wave(240, 1);
    bytes[44..].fill(byte);
    bytes.into()
}

/// An `Audio` with output enabled. `silent.wav` is silence; every other file is a constant 0.5.
pub(super) fn rendered(voices: usize, bank: &[u8]) -> Audio {
    let mut audio = Audio::with_capacity(voices);
    audio.enable_output().unwrap();
    audio
        .load_bank_with(&DataPath::from_bytes("bank.json", bank, 0), |file| {
            let silent = file.ends_with("silent.wav");
            Ok(level_wave(if silent { 128 } else { 192 }))
        })
        .unwrap();
    audio
}

/// The next 128 stereo frames, interleaved.
pub(super) fn render(audio: &mut Audio) -> [f32; 256] {
    audio.output.as_mut().unwrap().render()
}

pub(super) fn play(audio: &mut Audio, name: &str, at: Emit) -> VoiceHandle {
    let sound = audio.sound(name).unwrap();
    audio.play(sound, at, &PlayParams::default()).unwrap()
}

pub(super) fn frame(audio: &mut Audio, now: f64) {
    audio.begin_frame(FrameTime {
        now,
        ..FrameTime::default()
    });
}

fn near(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-4,
        "rendered {actual} where {expected} is expected"
    );
}

#[test]
fn offline_output_is_enabled_before_loading_and_renders_through_the_public_call() {
    let bank = br#"{"beep":{"files":["a.wav"],"bus":"ui"}}"#;
    let mut audio = Audio::with_capacity(2);
    audio.enable_offline_output().unwrap();
    assert!(audio.enable_offline_output().is_err(), "enabled twice");
    audio
        .load_bank_with(&DataPath::from_bytes("bank.json", &bank[..], 0), |_| {
            Ok(level_wave(192))
        })
        .unwrap();
    let mut frames = [[0.0; 2]; 64];
    assert!(audio.render_offline(&mut frames));
    assert!(
        frames.iter().all(|frame| *frame == [0.0; 2]),
        "silent before a cue"
    );
    play(&mut audio, "beep", Emit::Ui);
    assert!(audio.render_offline(&mut frames));
    assert!(frames.iter().all(|frame| frame[0] > 0.1), "{frames:?}");

    // Once a bank is loaded the output can no longer change.
    let mut late = Audio::with_capacity(2);
    late.load_bank_with(&DataPath::from_bytes("bank.json", &bank[..], 0), |_| {
        Ok(level_wave(192))
    })
    .unwrap();
    assert!(late.enable_offline_output().is_err());
    assert!(!late.render_offline(&mut frames));
}

#[test]
fn a_played_cue_reaches_the_rendered_output() {
    let mut audio = rendered(
        2,
        br#"{"half":{"files":["half.wav"],"bus":"ui","loop":true}}"#,
    );
    let voice = play(&mut audio, "half", Emit::Ui);
    for sample in render(&mut audio) {
        near(sample, 0.5);
    }
    audio.stop(voice, 0.0);
    frame(&mut audio, 0.1);
    assert_eq!(audio.active_voices(Bus::Master), 0);
    render(&mut audio);
    assert!(render(&mut audio).iter().all(|sample| *sample == 0.0));
}

const FADES: &[u8] = br#"{
    "half":{"files":["half.wav"],"bus":"ui","loop":true},
    "quarter":{"files":["half.wav"],"bus":"ui","volume":0.5,"loop":true,"limit":4},
    "silent":{"files":["silent.wav"],"bus":"ui","loop":true,"limit":4}
}"#;

#[test]
fn a_fade_out_survives_a_cue_played_in_the_same_frame() {
    let mut audio = rendered(2, FADES);
    let old = play(&mut audio, "half", Emit::Ui);
    near(render(&mut audio)[255], 0.5);
    // What the game does when it swaps one cue for the next: stop with a fade, then play, in one frame.
    audio.stop(old, 0.5);
    assert!(audio.voice_mix(old).is_none());
    assert_eq!(audio.active_voices(Bus::Master), 0);
    play(&mut audio, "silent", Emit::Ui);
    let block = render(&mut audio);
    // 127 frames into a 24,000-frame fade.
    let expected = 0.5 * (1.0 - 127.0 / 24_000.0);
    assert!(
        (block[255] - expected).abs() < 1e-4,
        "after stop(0.5 s) and a play, the fading voice renders {} where {expected} is expected",
        block[255]
    );
    // The fade runs to its end and nothing is left sounding.
    for _ in 0..186 {
        render(&mut audio);
    }
    let tail = render(&mut audio);
    assert!(tail[0] > 0.0 && tail[0] < 0.01 && tail[255] == 0.0);
}

#[test]
fn a_burst_of_fading_stops_never_rejects_a_cue() {
    let mut audio = rendered(2, FADES);
    let first = play(&mut audio, "quarter", Emit::Ui);
    let second = play(&mut audio, "quarter", Emit::Ui);
    near(render(&mut audio)[255], 0.5);
    audio.stop(first, 1.0);
    audio.stop(second, 2.0);
    // Both slots are fading. The new cue takes the slot whose fade ends first; that voice fades out in 5 ms
    // (240 frames) beside it, and the other fade is untouched.
    play(&mut audio, "silent", Emit::Ui);
    let block = render(&mut audio);
    assert!(
        (block[0] - 0.5).abs() < 1e-3,
        "the displaced voice was cut: first frame {} where 0.5 is expected",
        block[0]
    );
    let long_fade = |frames: f32| 0.25 * (1.0 - frames / 96_000.0);
    let expected = 0.25 * (1.0 - 127.0 / 240.0) + long_fade(127.0);
    assert!(
        (block[255] - expected).abs() < 1e-3,
        "127 frames in: {} where {expected} is expected",
        block[255]
    );
    render(&mut audio);
    let block = render(&mut audio);
    assert!(
        (block[255] - long_fade(383.0)).abs() < 1e-3,
        "after 8 ms only the 2 s fade should sound: {} where {} is expected",
        block[255],
        long_fade(383.0)
    );
    // The second new cue takes the last fading slot the same way.
    play(&mut audio, "silent", Emit::Ui);
    assert_eq!(audio.active_voices(Bus::Master), 2);
    assert_eq!(audio.stats().rejected, 0);
    for _ in 0..2 {
        render(&mut audio);
    }
    assert!(render(&mut audio).iter().all(|sample| *sample == 0.0));
}

#[test]
fn a_displaced_fade_on_another_bus_cannot_resume_after_its_deadline() {
    let mut audio = rendered(
        1,
        br#"{
        "hum":{"files":["half.wav"],"bus":"ui","loop":true},
        "next":{"files":["silent.wav"],"bus":"sfx","loop":true}
    }"#,
    );
    let hum = play(&mut audio, "hum", Emit::Ui);
    near(render(&mut audio)[255], 0.5);
    audio.stop(hum, 2.0);
    play(&mut audio, "next", Emit::Ui);
    audio.output_running(false);
    frame(&mut audio, 10.0);
    audio.output_running(true);
    // Only the brief tail covered by the device's quiet start may remain.
    near(render(&mut audio)[0], 0.5);
    near(render(&mut audio)[255], 0.0);
    assert!(render(&mut audio).iter().all(|&sample| sample == 0.0));
}

#[test]
fn fades_and_displaced_voices_do_not_allocate() {
    let mut audio = rendered(4, FADES);
    let quarter = audio.sound("quarter").unwrap();
    let silent = audio.sound("silent").unwrap();
    let params = PlayParams::default();
    for _ in 0..3 {
        audio.play(quarter, Emit::Ui, &params).unwrap();
    }
    let mut last = audio.play(quarter, Emit::Ui, &params).unwrap();
    render(&mut audio);
    let count = tests::allocations(|| {
        for i in 0..240 {
            // Every slot is live or fading, so each play displaces a fading voice; every fourth one steals.
            audio.stop(last, 0.05);
            last = audio.play(quarter, Emit::Ui, &params).unwrap();
            if i % 4 == 0
                && let Some(extra) = audio.play(silent, Emit::Ui, &params)
            {
                audio.stop(extra, 0.01);
                audio.play(quarter, Emit::Ui, &params).unwrap();
            }
            frame(&mut audio, f64::from(i) / 60.0);
            std::hint::black_box(render(&mut audio));
            std::hint::black_box(render(&mut audio));
        }
    });
    assert_eq!(count, 0);
    assert_eq!(audio.active_voices(Bus::Master), 4);
}

pub(super) struct RigAt(pub(super) Vec3);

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
fn a_rig_cue_ducks_music_once_when_output_is_ready() {
    let bank = br#"{
        "sounds":{"hum":{"files":["half.wav"],"bus":"sfx","loop":true}},
        "ducking":[{"when":"class:normal","duck":"music","db":-6,"hold":1}]
    }"#;
    for (ready, place_first) in [(true, false), (false, false), (false, true), (true, true)] {
        let mut audio = rendered(2, bank);
        audio.output_running(ready);
        play(&mut audio, "hum", Emit::Rig(RigId(1)));
        let ducked = 0.5011872;
        near(
            audio.bus_volume(Bus::Music),
            if ready { ducked } else { 1.0 },
        );

        // Either placement or output recovery can be the last step before the cue starts.
        frame(&mut audio, 0.5);
        audio.output_running(!place_first);
        audio.update_spatial(
            FrameTime::default(),
            Vec3::ZERO.into(),
            &RigAt(Vec3::ZERO),
            &[],
        );
        audio.output_running(true);
        near(audio.bus_volume(Bus::Music), ducked);

        // Placement must not extend a duck that already started at play time.
        frame(&mut audio, 1.25);
        near(
            audio.bus_volume(Bus::Music),
            if ready { 1.0 } else { ducked },
        );
        frame(&mut audio, 1.5);
        near(audio.bus_volume(Bus::Music), 1.0);
    }
}

#[test]
fn a_missing_root_expires_hits_but_keeps_loops() {
    let mut audio = rendered(
        2,
        br#"{
        "hit":{"files":["half.wav"],"bus":"sfx"},
        "hum":{"files":["half.wav"],"bus":"voice","loop":true}
    }"#,
    );
    let rig = Emit::Rig(RigId(2));
    play(&mut audio, "hit", rig);
    play(&mut audio, "hum", rig);
    for now in [0.1, 0.2] {
        frame(&mut audio, now);
        audio.update_spatial(
            FrameTime::default(),
            Vec3::ZERO.into(),
            &RigAt(Vec3::ZERO),
            &[],
        );
    }
    assert_eq!(audio.active_voices(Bus::Sfx), 0);
    assert_eq!(audio.active_voices(Bus::Voice), 1);
    assert_eq!(audio.stats(), AudioStats::default());
}

#[test]
fn a_rig_cue_starts_at_its_real_gain_and_pan() {
    // A 5 ms one-shot: all of it is attack.
    let bank = br#"{"hit":{"files":["half.wav"],"bus":"sfx",
        "attenuation":{"near":2,"far":10,"exponent":2}}}"#;
    let listener = Listener {
        position: Vec3::ZERO,
        right: Vec3::Z,
    };
    // Gain 0.25, hard left.
    let position = Vec3::NEG_Z * 6.0;
    let sockets = RigAt(position);

    let mut on_rig = rendered(2, bank);
    play(&mut on_rig, "hit", Emit::Rig(RigId(1)));
    drain_pending_cues(&mut on_rig.voices, |_, _| {
        panic!("started before placement")
    });
    on_rig.update(FrameTime::default(), Vec3::ZERO, &[]);
    assert!(render(&mut on_rig).iter().all(|&sample| sample == 0.0));
    on_rig.update_spatial(FrameTime::default(), listener, &sockets, &[]);
    let rig = render(&mut on_rig);

    let mut in_world = rendered(2, bank);
    in_world.update_spatial(FrameTime::default(), listener, &sockets, &[]);
    play(&mut in_world, "hit", Emit::World(position));
    let world = render(&mut in_world);

    let left = 0.5 * 0.25 * std::f32::consts::SQRT_2;
    near(world[0], left);
    let energy = |block: &[f32; 256]| block.iter().map(|sample| sample.abs()).sum::<f32>();
    assert!(
        (rig[0] - left).abs() < 1e-4 && (rig[254] - left).abs() < 1e-4 && rig[1].abs() < 1e-6,
        "the rig cue's first frame renders {} and its 128th {} where {left} is expected; \
         its first block sums to {} against {} for the same cue at the rig's position",
        rig[0],
        rig[254],
        energy(&rig),
        energy(&world)
    );
    assert_eq!(rig, world);
    // The one-shot ends after its 240 frames, as it would have at play.
    assert!(
        render(&mut on_rig)[224..]
            .iter()
            .all(|sample| *sample == 0.0)
    );
    on_rig.update_spatial(FrameTime::default(), listener, &sockets, &[]);
    assert_eq!(on_rig.active_voices(Bus::Master), 0);
}

#[test]
fn a_clip_with_samples_that_are_not_numbers_does_not_silence_its_bus() {
    // 32-bit float WAV: 256 mono frames of 0.25, some of them NaN or infinite.
    let mut samples = [0.25_f32; 256];
    samples[10] = f32::NAN;
    samples[11] = f32::INFINITY;
    samples[12] = f32::NEG_INFINITY;
    let mut wave = b"RIFF".to_vec();
    wave.extend(1060_u32.to_le_bytes());
    wave.extend(b"WAVEfmt \x10\0\0\0\x03\0\x01\0");
    wave.extend(48_000_u32.to_le_bytes());
    wave.extend(192_000_u32.to_le_bytes());
    wave.extend(b"\x04\0\x20\0data");
    wave.extend(1024_u32.to_le_bytes());
    wave.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));

    let mut audio = Audio::with_capacity(4);
    audio
        .register_bus(BusSpec::new("radio").low_pass_hz(2000.))
        .unwrap();
    audio.enable_output().unwrap();
    let bank = br#"{
        "damaged":{"files":["damaged.wav"],"bus":"radio"},
        "good":{"files":["good.wav"],"bus":"radio","loop":true}
    }"#;
    audio
        .load_bank_with(&DataPath::from_bytes("bank.json", &bank[..], 0), |file| {
            Ok(if file.ends_with("damaged.wav") {
                wave.clone().into()
            } else {
                level_wave(192)
            })
        })
        .unwrap();
    play(&mut audio, "damaged", Emit::Ui);
    for _ in 0..3 {
        assert!(render(&mut audio).iter().all(|sample| sample.is_finite()));
    }
    play(&mut audio, "good", Emit::Ui);
    for _ in 0..3 {
        render(&mut audio);
    }
    assert!(render(&mut audio)[255] > 0.1);
}

#[test]
fn rig_cues_played_while_minimized_do_not_sound_together_afterwards() {
    let mut audio = rendered(
        4,
        br#"{
            "hit":{"files":["half.wav"],"bus":"sfx","limit":4},
            "engine":{"files":["silent.wav"],"bus":"voice","loop":true}
        }"#,
    );
    let rig = Emit::Rig(RigId(1));
    let engine = play(&mut audio, "engine", rig);
    // A minimized window presents, but has no spatial update to start them. Each cue lasts 5 ms.
    for index in 1..=20 {
        frame(&mut audio, f64::from(index) * 0.1);
        play(&mut audio, "hit", rig);
        assert!(audio.active_voices(Bus::Sfx) <= 2, "the cues pile up");
        audio.end_minimized_frame();
        assert_eq!(audio.active_voices(Bus::Sfx), 0);
    }
    // Shown again 50 ms after the last cue.
    frame(&mut audio, 2.05);
    let now = FrameTime {
        index: 1,
        now: 2.05,
        ..FrameTime::default()
    };
    audio.update_spatial(now, Vec3::ZERO.into(), &RigAt(Vec3::ZERO), &[]);
    assert_eq!(audio.active_voices(Bus::Sfx), 0);
    for _ in 0..4 {
        assert!(render(&mut audio).iter().all(|&sample| sample == 0.0));
    }
    frame(&mut audio, 2.2);
    assert_eq!(audio.active_voices(Bus::Sfx), 0);
    // The loop still runs, and a cue of a visible frame starts as usual.
    assert!(audio.voice_mix(engine).is_some());
    play(&mut audio, "hit", rig);
    audio.update_spatial(now, Vec3::ZERO.into(), &RigAt(Vec3::ZERO), &[]);
    assert!(render(&mut audio).iter().any(|&sample| sample != 0.0));
}

#[test]
fn the_last_minimized_frame_discards_even_a_full_burst_of_hits() {
    let mut audio = rendered(
        4,
        br#"{"hit":{"files":["half.wav"],"bus":"sfx","limit":4}}"#,
    );
    let rig = Emit::Rig(RigId(1));
    frame(&mut audio, 1.0);
    for _ in 0..4 {
        play(&mut audio, "hit", rig);
    }
    assert_eq!(audio.active_voices(Bus::Sfx), 4);
    audio.end_minimized_frame();
    frame(&mut audio, 1.05);
    let update = |audio: &mut Audio| {
        audio.update_spatial(
            FrameTime::default(),
            Vec3::ZERO.into(),
            &RigAt(Vec3::ZERO),
            &[],
        );
    };
    update(&mut audio);
    assert!(render(&mut audio).iter().all(|&sample| sample == 0.0));
    // A cue played after a visible frame's update still reaches the next one.
    play(&mut audio, "hit", rig);
    frame(&mut audio, 1.06);
    update(&mut audio);
    assert!(render(&mut audio).iter().any(|&sample| sample != 0.0));
}

fn load(audio: &mut Audio, document: &[u8]) {
    audio
        .load_bank(&DataPath::from_bytes("bank.json", document, 0))
        .unwrap();
}

#[test]
fn loading_a_bank_keeps_ducking_rules_and_ducks_in_progress() {
    const RULES: &str =
        r#"[{"when":"highlight","duck":"music","db":-6,"attack":0.25,"hold":0.25,"release":0.5}]"#;
    let mut audio = Audio::with_capacity(4);
    load(
        &mut audio,
        format!(r#"{{"sounds":{{}},"ducking":{RULES}}}"#).as_bytes(),
    );
    audio.trigger("highlight");
    frame(&mut audio, 0.25);
    let ducked = 0.5011872;
    near(audio.bus_volume(Bus::Music), ducked);

    // A bank without a ducking section, in either document form, leaves the rules and the duck alone.
    load(
        &mut audio,
        br#"{"sounds":{"a":{"files":["tone.ogg"],"bus":"ui"}}}"#,
    );
    near(audio.bus_volume(Bus::Music), ducked);
    load(&mut audio, br#"{"b":{"files":["tone.ogg"],"bus":"ui"}}"#);
    near(audio.bus_volume(Bus::Music), ducked);

    // The game sends the same rules with every bank: the duck in progress continues, here into its release.
    load(
        &mut audio,
        format!(r#"{{"sounds":{{"c":{{"files":["tone.ogg"],"bus":"ui"}}}},"ducking":{RULES}}}"#)
            .as_bytes(),
    );
    near(audio.bus_volume(Bus::Music), ducked);
    frame(&mut audio, 0.75);
    near(audio.bus_volume(Bus::Music), 0.7505936);
    frame(&mut audio, 1.0);
    near(audio.bus_volume(Bus::Music), 1.0);
    audio.trigger("highlight");
    frame(&mut audio, 1.25);
    near(audio.bus_volume(Bus::Music), ducked);

    // A section replaces the rules: an empty one removes them.
    load(&mut audio, br#"{"sounds":{},"ducking":[]}"#);
    near(audio.bus_volume(Bus::Music), 1.0);
    audio.trigger("highlight");
    frame(&mut audio, 1.5);
    near(audio.bus_volume(Bus::Music), 1.0);
}

#[test]
fn a_full_pool_steals_a_silent_voice_before_an_audible_loop() {
    let mut audio = rendered(
        2,
        br#"{
            "loop":{"files":["half.wav"],"bus":"sfx","loop":true,"limit":2,"attenuation":{"near":2,"far":10}},
            "silent":{"files":["silent.wav"],"bus":"ui","loop":true}
        }"#,
    );
    // The audible loop is the older one, so "oldest first" takes it.
    let audible = play(&mut audio, "loop", Emit::World(Vec3::Z));
    let out_of_range = play(&mut audio, "loop", Emit::World(Vec3::Z * 50.0));
    assert_eq!(audio.voice_mix(out_of_range).unwrap().gain, 0.0);
    near(render(&mut audio)[255], 0.5);
    play(&mut audio, "silent", Emit::Ui);
    assert_eq!(audio.stats().stolen, 1);
    let left = render(&mut audio)[255];
    assert!(
        audio.voice_mix(audible).is_some() && audio.voice_mix(out_of_range).is_none(),
        "the audible loop was stolen and renders {left} where 0.5 is expected, \
         while the voice beyond its far distance (gain 0) kept its slot"
    );
    near(left, 0.5);
}

#[test]
fn a_stolen_voice_fades_out_instead_of_stopping_on_one_sample() {
    let mut audio = rendered(
        1,
        br#"{
            "half":{"files":["half.wav"],"bus":"ui","loop":true},
            "silent":{"files":["silent.wav"],"bus":"ui","loop":true}
        }"#,
    );
    let stolen = play(&mut audio, "half", Emit::Ui);
    near(render(&mut audio)[255], 0.5);
    play(&mut audio, "silent", Emit::Ui);
    assert!(audio.voice_mix(stolen).is_none());
    assert_eq!(audio.active_voices(Bus::Master), 1);
    // 5 ms is 240 frames: a straight line from 0.5 to silence.
    let block = render(&mut audio);
    let expected = 0.5 * (1.0 - 127.0 / 240.0);
    assert!(
        (block[0] - 0.5).abs() < 1e-4 && (block[255] - expected).abs() < 1e-4,
        "the stolen voice renders {} then {} where 0.5 then {expected} is expected",
        block[0],
        block[255]
    );
    let block = render(&mut audio);
    assert!(block[0] > 0.0 && block[255] == 0.0);
}

#[test]
fn stopping_music_during_suspension_keeps_it_silent_on_resume() {
    for crossfade in [false, true] {
        let mut audio = rendered(
            2,
            br#"{
                "theme":{"files":["theme.wav"],"bus":"music","stream":false},
                "next":{"files":["next.wav"],"bus":"music","stream":false}
            }"#,
        );
        audio.music(audio.sound("theme"), 0.);
        assert!(render(&mut audio).iter().any(|&sample| sample != 0.));
        if crossfade {
            audio.music(audio.sound("next"), 1.);
            assert!(audio.music_layers().iter().all(Option::is_some));
        }
        audio.output_running(false);
        audio.music(None, 0.);
        audio.output_running(true);
        assert_eq!(audio.music_layers(), [None, None]);
        assert!(render(&mut audio).iter().all(|&sample| sample == 0.));
    }
}

#[test]
fn a_context_that_stops_after_unlock_drops_one_shots_and_keeps_loops() {
    let bank = br#"{
        "shot":{"files":["shot.wav"],"bus":"ui","limit":4},
        "hum":{"files":["hum.wav"],"bus":"voice","loop":true,"limit":4},
        "theme":{"files":["theme.wav"],"bus":"music"}
    }"#;
    // What the three one-shots sound like when nothing interrupts them.
    let mut uninterrupted = rendered(4, bank);
    for _ in 0..3 {
        play(&mut uninterrupted, "shot", Emit::Ui);
    }
    assert!(
        render(&mut uninterrupted)
            .iter()
            .any(|&sample| sample != 0.0)
    );

    let mut audio = rendered(4, bank);
    let shot = audio.sound("shot").unwrap();
    for _ in 0..3 {
        play(&mut audio, "shot", Emit::Ui);
    }
    // The browser suspends the context before the mixer has rendered them.
    audio.output_running(false);
    assert_eq!(audio.active_voices(Bus::Master), 0);
    assert_eq!(audio.stats().dropped_while_suspended, 3);
    // A minute of gameplay cues while suspended fills nothing.
    for second in 0..60 {
        frame(&mut audio, f64::from(second));
        assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_none());
    }
    assert_eq!(audio.active_voices(Bus::Master), 0);
    assert_eq!(audio.stats().dropped_while_suspended, 63);
    assert_eq!(audio.stats().expired_before_unlock, 0);
    // Loops and music asked for meanwhile are held, not played and not lost.
    let hum = audio.sound("hum").unwrap();
    let held = audio.play(hum, Emit::Ui, &PlayParams::default()).unwrap();
    audio.music(audio.sound("theme"), 0.0);
    assert_eq!(audio.music_layers(), [None, None]);
    assert!(render(&mut audio).iter().all(|&sample| sample == 0.0));

    // Running again: no burst of the stale one-shots, only the held loop and the music.
    audio.stop(held, 0.0);
    audio.output_running(true);
    assert!(audio.music_layers()[0].is_some());
    audio.music(None, 0.0);
    frame(&mut audio, 61.0);
    render(&mut audio);
    assert!(render(&mut audio).iter().all(|&sample| sample == 0.0));
    assert!(audio.play(shot, Emit::Ui, &PlayParams::default()).is_some());
    assert!(render(&mut audio).iter().any(|&sample| sample != 0.0));

    // A loop already sounding carries on across a stop, and a held one starts with it.
    let mut audio = rendered(4, bank);
    play(&mut audio, "hum", Emit::Ui);
    assert!(render(&mut audio).iter().any(|&sample| sample != 0.0));
    audio.output_running(false);
    let hum = audio.sound("hum").unwrap();
    audio.play(hum, Emit::Ui, &PlayParams::default()).unwrap();
    assert_eq!(audio.active_voices(Bus::Voice), 2);
    assert_eq!(audio.stats().dropped_while_suspended, 0);
    audio.output_running(true);
    assert_eq!(audio.active_voices(Bus::Voice), 2);
    assert!(render(&mut audio).iter().any(|&sample| sample != 0.0));
}

#[test]
fn registered_bus_renders_with_nested_sliders_base_gain_and_parent_ducking() {
    let mut audio = Audio::with_capacity(8);
    let effects = audio
        .register_bus(BusSpec::new("effects").parent(Bus::Sfx))
        .unwrap();
    audio.set_bus_volume(Bus::Sfx, 0.5);
    audio.set_bus_volume(effects, 0.5);
    audio.enable_output().unwrap();

    let bank = DataPath::from_bytes(
        "bank.json",
        br#"{
            "buses":[{"name":"impacts","parent":"effects","gain":0.5}],
            "sounds":{"hit":{"files":["hit.wav"],"bus":"impacts","loop":true}},
            "ducking":[{"when":"dialogue","duck":"effects","db":-6,"hold":1}]
        }"#
        .as_slice(),
        0,
    );
    audio
        .load_bank_with(&bank, |_| Ok(level_wave(192)))
        .unwrap();
    let impacts = audio.bus("impacts").unwrap();
    assert_eq!(audio.bus("effects"), Some(effects));
    assert_eq!(audio.bus_volume(impacts), 0.5);
    play(&mut audio, "hit", Emit::Ui);
    assert_eq!(audio.active_voices(impacts), 1);
    assert_eq!(audio.active_voices(effects), 1);
    assert_eq!(audio.active_voices(Bus::Sfx), 1);
    near(render(&mut audio)[255], 0.0625);

    audio.trigger("dialogue");
    for _ in 0..2 {
        render(&mut audio);
    }
    near(render(&mut audio)[255], 0.0625 * 10.0_f32.powf(-6.0 / 20.0));

    audio.set_muted(true);
    for _ in 0..2 {
        render(&mut audio);
    }
    near(render(&mut audio)[255], 0.0);
}

#[test]
fn registered_bus_quota_steals_the_seventh_descendant_voice() {
    let mut audio = Audio::with_capacity(8);
    let detail = audio
        .register_bus(BusSpec::new("detail").parent(Bus::Sfx))
        .unwrap();
    let weapons = audio
        .register_bus(BusSpec::new("weapons").parent(Bus::Sfx).voice_limit(6))
        .unwrap();
    audio
        .register_bus(BusSpec::new("melee").parent(weapons))
        .unwrap();
    audio
        .load_bank(&DataPath::from_bytes(
            "bank.json",
            br#"{
                "hit":{"files":["hit.wav"],"bus":"melee","limit":7},
                "old":{"files":["old.wav"],"bus":"detail"}
            }"#
            .as_slice(),
            0,
        ))
        .unwrap();

    let old = play(&mut audio, "old", Emit::Ui);
    let first = play(&mut audio, "hit", Emit::Ui);
    for _ in 0..6 {
        play(&mut audio, "hit", Emit::Ui);
    }
    assert!(audio.voice_mix(first).is_none());
    assert!(audio.voice_mix(old).is_some());
    assert_eq!(audio.stats().stolen, 1);
    assert_eq!(audio.active_voices(weapons), 6);
    assert_eq!(audio.active_voices(detail), 1);
    assert_eq!(audio.active_voices(Bus::Sfx), 7);
}

#[test]
fn configured_filter_softens_startup_and_live_bus_audio_after_interrupted_fades() {
    for live in [false, true] {
        let mut audio = Audio::with_capacity(2);
        if live {
            audio.enable_output().unwrap();
        }
        let id = audio
            .register_bus(BusSpec::new("radio").low_pass_hz(20.))
            .unwrap();
        if !live {
            audio.enable_output().unwrap();
        }
        let bank = DataPath::from_bytes(
            "bank.json",
            br#"{"tone":{"files":["tone.wav"],"bus":"radio","loop":true}}"#.as_slice(),
            0,
        );
        audio
            .load_bank_with(&bank, |_| Ok(level_wave(192)))
            .unwrap();
        let voice = play(&mut audio, "tone", Emit::Ui);
        let attack = render(&mut audio)[255];
        assert!(attack > 0.0 && attack < 0.2, "{attack}");
        audio.snapshot(
            &[BusMix {
                bus: id,
                gain: 1.,
                low_pass_hz: 24000.,
            }],
            1.,
        );
        frame(&mut audio, 0.5);
        assert_eq!(audio.low_pass_hz(id), 12010.);
        near(render(&mut audio)[255], 0.5);
        audio.snapshot(&[], 1.);
        frame(&mut audio, 1.);
        assert_eq!(audio.low_pass_hz(id), 6015.);
        frame(&mut audio, 1.5);
        assert_eq!(audio.low_pass_hz(id), 20.);
        audio.stop(voice, 0.);
        let tail = render(&mut audio)[255];
        assert!(tail > 0.2 && tail < 0.5, "{tail}");
    }
}

#[test]
fn crossed_window_multiplies_partial_dissolves_at_sample_time() {
    let mut audio = rendered(2, br#"{"half":{"files":["half.wav"],"bus":"ui"}}"#);
    let window = CueWindow {
        duration: 96. / 48000.,
        fade_in: 384. / 48000.,
        fades: vec![CueFade {
            start: -48. / 48000.,
            duration: 192. / 48000.,
            incoming: false,
        }],
        ..Default::default()
    };
    audio
        .play_window(audio.sound("half").unwrap(), window, 1.)
        .unwrap();
    for (i, pair) in render(&mut audio).as_chunks::<2>().0.iter().enumerate() {
        let t = i as f32;
        near(
            pair[0],
            if i < 96 {
                0.5 * t / 384. * (144. - t) / 192.
            } else {
                0.
            },
        );
    }
}

#[test]
fn a_window_to_the_end_of_the_sample_keeps_its_fades() {
    let mut audio = rendered(2, br#"{"half":{"files":["half.wav"],"bus":"ui"}}"#);
    let sound = audio.sound("half").unwrap();
    let window = CueWindow {
        fade_in: 64. / 48000.,
        fade_out: 96. / 48000.,
        fades: vec![CueFade {
            start: 0.,
            duration: 480. / 48000.,
            incoming: false,
        }],
        ..Default::default()
    };
    audio.play_window(sound, window, 1.).unwrap();
    let blocks = [render(&mut audio), render(&mut audio)];
    for (i, pair) in blocks.as_flattened().as_chunks::<2>().0.iter().enumerate() {
        // The sample is 240 frames long.
        let t = i as f32;
        let edges = (t / 64.).min(1.) * ((240. - t) / 96.).clamp(0., 1.);
        near(pair[0], 0.5 * edges * (480. - t) / 480.);
    }
}

#[test]
fn an_immediate_stop_silences_both_tracks_of_a_crossfade() {
    let bank = br#"{
        "a":{"files":["a.wav"],"bus":"music","stream":false},
        "b":{"files":["b.wav"],"bus":"music","stream":false}
    }"#;
    // The second stop comes while the first one still fades.
    for stop in [None, Some(2.0)] {
        let mut audio = rendered(1, bank);
        audio.music(audio.sound("a"), 0.0);
        frame(&mut audio, 1.0);
        render(&mut audio);
        audio.music(audio.sound("b"), 2.0);
        frame(&mut audio, 2.0);
        render(&mut audio);
        if let Some(fade) = stop {
            audio.music(None, fade);
        }
        assert!(render(&mut audio)[255] > 0.1);
        audio.music(None, 0.0);
        assert!(audio.music_layers().iter().all(Option::is_none));
        assert_eq!(render(&mut audio), [0.0; 256], "after a stop with {stop:?}");
        audio.music(audio.sound("a"), 0.0);
        assert!(render(&mut audio)[255] > 0.1);
    }
}
