//! Named presentation cues shared by game code and animation markers.
use crate::{
    Error,
    anim::Anim,
    audio::{Audio, Emit, PlayParams},
    core::{AnimEvent, MarkerId, RigId, Sockets},
    feel::{Feel, Impact},
    glam::Vec3,
    settings::AccessibilitySettings,
    vfx::{Anchor, SpawnParams, Vfx},
};
use serde::Deserialize;
use std::collections::BTreeMap;

/// An explicit point overrides the rig root. A resolved authored socket takes precedence.
#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct CueAt {
    /// Stable throttle identity. Defaults to the rig, then a shared anonymous identity.
    pub entity: Option<u64>,
    /// Source rig for socket lookup and fallback root position.
    pub rig: Option<RigId>,
    /// Rig receiving any impact triggered by the cue.
    pub target: Option<RigId>,
    /// World position used when no socket position resolves.
    pub point: Option<Vec3>,
    /// Supply a stable occurrence number to vary repeated calls.
    pub seed: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    #[serde(skip)]
    salt: u64,
    #[serde(default)]
    throttle_ms: u32,
    variants: Vec<Variant>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Variant {
    effect: Option<String>,
    soft_effect: Option<String>,
    socket: Option<String>,
    sound: Option<String>,
    #[serde(default = "unity")]
    volume: [f32; 2],
    #[serde(default = "unity")]
    pitch: [f32; 2],
    impact: Option<String>,
    #[serde(default = "one")]
    weight: f32,
}
fn unity() -> [f32; 2] {
    [1.; 2]
}
fn one() -> f32 {
    1.
}

#[derive(Default)]
struct Table {
    rows: BTreeMap<String, usize>,
    entries: Vec<Row>,
}

impl<'de> Deserialize<'de> for Table {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Rows;
        impl<'de> serde::de::Visitor<'de> for Rows {
            type Value = Table;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a map of cue names to variants")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Table, M::Error> {
                let mut table = Table::default();
                while let Some(name) = map.next_key::<String>()? {
                    if table.rows.contains_key(&name) {
                        return Err(serde::de::Error::custom(format!("duplicate cue {name:?}")));
                    }
                    let mut row: Row = map.next_value()?;
                    // FNV-1a keeps choices independent of JSON key order and other rows.
                    row.salt = name.bytes().fold(0xcbf29ce484222325, |h, b| {
                        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
                    });
                    table.rows.insert(name, table.entries.len());
                    table.entries.push(row);
                }
                Ok(table)
            }
        }
        de.deserialize_map(Rows)
    }
}

