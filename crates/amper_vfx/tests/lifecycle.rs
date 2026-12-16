use amper_client_core::{
    DataPath, Error, FrameTime, Handle, HitStop, Observer, RigId, SocketId, Sockets, TimelineId,
    Timelines,
};
use amper_vfx::{
    Anchor, HandleStatus, LiveParams, Priority, RecipeId, SpawnParams, Vfx, VfxCall, VfxStats,
};
use glam::{Affine3A, Vec3};
use std::{cell::RefCell, rc::Rc};

struct NoRigs;

impl Sockets for NoRigs {
    fn root(&self, _: RigId) -> Option<Affine3A> {
        None
    }

    fn socket(&self, _: RigId, _: SocketId) -> Option<Affine3A> {
        None
    }
}

#[test]
fn quad_shader_registration_rejects_invalid_wgsl_and_bindings() {
    let mut fx = Vfx::default();
    let valid = "fn shade(v: Fragment) -> vec4<f32> { return atlas_sample(v, v.uv); }";
    for invalid in [
        "fn shade(",
        "fn shade(v: Fragment) -> vec4<f32> { return v.uv; }",
        "@group(2) @binding(0) var<uniform> color: vec4<f32>;
          fn shade(v: Fragment) -> vec4<f32> { return color; }",
    ] {
        let error = fx.register_quad_shader("glow", invalid).unwrap_err();
        assert!(error.to_string().contains("glow"));
    }
    fx.register_quad_shader("glow", valid).unwrap();
}

#[test]
fn unkept_state_releases_during_actor_hit_stop() -> Result<(), Error> {
    let mut fx = Vfx::with_capacity(1);
    let json = br#"{
        "recipe":"channel","anchor":"event","clock":"source","life":0.02,
        "priority":"minor","state_bound":true,"release":0.05,
        "layers":[{"quad":{"shape":"glow"}}]
    }"#;
    fx.load_recipes(&DataPath::from_bytes("channel.json", &json[..], 0))?;
    let id = fx.recipe("channel").expect("channel recipe");
    let at = Anchor::Point(Vec3::ZERO);
    let source = RigId(1);
    let params = SpawnParams {
        source: Some(source),
        ..Default::default()
    };
    let handle = fx.spawn(id, at, &params);
    let mut timelines = Timelines::new(2);
    let frame = FrameTime {
        dt: 0.025,
        real_dt: 0.025,
        ..Default::default()
    };

    for index in 0..7 {
        let frame = FrameTime {
            index,
            now: index as f64 * 0.025,
            ..frame
        };
        timelines.begin(frame);
        if index == 4 {
            assert!(timelines.hold(
                TimelineId::Rig(source),
                HitStop {
                    seconds: 0.08,
                    scale: 0.0
                }
            ));
        }
        if index < 4 {
            fx.keep(handle, at, &LiveParams::default());
        }
        fx.update(frame, &timelines, &NoRigs);
        timelines.end_frame();
        assert_eq!(fx.active_count(), usize::from(index < 6), "frame {index}");
    }
    let next = fx.spawn(id, at, &params);
    assert_ne!(next, handle);
    fx.stop(handle);
    assert_eq!(fx.active_count(), 1);
    Ok(())
}

#[test]
fn full_pool_counts_placeholders_rejections_and_priority_evictions() -> Result<(), Error> {
    let mut fx = Vfx::with_capacity(1);
    let json = br#"{
        "recipe":"critical","anchor":"event","clock":"world","life":1,"priority":"critical",
        "layers":[{"quad":{"shape":"glow"}}]
    }"#;
    fx.load_recipes(&DataPath::from_bytes("critical.json", &json[..], 0))?;
    let critical = fx.recipe("critical").unwrap();
    let missing = RecipeId(u32::MAX);
    let at = Anchor::Point(Vec3::ZERO);
    let params = SpawnParams::default();
    let placeholder = fx.spawn(missing, at, &params);
    assert_ne!(placeholder, Handle::INVALID);
    assert_eq!(fx.spawn(missing, at, &params), Handle::INVALID);
    let replacement = fx.spawn(critical, at, &params);
    assert_ne!(replacement, Handle::INVALID);
    fx.stop(placeholder);
    assert_eq!(fx.active_count(), 1);
    assert_eq!(
        fx.stats(),
        VfxStats {
            dropped_spawns: 1,
            evictions: 1,
            placeholders: 1,
            ..VfxStats::default()
        }
    );
    Ok(())
}

