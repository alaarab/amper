use super::*;

fn advance(a: &mut Audio, t: f64) {
    a.update(
        FrameTime {
            now: t,
            ..Default::default()
        },
        Vec3::ZERO,
        &[],
    );
}
fn setup() -> Audio {
    let mut a = Audio::with_capacity(5);
    for name in ["world", "detail"] {
        a.register_bus(BusSpec::new(name).parent(Bus::Sfx)).unwrap();
    }
    a.load_bank(&DataPath::from_bytes(
        "sounds.json",
        &br#"{
 "a":{"files":["1.wav","2.wav","3.wav"],"bus":"detail","steal":"oldest","no_repeat":true,"limit":2},
 "b":{"files":["1.wav"],"bus":"world"}
 }"#[..],
        0,
    ))
    .unwrap();
    a
}

#[test]
fn quotas_preserve_default_rejection_and_choose_one_victim() {
    let mut a = setup();
    let x = a.sound("a").unwrap();
    let y = a.sound("b").unwrap();
    let loud = PlayParams::default();
    let soft = PlayParams {
        volume: 0.2,
        ..loud
    };
    let first = a.play(x, Emit::Ui, &loud).unwrap();
    let second = a.play(x, Emit::Ui, &soft).unwrap();
    let third = a.play(x, Emit::Ui, &loud).unwrap();
    assert!(a.voice_mix(first).is_none());
    a.set_bus_steal(Bus::Sfx, Some(Steal::Quietest));
    a.set_voice_limit(Bus::Sfx, 2);
    a.play(y, Emit::Ui, &loud).unwrap();
    assert!(a.voice_mix(second).is_none() && a.voice_mix(third).is_some());
    assert!(a.play(y, Emit::Ui, &loud).is_none());
    assert_eq!(a.stats().stolen, 2);
}
#[test]
fn variation_history_commits_only_admitted_plays() {
    let mut a = setup();
    let detail = a.bus("detail").unwrap();
    let x = a.sound("a").unwrap();
    let mut last = None;
    for _ in 0..32 {
        a.play(x, Emit::Ui, &PlayParams::default()).unwrap();
        let next = a.sounds["a"].last_variant;
        assert_ne!(last, next);
        last = next;
    }
    a.set_voice_limit(detail, 0);
    assert!(a.play(x, Emit::Ui, &PlayParams::default()).is_none());
    assert_eq!(last, a.sounds["a"].last_variant);
}
#[test]
fn occlusion_and_interrupted_snapshots() {
    let mut a = setup();
    let detail = a.bus("detail").unwrap();
    let x = a.sound("a").unwrap();
    let h = a
        .play(x, Emit::World(Vec3::X * 21.), &PlayParams::default())
        .unwrap();
    assert_eq!(a.voice_mix(h).unwrap().gain, 0.5);
    a.set_occlusion(Some(Box::new(|_, _| 0.5)));
    a.set_bus_volume(detail, 0.8);
    a.snapshot(
        &[BusMix {
            bus: detail,
            gain: 0.5,
            low_pass_hz: 2000.,
        }],
        2.,
    );
    advance(&mut a, 1.);
    assert_eq!(a.voice_mix(h), None);
    let h = a
        .play(x, Emit::World(Vec3::X * 21.), &PlayParams::default())
        .unwrap();
    assert_eq!(a.voice_mix(h).unwrap().gain, 0.25);
    assert_eq!(a.bus_volume(detail), 0.6);
    assert_eq!(a.low_pass_hz(detail), 13000.);
    a.snapshot(&[], 1.);
    advance(&mut a, 1.5);
    assert_eq!(a.low_pass_hz(detail), 18500.);
    advance(&mut a, 2.);
    assert_eq!(a.bus_volume(detail), 0.8);
}

#[test]
fn sound_policy_wins_when_both_quotas_fill() {
    let mut a = setup();
    let detail = a.bus("detail").unwrap();
    let x = a.sound("a").unwrap();
    a.sounds.get_index_mut(x.0 as usize).unwrap().1.steal = Some(Steal::Quietest);
    a.set_voice_limit(detail, 2);
    a.set_bus_steal(detail, Some(Steal::Oldest));
    let loud = PlayParams::default();
    let old = a.play(x, Emit::Ui, &loud).unwrap();
    let quiet = a
        .play(
            x,
            Emit::Ui,
            &PlayParams {
                volume: 0.1,
                ..loud
            },
        )
        .unwrap();
    a.play(x, Emit::Ui, &loud).unwrap();
    assert!(a.voice_mix(old).is_some());
    assert!(a.voice_mix(quiet).is_none());
    assert_eq!(a.stats().stolen, 1);
}

#[test]
fn registered_slider_and_filter_survive_snapshots() {
    let mut a = Audio::with_capacity(4);
    a.snapshot(&[], 1.);
    let id = a
        .register_bus(BusSpec::new("radio").volume(0.5).low_pass_hz(8000.))
        .unwrap();
    assert_eq!(a.bus_volume(id), 0.5);
    assert_eq!(a.low_pass_hz(id), 8000.);
    a.set_bus_volume(id, 1.);
    a.snapshot(
        &[BusMix {
            bus: id,
            gain: 0.5,
            low_pass_hz: 2000.,
        }],
        0.,
    );
    assert_eq!(a.low_pass_hz(id), 2000.);
    let (row, spec, slider) = a.mixer_buses().last().unwrap();
    assert_eq!((row, spec.name.as_str(), slider), (id, "radio", 1.));
    a.snapshot(&[], 0.);
    assert_eq!(a.low_pass_hz(id), 8000.);
    assert_eq!(a.bus_volume(id), 1.);
}