impl Table {
    fn parse(bytes: &[u8], vfx: &Vfx, audio: &Audio, feel: &Feel) -> Result<Self, Error> {
        let mut de = serde_json::Deserializer::from_slice(bytes);
        let table: Self = serde_path_to_error::deserialize(&mut de)?;
        de.end()?;
        for (name, &id) in &table.rows {
            let row = &table.entries[id];
            if name.trim().is_empty() || row.variants.is_empty() {
                return Err(format!(
                    "{name:?}.variants: expected a named cue with at least one variant"
                )
                .into());
            }
            for (i, v) in row.variants.iter().enumerate() {
                let path = format!("{name}.variants[{i}]");
                if v.effect.is_none() && v.sound.is_none() && v.impact.is_none() {
                    return Err(format!("{path}: expected effect, sound or impact").into());
                }
                for (field, key) in [("effect", &v.effect), ("soft_effect", &v.soft_effect)] {
                    if let Some(key) = key
                        && vfx.recipe(key).is_none()
                    {
                        return Err(format!("{path}.{field}: unknown recipe {key:?}").into());
                    }
                }
                if let Some(key) = &v.sound
                    && audio.sound(key).is_none()
                {
                    return Err(format!("{path}.sound: unknown sound {key:?}").into());
                }
                if let Some(key) = &v.impact
                    && !feel.contains(key)
                {
                    return Err(format!("{path}.impact: unknown preset {key:?}").into());
                }
                if v.socket.as_ref().is_some_and(|s| s.trim().is_empty()) {
                    return Err(format!("{path}.socket: empty name").into());
                }
                if !(v.weight > 0. && v.weight <= 1.) {
                    return Err(format!("{path}.weight: expected (0,1]").into());
                }
                if !(0. <= v.volume[0] && v.volume[0] <= v.volume[1] && v.volume[1] <= 1.) {
                    return Err(format!("{path}.volume: expected ordered range in [0,1]").into());
                }
                if !(0. < v.pitch[0] && v.pitch[0] <= v.pitch[1] && v.pitch[1].is_finite()) {
                    return Err(format!("{path}.pitch: expected positive ordered range").into());
                }
            }
        }
        Ok(table)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Owner {
    Entity(u64),
    Rig(RigId),
    Shared,
}

#[derive(Debug, PartialEq)]
struct Pending {
    row: usize,
    variant: usize,
    params: PlayParams,
    at: CueAt,
}

#[derive(Default)]
struct Listener {
    at: CueAt,
    active: bool,
    crossings: BTreeMap<usize, u64>,
}

/// Per-client dispatch queue. Manual calls and marker events share the evaluated pose.
#[derive(Default)]
pub struct Cues {
    table: Table,
    now: f64,
    deadlines: BTreeMap<(usize, Owner), f64>,
    rigs: BTreeMap<RigId, Listener>,
    markers: BTreeMap<MarkerId, Option<usize>>,
    pending: Vec<Pending>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) watched: Option<std::path::PathBuf>,
}

// SplitMix64, with a separate draw for each authored range and the bank seed.
fn draw(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut x = *state;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

impl Cues {
    pub(crate) fn impacts(&self) -> impl Iterator<Item = &str> {
        self.table
            .entries
            .iter()
            .flat_map(|r| &r.variants)
            .filter_map(|v| v.impact.as_deref())
    }

    pub(crate) fn load(
        &mut self,
        bytes: &[u8],
        vfx: &Vfx,
        audio: &Audio,
        feel: &Feel,
    ) -> Result<(), Error> {
        self.table = Table::parse(bytes, vfx, audio, feel)?;
        self.markers.clear();
        self.deadlines.clear();
        self.pending.clear();
        self.rigs.clear();
        Ok(())
    }
    pub(crate) fn begin(&mut self, now: f64) {
        self.now = now;
        self.deadlines.retain(|_, end| *end > now);
        // Keep counters only across consecutive opt-ins.
        self.rigs
            .retain(|_, listener| std::mem::take(&mut listener.active));
    }

    /// Opt in for this frame. Marker names match table keys exactly.
    pub fn listen(&mut self, rig: RigId, mut at: CueAt) {
        at.rig = Some(rig);
        let listener = self.rigs.entry(rig).or_default();
        if listener.at.entity != at.entity || listener.at.seed != at.seed {
            listener.crossings.clear();
        }
        listener.at = at;
        listener.active = true;
    }

    /// Returns false for unknown names, invalid points, missing spatial inputs for
    /// a silent variant, or throttled requests.
    pub fn fire(&mut self, name: &str, at: CueAt) -> bool {
        let Some(&row) = self.table.rows.get(name) else {
            return false;
        };
        self.enqueue(row, at)
    }
    fn enqueue(&mut self, row: usize, at: CueAt) -> bool {
        if at.point.is_some_and(|p| !p.is_finite()) {
            return false;
        }
        let owner = at
            .entity
            .map(Owner::Entity)
            .or_else(|| at.rig.map(Owner::Rig))
            .unwrap_or(Owner::Shared);
        let entry = &self.table.entries[row];
        let mut state = at.seed ^ entry.salt;
        state = draw(&mut state)
            ^ match owner {
                Owner::Entity(id) => id,
                Owner::Rig(id) => u64::from(id.0),
                Owner::Shared => 0,
            };
        let variant = (draw(&mut state) % entry.variants.len() as u64) as usize;
        let v = &entry.variants[variant];
        if at.rig.is_none() && at.point.is_none() && v.sound.is_none() {
            return false;
        }
        if entry.throttle_ms != 0 {
            if self.deadlines.contains_key(&(row, owner)) {
                return false;
            }
            self.deadlines.insert(
                (row, owner),
                self.now + f64::from(entry.throttle_ms) / 1000.,
            );
        }
        let mut sample =
            |[lo, hi]: [f32; 2]| lo + (hi - lo) * ((draw(&mut state) >> 40) as f32 / 16777216.);
        let params = PlayParams {
            volume: sample(v.volume),
            pitch: sample(v.pitch),
            seed: draw(&mut state) as u32,
        };
        self.pending.push(Pending {
            row,
            variant,
            params,
            at,
        });
        true
    }
    pub(crate) fn markers(&mut self, anim: &Anim) {
        if self.rigs.is_empty() || anim.events().is_empty() {
            return;
        }
        for &event in anim.events() {
            if let AnimEvent::Marker { rig, name, .. } = event
                && let Some(listener) = self.rigs.get_mut(&rig)
                && listener.active
            {
                // Marker IDs are interned as models arrive. Resolve each encountered ID once.
                let row = *self.markers.entry(name).or_insert_with(|| {
                    self.table
                        .rows
                        .iter()
                        .find_map(|(key, &row)| (anim.marker(key) == Some(name)).then_some(row))
                });
                if let Some(row) = row {
                    let mut at = listener.at;
                    let crossing = listener.crossings.entry(row).or_default();
                    at.seed = at.seed.wrapping_add(*crossing);
                    *crossing = crossing.wrapping_add(1);
                    self.enqueue(row, at);
                }
            }
        }
    }

    pub(crate) fn play(
        &mut self,
        anim: &Anim,
        settings: &AccessibilitySettings,
        vfx: &mut Vfx,
        audio: &mut Audio,
        feel: &mut Feel,
    ) {
        let soft = settings.reduce_motion || settings.flash_intensity < 1.;
        for Pending {
            row,
            variant,
            params,
            at,
        } in self.pending.drain(..)
        {
            let v = &self.table.entries[row].variants[variant];
            let socket = at.rig.and_then(|rig| {
                let socket = anim.socket_id(v.socket.as_deref()?)?;
                Some((
                    Anchor::Socket {
                        rig,
                        socket,
                        upright: false,
                    },
                    Vec3::from(anim.socket(rig, socket)?.translation),
                ))
            });
            let point = socket
                .map(|(_, p)| p)
                .or(at.point)
                .or_else(|| Some(anim.root(at.rig?)?.translation.into()));
            if let Some(p) = point {
                let effect = if soft { &v.soft_effect } else { &v.effect };
                if let Some(recipe) = effect.as_ref().and_then(|key| vfx.recipe(key)) {
                    vfx.spawn(
                        recipe,
                        socket.map_or(Anchor::Point(p), |(anchor, _)| anchor),
                        &SpawnParams {
                            source: at.rig,
                            target: at.target,
                            seed: params.seed,
                            ..Default::default()
                        },
                    );
                }
                if let Some(kind) = &v.impact {
                    feel.impact(Impact {
                        kind,
                        weight: v.weight,
                        at: p,
                        source: at.rig,
                        target: at.target,
                    });
                }
            }
            if let Some(sound) = v.sound.as_ref().and_then(|key| audio.sound(key)) {
                audio.play_one_shot(sound, point.map_or(Emit::Ui, Emit::World), &params);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DataPath,
        core::{FrameTime, PaletteArena, Timelines},
    };
    use amper_assets::{AnimSidecar, Bone, Clip, Model, ModelId, Skin, Trs};

    fn resources() -> Result<(Vfx, Audio, Feel), Error> {
        let mut vfx = Vfx::with_capacity(8);
        vfx.load_recipes(&DataPath::from_bytes("glow.json",&br#"{"recipe":"glow","anchor":"event","clock":"world","life":1,"priority":"minor","layers":[{"quad":{"shape":"glow"}}]}"#[..],0))?;
        let mut audio = Audio::with_capacity(8);
        let tone = &include_bytes!("../../amper_audio/tests/fixtures/tone.ogg")[..];
        audio.load_bank_with(
            &DataPath::from_bytes(
                "bank.json",
                &br#"{"ping":{"files":["tone.ogg"],"bus":"sfx","limit":4}}"#[..],
                0,
            ),
            |_| Ok(tone.into()),
        )?;
        let mut feel = Feel::default();
        feel.load(br#"{"tap":{"stop_ms":10,"kick":0.5,"size":1,"volume":1,"effect":"glow","soft_effect":"glow","cue":"ping"}}"#,&vfx,&audio,&Cues::default())?;
        Ok((vfx, audio, feel))
    }

    #[test]
    fn errors_include_variant_and_field() -> Result<(), Error> {
        let (v, a, f) = resources()?;
        assert!(
            Cues::default()
                .load(
                    br#"{"a":{"variants":[]},"a":{"variants":[{"sound":"ping"}]}}"#,
                    &v,
                    &a,
                    &f
                )
                .unwrap_err()
                .to_string()
                .contains("duplicate cue")
        );
        for (input, field) in [
            (r#""sound":"ping","pitch":[1,"x"]"#, "pitch[1]"),
            (r#""sound":"ping","volume":[1,0]"#, "volume"),
            (r#""effect":"unknown""#, "effect"),
            (r#""sound":"missing""#, "sound"),
            (r#""impact":"missing""#, "impact"),
        ] {
            let json = format!(
                r#"{{"step":{{"variants":[{{"sound":"ping"}},{{"soft_effect":"glow",{input}}}]}}}}"#
            );
            let error = Cues::default()
                .load(json.as_bytes(), &v, &a, &f)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(&format!("step.variants[1].{field}")),
                "{error}"
            );
        }
        Ok(())
    }

    #[test]
    fn throttle_is_per_entity_and_reload_is_transactional() -> Result<(), Error> {
        let (v, a, f) = resources()?;
        let mut cues = Cues::default();
        let bytes = br#"{"step":{"throttle_ms":100,"variants":[{"sound":"ping"}]}}"#;
        cues.load(bytes, &v, &a, &f)?;
        let at = CueAt {
            entity: Some(7),
            ..Default::default()
        };
        assert!(cues.fire("step", at));
        assert!(cues.fire(
            "step",
            CueAt {
                entity: Some(8),
                ..at
            }
        ));
        assert!(cues.load(b"{} trailing", &v, &a, &f).is_err());
        assert_eq!(cues.pending.len(), 2);
        cues.begin(0.099);
        assert!(!cues.fire("step", at));
        cues.begin(0.1);
        assert!(cues.fire("step", at));
        cues.load(bytes, &v, &a, &f)?;
        assert!(cues.pending.is_empty());
        assert!(cues.fire("step", at));
        Ok(())
    }

    #[test]
    fn dependent_preset_reload_and_unpositioned_impact() -> Result<(), Error> {
        let (v, a, mut f) = resources()?;
        let mut cues = Cues::default();
        cues.load(br#"{"hit":{"throttle_ms":100,"variants":[{"impact":"tap"}]},"ping":{"throttle_ms":100,"variants":[{"sound":"ping"}]}}"#,&v,&a,&f)?;
        let edit=br#"{"other":{"stop_ms":10,"kick":0.5,"size":1,"volume":1,"effect":"glow","soft_effect":"glow","cue":"ping"}}"#;
        assert!(f.load(edit, &v, &a, &cues).is_err());
        assert!(f.contains("tap"));
        assert!(!cues.fire("hit", CueAt::default()));
        assert!(cues.fire(
            "hit",
            CueAt {
                point: Some(Vec3::ZERO),
                ..Default::default()
            }
        ));
        assert!(cues.fire("ping", CueAt::default()));
        assert!(!cues.fire("ping", CueAt::default()));
        let at = CueAt {
            rig: Some(RigId(0)),
            ..Default::default()
        };
        assert!(cues.fire("ping", at));
        assert!(!cues.fire("ping", at));
        cues.load(b"{}", &v, &a, &f)?;
        f.load(edit, &v, &a, &cues)?;
        Ok(())
    }

    #[test]
    fn seeded_choices_repeat_independently_of_order() -> Result<(), Error> {
        let (v, a, f) = resources()?;
        let mut cues = Cues::default();
        cues.load(br#"{"step":{"variants":[{"sound":"ping","pitch":[0.8,0.9],"volume":[0.2,0.6]},{"sound":"ping"}]}}"#,&v,&a,&f)?;
        let mut fire = |seed| {
            assert!(cues.fire(
                "step",
                CueAt {
                    seed,
                    ..Default::default()
                }
            ));
            cues.pending.pop().unwrap()
        };
        let first: Vec<_> = (0..32).map(&mut fire).collect();
        assert!(first.iter().any(|p| p.variant == 1));
        assert!(first.iter().any(|p| p.variant == 0));
        for p in first.iter().rev() {
            assert_eq!(&fire(p.at.seed), p);
            if p.variant == 0 {
                assert!((0.8..=0.9).contains(&p.params.pitch));
                assert!((0.2..=0.6).contains(&p.params.volume));
            }
        }
        Ok(())
    }

    #[test]
    fn sound_uses_world_position_or_ui() -> Result<(), Error> {
        use std::{cell::RefCell, rc::Rc};
        let (mut v, mut a, mut f) = resources()?;
        let calls = Rc::new(RefCell::new(Vec::new()));
        let out = calls.clone();
        a.observer = crate::core::Observer::new(move |call| {
            if let crate::audio::AudioCall::Play(_, emit, params, _) = call {
                assert_eq!(params.volume, 0.6);
                assert_eq!(params.pitch, 1.25);
                out.borrow_mut().push(emit);
            }
        });
        let mut cues = Cues::default();
        cues.load(
            br#"{"tap":{"variants":[{"sound":"ping","volume":[0.6,0.6],"pitch":[1.25,1.25]}]}}"#,
            &v,
            &a,
            &f,
        )?;
        cues.fire(
            "tap",
            CueAt {
                point: Some(Vec3::X),
                ..Default::default()
            },
        );
        cues.fire("tap", CueAt::default());
        cues.play(
            &Anim::default(),
            &AccessibilitySettings::default(),
            &mut v,
            &mut a,
            &mut f,
        );
        assert_eq!(&*calls.borrow(), &[Emit::World(Vec3::X), Emit::Ui]);
        Ok(())
    }

    #[test]
    fn opted_in_loop_fires_once_per_crossing() -> Result<(), Error> {
        let (mut v, mut a, mut f) = resources()?;
        let mut cues = Cues::default();
        cues.load(
            br#"{"step":{"variants":[{"socket":"socket_tip","effect":"glow","impact":"tap","sound":"ping"}]}}"#,
            &v,
            &a,
            &f,
        )?;
        let bones = vec![Bone {
            name: "root".into(),
            parent: None,
            rest: Trs {
                translation: Vec3::ZERO,
                rotation: glam::Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        }];
        let sidecar = AnimSidecar::from_json(
            br#"{"version":1,"fps":10,"clips":{"walk":{
            "frames":10,"loop":true,"events":[{"name":"step","frame":5}]}}}"#,
        )?;
        let model = Model {
            skin: Some(Skin {
                joints: Skin::inverse_binds_from_bones(&bones),
                bones,
                sockets: vec![amper_assets::Socket {
                    name: "socket_tip".into(),
                    bone: 0,
                }],
            }),
            clips: vec![Clip {
                name: "walk".into(),
                duration: 1.,
                fps: 10,
                sample_count: 11,
                tracks: vec![],
            }],
            sidecar,
            ..Default::default()
        };
        v.observer = crate::core::Observer::new(|call| {
            if let crate::vfx::VfxCall::Spawn(_, anchor, _, _) = call {
                assert!(matches!(anchor, Anchor::Socket { .. }));
            }
        });
        let mut anim = Anim::with_capacity(1);
        anim.register_model(ModelId(0), &model)?;
        let graph = anim.single_clip_graph("walk");
        let rig = anim.add_rig(ModelId(0), graph, &Default::default());
        let mut timelines = Timelines::new(1);
        let mut camera = crate::camera::Camera::default();
        let mut held = 0.;
        let mut palettes = PaletteArena::new(1, 1);
        let mut hits = 0;
        for index in 0..90 {
            let time = FrameTime {
                index,
                now: index as f64 / 30.,
                dt: 1. / 30.,
                real_dt: 1. / 30.,
                fixed: true,
            };
            timelines.begin_at(time.now);
            f.begin(time.now);
            f.play(
                &AccessibilitySettings::default(),
                &mut timelines,
                &mut camera,
                &mut v,
                &mut a,
            );
            if index > 0 {
                held += time.dt - timelines.dt(crate::core::TimelineId::Rig(rig));
            }
            cues.begin(time.now);
            if index < 60 {
                cues.listen(rig, CueAt::default());
            }
            anim.update(time, &timelines, &mut palettes);
            cues.markers(&anim);
            for p in &cues.pending {
                assert_eq!(p.at.seed, hits as u64);
                hits += 1;
            }
            let settings = AccessibilitySettings {
                reduce_motion: hits == 2,
                ..Default::default()
            };
            cues.play(&anim, &settings, &mut v, &mut a, &mut f);
            if hits == 1 && v.active_count() == 1 {
                v.observer = Default::default();
            }
            f.after_pose(&settings, &mut camera, &mut v, &mut a);
            timelines.end_frame();
        }
        assert_eq!(hits, 2);
        assert_eq!(v.active_count(), 3); // Two impact effects, one direct socket effect.
        assert!((held - 0.0125).abs() < 0.00001, "held {held}");
        Ok(())
    }
}