/// Ambient, cast and contact recipes. The cast one is state-bound with a 0.05 s life and
/// release, so left alone it fades out within three 25 ms frames.
fn pressure_recipes(fx: &mut Vfx) -> Result<[RecipeId; 3], Error> {
    let json = br#"[
        {"recipe":"spark","anchor":"event","clock":"world","life":1,"priority":"ambient",
         "layers":[{"quad":{"shape":"glow"}}]},
        {"recipe":"aura","anchor":"event","clock":"world","life":0.05,"priority":"minor",
         "state_bound":true,"release":0.05,"layers":[{"quad":{"shape":"glow"}}]},
        {"recipe":"blast","anchor":"event","clock":"world","life":1,"priority":"major",
         "layers":[{"quad":{"shape":"glow"}}]}
    ]"#;
    fx.load_recipes(&DataPath::from_bytes("pressure.json", &json[..], 0))?;
    Ok(["spark", "aura", "blast"].map(|name| fx.recipe(name).expect("pressure recipe")))
}

/// 25 ms frames on the world timeline.
#[derive(Default)]
struct Frames {
    timelines: Timelines,
    index: u64,
}

impl Frames {
    fn run(&mut self, fx: &mut Vfx, count: u64) {
        for _ in 0..count {
            let frame = FrameTime {
                index: self.index,
                now: self.index as f64 * 0.025,
                dt: 0.025,
                real_dt: 0.025,
                ..Default::default()
            };
            self.timelines.begin(frame);
            fx.update(frame, &self.timelines, &NoRigs);
            self.timelines.end_frame();
            self.index += 1;
        }
    }
}

#[test]
fn a_full_pool_evicts_the_lowest_priority_then_the_oldest_and_keep_reports_it() -> Result<(), Error>
{
    let mut fx = Vfx::with_capacity(3);
    let [spark, aura, blast] = pressure_recipes(&mut fx)?;
    let calls = Rc::new(RefCell::new(Vec::new()));
    let log = Rc::clone(&calls);
    fx.observer = Observer::new(move |call: VfxCall| log.borrow_mut().push(call));
    let at = Anchor::Point(Vec3::ZERO);
    let (spawn, live) = (SpawnParams::default(), LiveParams::default());
    let older = fx.spawn(spark, at, &spawn);
    let held = fx.spawn(aura, at, &spawn);
    let newer = fx.spawn(spark, at, &spawn);
    assert_eq!(fx.keep(held, at, &live), HandleStatus::Live);

    // Each contact spawn evicts the lowest priority below its own, the oldest first.
    let evicted = [older, newer, held];
    for victim in evicted {
        assert_ne!(fx.spawn(blast, at, &spawn), Handle::INVALID);
        assert_eq!(fx.keep(victim, at, &live), HandleStatus::Stale);
    }
    // Nothing below contact is left, so a fourth is refused rather than swapped for an equal.
    assert_eq!(fx.spawn(blast, at, &spawn), Handle::INVALID);

    // Every slot now holds a contact effect, so each evicted handle's slot was reused. The
    // old handles still reach nothing, and keeping them records nothing.
    calls.borrow_mut().clear();
    for victim in evicted {
        assert_eq!(fx.keep(victim, at, &live), HandleStatus::Stale);
    }
    assert_eq!(fx.keep(Handle::INVALID, at, &live), HandleStatus::Unknown);
    assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
    assert_eq!(
        fx.stats(),
        VfxStats {
            dropped_spawns: 1,
            evictions: 3,
            held_evictions: 1,
            ..VfxStats::default()
        }
    );
    Ok(())
}

#[test]
fn a_retained_effect_stays_with_no_calls() -> Result<(), Error> {
    let mut fx = Vfx::with_capacity(2);
    let [spark, aura, _] = pressure_recipes(&mut fx)?;
    let at = Anchor::Point(Vec3::ZERO);
    let mut frames = Frames::default();
    // A state-bound recipe never kept, and a one-shot run well past its life. Each keeps
    // its first instance: none ends, so none is spawned again from age zero.
    fx.spawn_retained(aura, at, &SpawnParams::default(), None);
    let short = SpawnParams {
        life: Some(0.05),
        ..SpawnParams::default()
    };
    fx.spawn_retained(spark, at, &short, None);
    frames.run(&mut fx, 8);
    assert_eq!(fx.active_count(), 2);
    assert_eq!(fx.stats().retained_respawns, 0);
    Ok(())
}

#[test]
fn a_retained_effect_survives_pool_pressure_and_comes_back() -> Result<(), Error> {
    let mut fx = Vfx::with_capacity(2);
    let [_, aura, blast] = pressure_recipes(&mut fx)?;
    let at = Anchor::Point(Vec3::ZERO);
    let (spawn, live) = (SpawnParams::default(), LiveParams::default());
    let mut frames = Frames::default();
    let held = fx.spawn_retained(aura, at, &spawn, None);

    // Two contact effects fill the pool; the second evicts the cast-priority aura.
    let first = fx.spawn(blast, at, &spawn);
    fx.spawn(blast, at, &spawn);
    assert_eq!(fx.stats().held_evictions, 1);
    assert_eq!(fx.update_retained(held, at, &live), HandleStatus::Live);
    frames.run(&mut fx, 2);
    assert_eq!(fx.stats().retained_respawns, 0);

    // The update that sees a free slot spawns the aura into it.
    fx.stop(first);
    frames.run(&mut fx, 1);
    assert_eq!((fx.active_count(), fx.stats().retained_respawns), (2, 1));

    // Released, it fades out over the recipe's 0.05 s and its handle goes stale.
    fx.release_retained(held);
    assert_eq!(fx.update_retained(held, at, &live), HandleStatus::Stale);
    frames.run(&mut fx, 3);
    assert_eq!(fx.active_count(), 1);

    // A priority given to a retained effect is the one eviction respects.
    let mut fx = Vfx::with_capacity(1);
    let [_, aura, blast] = pressure_recipes(&mut fx)?;
    fx.spawn_retained(aura, at, &spawn, Some(Priority::Critical));
    assert_eq!(fx.spawn(blast, at, &spawn), Handle::INVALID);
    assert_eq!(fx.stats().evictions, 0);
    Ok(())
}

#[test]
fn bad_mesh_fields_name_recipe_slot_and_field() {
    for (field, value) in [
        ("blend", r#""multiply""#),
        ("emission_limit", "0"),
        ("emission_limit", "-1"),
        ("emission_limit", "null"),
        ("emission_limit", r#""bright""#),
        ("emission_limit", "1e50"),
        ("emission", "1e50"),
        ("opacity", "1e50"),
        ("falloff", "1e50"),
        ("rim", "1e50"),
        ("color", "[1e50,0,0]"),
    ] {
        let json = format!(
            r#"{{"recipe":"flare","anchor":"event","clock":"world","life":1,"priority":"minor",
            "layers":[{{"mesh":{{"materials":{{"core":{{"{field}":{value}}}}}}}}}]}}"#
        );
        let error = Vfx::default()
            .load_recipes(&DataPath::from_bytes("bad.json", json.into_bytes(), 0))
            .unwrap_err()
            .to_string();
        assert!(
            ["flare", "core", field].iter().all(|s| error.contains(s)),
            "{error}"
        );
    }
}

#[test]
fn vfx_layer_freezes_world_effects_until_resume() -> Result<(), Error> {
    use amper_client_core::PresentationLayer;
    let mut fx = Vfx::with_capacity(1);
    let [spark, ..] = pressure_recipes(&mut fx)?;
    fx.spawn(spark, Anchor::Point(Vec3::ZERO), &SpawnParams::default());
    let mut clocks = Timelines::default();
    for index in 0..=17 {
        let frame = FrameTime {
            index,
            dt: 0.0625,
            real_dt: 0.0625,
            ..Default::default()
        };
        clocks.begin(frame);
        if index == 1 {
            assert!(clocks.hold_layer(
                PresentationLayer::Vfx,
                HitStop {
                    seconds: frame.dt,
                    scale: 0.
                }
            ));
        }
        fx.update(frame, &clocks, &NoRigs);
        clocks.end_frame();
        assert_eq!(fx.active_count(), usize::from(index < 17));
    }
    Ok(())
}

#[test]
fn impact_limits_are_per_recipe_and_leave_legacy_spawns_alone() -> Result<(), Error> {
    let mut fx = Vfx::with_capacity(40);
    let [spark, ..] = pressure_recipes(&mut fx)?;
    fx.load_recipes(&DataPath::from_bytes(
        "impacts.json",
        &include_bytes!("../recipes/impacts.json")[..],
        0,
    ))?;
    for id in [
        spark,
        fx.recipe("scorch").unwrap(),
        fx.recipe("blood").unwrap(),
    ] {
        for _ in 0..14 {
            fx.spawn(id, Anchor::Point(Vec3::ZERO), &SpawnParams::default());
        }
    }
    assert_eq!(fx.stats().evictions, 2);
    assert_eq!(fx.active_count(), 40);
    Ok(())
}
