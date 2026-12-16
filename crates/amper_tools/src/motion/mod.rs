#![allow(clippy::disallowed_methods)]

mod course;
mod measure;
mod stand_in;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Instant,
};

use amper_anim::{
    Anim, Foot, GraphId, LayerId, ParamId, Play, RigConfig, RigId,
    trace::{BONES_HEADER, DrawnRoot},
};
use amper_assets::{Model, ModelId, read_model};
use amper_client_core::{
    DataPath, Error, FrameTime, HitStop, PaletteArena, TimelineId, Timelines,
    glam::{Affine3A, Mat4, Quat},
};
use amper_tools::netsim::allocations::CountingAllocator;

use self::{
    course::{LOOP_SECONDS, Move, script},
    measure::{Gates, Measures},
};

const GATES: &str = include_str!("../../../../tests/motion/gates.json");

pub(super) fn run(args: &[String]) -> Result<(), Error> {
    let mut gate = false;
    let mut assets = None;
    let mut out = None;
    let mut placement = None;
    let mut graph = None;
    let mut upper_clip = None;
    let mut cycle_clip = None;
    let mut benchmark = None;
    let mut gates = None;
    let mut allow_missing = false;
    let mut foot_placement = true;
    let mut stand_in = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--gate" => gate = true,
            "--allow-missing" => allow_missing = !amper_tools::in_ci(),
            "--graph" => {
                graph = Some(PathBuf::from(
                    args.next().ok_or("missing course graph path")?,
                ))
            }
            "--gates" => gates = Some(PathBuf::from(args.next().ok_or("missing gates path")?)),
            "--upper-clip" => upper_clip = Some(args.next().ok_or("missing upper clip")?.as_str()),
            "--cycle-clip" => cycle_clip = Some(args.next().ok_or("missing cycle clip")?.as_str()),
            "--benchmark-unit" => {
                benchmark = Some(args.next().ok_or("missing benchmark unit")?.as_str())
            }
            "--assets" => assets = Some(PathBuf::from(args.next().ok_or("missing assets path")?)),
            "--no-foot-placement" => foot_placement = false,
            "--stand-in" => stand_in = true,
            "--procedural-motion" => {
                placement = Some(PathBuf::from(
                    args.next().ok_or("missing procedural motion path")?,
                ));
            }
            "--out" => out = Some(PathBuf::from(args.next().ok_or("missing trace path")?)),
            "--help" => {
                println!(
                    "amper motion --assets UNITS_DIR --graph FILE --upper-clip NAME [--gate] [--gates FILE] [--cycle-clip NAME] [--allow-missing] [--benchmark-unit NAME] [--procedural-motion FILE] [--no-foot-placement] [--out TRACE_DIR]\n       amper motion --gate --stand-in [--out TRACE_DIR]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown motion argument {arg}").into()),
        }
    }
    if stand_in {
        // The engine's own gate needs no game export: a unit built in code, the checked-in course graph and
        // the stand-in thresholds. A game roster or export cannot be mixed in by accident.
        if assets.is_some() || graph.is_some() || gates.is_some() || placement.is_some() {
            return Err(
                "--stand-in takes no --assets, --graph, --gates or --procedural-motion".into(),
            );
        }
        let gates: Gates = serde_json::from_str(stand_in::GATES)?;
        if let Some(path) = &out {
            fs::create_dir_all(path)?;
        }
        let options = Options {
            graph: DataPath::from_bytes("stand-in.json", stand_in::GRAPH, 0),
            upper_clip: stand_in::UPPER_CLIP,
            cycle_clip: None,
            placement: None,
            foot_placement,
        };
        let mut failures = Vec::new();
        check_unit(
            &stand_in::model(),
            stand_in::UNIT,
            out.as_deref(),
            &gates,
            &options,
            true,
            &mut failures,
        )?;
        return finish(gate, failures);
    }
    let gates = gates.or_else(|| std::env::var_os("AMPER_MOTION_GATES").map(PathBuf::from));
    let gate_text = gates.as_ref().map(fs::read_to_string).transpose()?;
    let gates: Gates = serde_json::from_str(gate_text.as_deref().unwrap_or(GATES))?;
    if gate && gates.required_units.is_empty() {
        return Err("motion gate requires a configured required_units roster".into());
    }
    let assets = assets.or_else(|| std::env::var_os("AMPER_MOTION_ASSETS").map(PathBuf::from));
    let units = units(assets.as_deref(), &gates, gate, allow_missing)?;
    if units.is_empty() {
        return Ok(());
    }
    let assets = assets
        .as_deref()
        .ok_or("set --assets or AMPER_MOTION_ASSETS")?;
    let graph = graph
        .or_else(|| std::env::var_os("AMPER_MOTION_GRAPH").map(PathBuf::from))
        .ok_or("motion requires --graph or AMPER_MOTION_GRAPH")?;
    let upper_clip_env = std::env::var("AMPER_MOTION_UPPER_CLIP").ok();
    let upper_clip = upper_clip
        .or(upper_clip_env.as_deref())
        .ok_or("motion requires --upper-clip or AMPER_MOTION_UPPER_CLIP (supports {unit})")?;
    let placement =
        placement.or_else(|| std::env::var_os("AMPER_MOTION_PRESETS").map(PathBuf::from));
    let cycle_clip_env = std::env::var("AMPER_MOTION_CYCLE_CLIP").ok();
    if let Some(path) = &out {
        fs::create_dir_all(path)?;
    }
    let options = Options {
        graph: DataPath::from_bytes(&graph, fs::read(&graph)?, 0),
        upper_clip,
        cycle_clip: cycle_clip.or(cycle_clip_env.as_deref()),
        placement: placement.as_deref(),
        foot_placement,
    };
    let mut failures = Vec::new();
    let benchmark_env = std::env::var("AMPER_MOTION_BENCHMARK_UNIT").ok();
    let benchmark = benchmark.or(benchmark_env.as_deref()).unwrap_or(&units[0]);
    if !units.iter().any(|name| name == benchmark) {
        return Err(format!("missing benchmark unit {benchmark}").into());
    }
    for name in &units {
        let asset = load(assets, name)?;
        check_unit(
            &asset,
            name,
            out.as_deref(),
            &gates,
            &options,
            name == benchmark,
            &mut failures,
        )?;
    }
    finish(gate, failures)
}

fn finish(gate: bool, failures: Vec<String>) -> Result<(), Error> {
    if gate && !failures.is_empty() {
        return Err(failures.join("\n").into());
    }
    for failure in failures {
        eprintln!("{failure}");
    }
    Ok(())
}

fn units(
    path: Option<&Path>,
    gates: &Gates,
    gate: bool,
    allow_missing: bool,
) -> Result<Vec<String>, Error> {
    let mut units = Vec::new();
    if let Some(path) = path {
        match fs::read_dir(path) {
            Ok(entries) => {
                for entry in entries {
                    let file = entry?.path();
                    if let Some(name) = file.file_name().and_then(|name| name.to_str()) {
                        if file.is_dir() && file.join(format!("{name}.glb")).is_file() {
                            units.push(name.to_owned());
                        } else if file.is_file()
                            && let Some(name) = name.strip_suffix(".glb")
                        {
                            units.push(name.to_owned());
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    units.sort_unstable();
    units.dedup();
    if gate {
        check_measured_units(&units, gates, allow_missing)?;
    }
    if units.is_empty() && !allow_missing {
        return Err("no motion assets found; set --assets or AMPER_MOTION_ASSETS".into());
    }
    Ok(units)
}

/// Checks the configured unit roster against the assets found on disk. A gate
/// run must measure at least one configured unit; a partial roster is allowed
/// only with `--allow-missing`.
fn check_measured_units(units: &[String], gates: &Gates, allow_missing: bool) -> Result<(), Error> {
    let missing: Vec<_> = gates
        .required_units
        .iter()
        .filter(|name| !units.contains(name))
        .cloned()
        .collect();
    if !missing.is_empty() {
        let message = format!("missing motion assets for {}", missing.join(", "));
        if !allow_missing {
            return Err(message.into());
        }
        eprintln!("{message}");
    }
    if !units.iter().any(|name| gates.required_units.contains(name)) {
        return Err(format!(
            "motion gate measured no configured unit; expected one of {}",
            gates.required_units.join(", ")
        )
        .into());
    }
    Ok(())
}

struct Options<'a> {
    graph: DataPath,
    upper_clip: &'a str,
    cycle_clip: Option<&'a str>,
    placement: Option<&'a Path>,
    foot_placement: bool,
}

fn run_speed(asset: &Model, unit: &str, clip: Option<&str>) -> Result<f32, Error> {
    let named = clip.map(|name| name.replace("{unit}", unit));
    let mut cycles = asset
        .sidecar
        .clips
        .iter()
        .filter(|(name, markers)| markers.looped && named.as_ref().is_none_or(|clip| *name == clip))
        .filter_map(|(_, markers)| markers.cycle_speed.filter(|speed| *speed > 0.0));
    let speed = cycles
        .next()
        .ok_or_else(|| format!("{unit}: missing positive sidecar cycle speed"))?;
    if cycles.next().is_some() {
        return Err(
            format!("{unit}: multiple cycle speeds; select the run with --cycle-clip").into(),
        );
    }
    Ok(speed)
}

fn load(path: &Path, name: &str) -> Result<Model, Error> {
    let nested = path.join(name).join(format!("{name}.glb"));
    if nested.is_file() {
        return read_model(&DataPath::new(nested), None);
    }
    let file = path.join(format!("{name}.glb"));
    let report = path.join(format!("{name}.export-report.json"));
    let sidecar = (!file.with_extension("anim.json").is_file() && report.is_file())
        .then(|| DataPath::new(report));
    read_model(&DataPath::new(file), sidecar.as_ref())
}

struct Controls {
    speed: ParamId,
    acceleration: ParamId,
    angle: ParamId,
    turn: ParamId,
    dash: ParamId,
    stop: ParamId,
    slide_lead: ParamId,
    upper: LayerId,
}

impl Controls {
    fn new(anim: &Anim, graph: GraphId) -> Result<Self, Error> {
        let param = |name| anim.param(graph, name);
        Ok(Self {
            speed: param("speed"),
            acceleration: param("accel"),
            angle: param("move_angle"),
            turn: param("turn_angle"),
            dash: param("dashing"),
            stop: param("stopping"),
            slide_lead: param("slide_lead"),
            upper: anim
                .layer(graph, "upper")
                .ok_or("course graph has no upper layer")?,
        })
    }

    fn drive(
        &self,
        anim: &mut Anim,
        rig: RigId,
        cue: &course::Script,
        flip: f32,
        entering_dash: bool,
    ) {
        let mut rig = anim.rig(rig);
        let speed = cue.velocity.length();
        let heading = if speed > 0.0 {
            let direction = cue.velocity.x.atan2(cue.velocity.z);
            (direction - cue.aim).to_degrees().rem_euclid(360.0)
        } else {
            0.0
        };
        let angle = if heading > 180.0 {
            heading - 360.0
        } else {
            heading
        };
        rig.set_root(Affine3A::from_rotation_translation(
            Quat::from_rotation_y(cue.aim + flip),
            cue.position,
        ));
        rig.set_param(self.speed, speed);
        rig.set_param(self.acceleration, cue.acceleration);
        rig.set_param(self.angle, angle);
        rig.set_param(self.turn, cue.turn.to_degrees());
        if entering_dash {
            let lead = if rig.planted_foot() == Some(1) {
                Foot::Right
            } else {
                Foot::Left
            };
            rig.set_foot_param(self.slide_lead, lead);
        }
        rig.set_param(self.dash, u8::from(cue.kind == Move::Dash).into());
        rig.set_param(self.stop, u8::from(cue.kind == Move::Stop).into());
    }
}

#[derive(Clone, Copy)]
struct Profile {
    hz: u32,
    jitter: bool,
}

impl Profile {
    fn dt(self, frame: u64, time: f64, stalled: &mut bool) -> f64 {
        if self.jitter && !*stalled && time > 3.0 {
            *stalled = true;
            return 0.050;
        }
        let scale = if self.jitter {
            [0.8, 1.07, 1.2, 0.92, 1.01][frame as usize % 5]
        } else {
            1.0
        };
        scale / f64::from(self.hz)
    }
}

struct CourseRun {
    measures: Measures,
    bones: Vec<u8>,
    roots: Vec<u8>,
    rig_update_ms: Vec<f64>,
    allocations: u64,
}

fn course(
    asset: &Model,
    name: &str,
    profile: Profile,
    rigs: usize,
    trace: bool,
    options: &Options<'_>,
) -> Result<CourseRun, Error> {
    let mut anim = Anim::with_capacity(rigs);
    let model = ModelId(0);
    if let Some(path) = options.placement {
        anim.load_foot_placement_presets(&DataPath::new(path))?;
    }
    anim.register_model(model, asset)?;
    let mut vars = amper_anim::GraphVars::new();
    vars.insert("unit".into(), name.into());
    let graph = anim.load_graph(&options.graph, &vars)?;
    anim.validate_graph(model, graph)?;
    let config = RigConfig {
        foot_placement: options.placement.map(|_| name.to_string()),
        ..RigConfig::default()
    };
    let ids: Vec<_> = (0..rigs)
        .map(|_| anim.add_rig(model, graph, &config))
        .collect();
    if let Some(error) = anim.binding_error(model, graph) {
        return Err(error.to_string().into());
    }
    for &id in &ids {
        anim.rig(id)
            .set_foot_placement_enabled(options.foot_placement);
    }
    let controls = Controls::new(&anim, graph)?;
    let mut palette = PaletteArena::new(rigs, 255);
    let mut timelines = Timelines::new(rigs);
    let run_speed = run_speed(asset, name, options.cycle_clip)?;
    let mut measures = Measures::new(run_speed);
    let mut bones = Vec::new();
    let mut roots = Vec::new();
    if trace {
        writeln!(bones, "{BONES_HEADER}")?;
        writeln!(roots, "{}", DrawnRoot::HEADER)?;
    }
    let flip = facing_flip(asset)?;
    let upper_name = options.upper_clip.replace("{unit}", name);
    let upper_clip = anim
        .clip(model, &upper_name)
        .ok_or_else(|| format!("{name}: missing upper clip {upper_name}"))?;
    let mut time = 0.0;
    let mut dt = 0.0;
    let mut frame = 0;
    let mut stalled = false;
    let mut did_hold = false;
    let mut was_dashing = false;
    let mut rig_update_ms = Vec::new();
    let mut allocations = 0;
    loop {
        let cue = script(time, run_speed);
        let clock = FrameTime {
            index: frame,
            now: time,
            dt: dt as f32,
            real_dt: dt as f32,
            fixed: !profile.jitter,
        };
        timelines.begin(clock);
        CountingAllocator::begin();
        let dashing = cue.kind == Move::Dash;
        for &rig in &ids {
            controls.drive(&mut anim, rig, &cue, flip, dashing && !was_dashing);
        }
        was_dashing = dashing;
        if time >= 2.0 && !did_hold {
            did_hold = true;
            for &rig in &ids {
                let id = TimelineId::Rig(rig);
                assert!(timelines.hold(
                    id,
                    HitStop {
                        seconds: 0.08,
                        scale: 0.0
                    }
                ));
                anim.rig(rig).play(
                    controls.upper,
                    upper_clip,
                    &Play {
                        blend: 0.20,
                        ..Play::default()
                    },
                );
            }
        }
        let start = Instant::now();
        anim.update(clock, &timelines, &mut palette);
        let ms = start.elapsed().as_secs_f64() * 1_000.0;
        allocations += CountingAllocator::end();
        rig_update_ms.push(ms);
        let first = ids[0];
        let row = anim
            .motion(first)
            .ok_or("course rig has no animation output")?;
        let root = DrawnRoot {
            time,
            rig: first,
            drawn: row.root,
            simulated: cue.position,
            tick: time * 60.0,
            hit_stop: timelines.scale(TimelineId::Rig(first)) < 1.0,
        };
        let slip = measures.add(row, root, cue.kind, dt);
        if trace {
            let clip = row
                .clip
                .and_then(|id| anim.clip_name(model, id))
                .unwrap_or("");
            row.write_csv(
                &mut bones,
                time,
                cue.kind.name(),
                clip,
                anim.bone_name(model, row.bone).unwrap_or(""),
                slip,
            )?;
            root.write_csv(&mut roots)?;
        }
        timelines.end_frame();
        if time >= LOOP_SECONDS - 1e-10 {
            break;
        }
        dt = profile
            .dt(frame, time, &mut stalled)
            .min(LOOP_SECONDS - time);
        time += dt;
        frame += 1;
    }
    Ok(CourseRun {
        measures,
        bones,
        roots,
        rig_update_ms,
        allocations,
    })
}

fn facing_flip(model: &Model) -> Result<f32, Error> {
    let skeleton = amper_anim::Skeleton::from_skin(model.skin.as_ref().ok_or("unit has no skin")?)?;
    let mut global = vec![Mat4::IDENTITY; skeleton.bone_count()];
    skeleton.globals(
        &amper_anim::Pose::rest(&skeleton),
        Mat4::IDENTITY,
        &mut global,
    );
    let bone = |name| {
        skeleton
            .find(name)
            .map(|i| global[i].w_axis.z)
            .ok_or("unit has no foot rig")
    };
    let feet = model
        .sidecar
        .feet
        .as_ref()
        .ok_or("motion sidecar has no feet")?;
    let toes = model
        .sidecar
        .toes
        .as_ref()
        .ok_or("motion sidecar has no toes")?;
    let forward = bone(&toes[0])? + bone(&toes[1])? - bone(&feet[0])? - bone(&feet[1])?;
    Ok(if forward < 0.0 {
        std::f32::consts::PI
    } else {
        0.0
    })
}

fn check_unit(
    asset: &Model,
    name: &str,
    out: Option<&Path>,
    gates: &Gates,
    options: &Options<'_>,
    benchmark: bool,
    failures: &mut Vec<String>,
) -> Result<(), Error> {
    let default = Profile {
        hz: 144,
        jitter: false,
    };
    let first = course(asset, name, default, 1, true, options)?;
    let second = course(asset, name, default, 1, true, options)?;
    if first.bones != second.bones || first.roots != second.roots {
        failures.push(format!("{name}: fixed-step traces differ between runs"));
    }
    if let Some(out) = out {
        let dir = out.join(name);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("bones.csv"), &first.bones)?;
        fs::write(dir.join("drawn-root.csv"), &first.roots)?;
    }
    report(name, default, &first, gates, failures);
    for hz in [60, 120, 144, 165] {
        for jitter in [false, true] {
            if hz == 144 && !jitter {
                continue;
            }
            let profile = Profile { hz, jitter };
            let run = course(asset, name, profile, 1, out.is_some(), options)?;
            if let Some(out) = out {
                let dir = out.join(name).join(if jitter {
                    format!("{hz}hz-jitter")
                } else {
                    format!("{hz}hz")
                });
                fs::create_dir_all(&dir)?;
                fs::write(dir.join("bones.csv"), &run.bones)?;
                fs::write(dir.join("drawn-root.csv"), &run.roots)?;
            }
            report(name, profile, &run, gates, failures);
        }
    }
    if benchmark {
        let mut bench = course(asset, name, default, 36, false, options)?;
        bench.rig_update_ms.sort_by(f64::total_cmp);
        let percentile = |p: f64| {
            bench.rig_update_ms[(bench.rig_update_ms.len() as f64 * p).ceil() as usize - 1]
        };
        println!(
            "36 {name} rigs, {} joints each: update p50 {:.3} ms, p95 {:.3} ms, p99 {:.3} ms; {} allocations",
            asset.skin.as_ref().map_or(0, |s| s.joints.len()),
            percentile(0.50),
            percentile(0.95),
            percentile(0.99),
            bench.allocations
        );
        if bench.allocations != 0 {
            failures.push("36-rig animation allocated in frame".into());
        }
    }
    Ok(())
}

fn report(
    name: &str,
    profile: Profile,
    run: &CourseRun,
    gates: &Gates,
    failures: &mut Vec<String>,
) {
    let Profile { hz, jitter } = profile;
    let m = &run.measures;
    let stamp = format!(
        "{name} {hz} Hz{}",
        if jitter { " jitter/stall" } else { "" }
    );
    let hits = [
        (m.total.rate(m.total.over_28), gates.bone_over_28_per_10s),
        (m.total.rate(m.total.over_60), gates.bone_over_60_per_10s),
        (
            m.total.rate(m.total.hips_over_6),
            gates.hip_over_6cm_per_10s,
        ),
    ];
    let pivot = &m.buckets[Move::Pivot as usize];
    let dash = &m.buckets[Move::DashExit as usize];
    let complete = gates.required_units.iter().any(|unit| unit == name);
    let hit_gate = hits.iter().all(|(result, limit)| result <= limit);
    let motion_gate = m.freezes <= gates.root_freezes
        && m.catch_up <= gates.catch_up_ratio
        && m.dash_ratio <= gates.dash_speed_ratio
        && m.jumps <= gates.world_jumps
        && (m.tick_rate - gates.drawn_tick_rate).abs() < 1e-6
        && m.step_pairs <= gates.contact_step_pairs;
    println!(
        "{stamp}: >28° {:.1}/{:.1}; >60° {:.1}/{:.1}; hip >6cm {:.1}/{:.1} per 10s (world {:.1}); freezes {}/{}; catch-up {:.3}/{:.3}x; dash {:.3}/{:.3}x, exit {:.2}/{:.2}°; pivot hip {:.2}/{:.2} cm; jumps {}/{}; tick {:.3}/{:.3}x; step pairs {}/{}",
        hits[0].0,
        hits[0].1,
        hits[1].0,
        hits[1].1,
        hits[2].0,
        hits[2].1,
        m.total.rate(m.total.world_hips_over_6),
        m.freezes,
        gates.root_freezes,
        m.catch_up,
        gates.catch_up_ratio,
        m.dash_ratio,
        gates.dash_speed_ratio,
        dash.worst_bone,
        gates.dash_exit_degrees,
        pivot.worst_hip * 100.0,
        gates.pivot_hip_metres * 100.0,
        m.jumps,
        gates.world_jumps,
        m.tick_rate,
        gates.drawn_tick_rate,
        m.step_pairs,
        gates.contact_step_pairs
    );
    print!("  slip p90 (<{}%)", gates.slip_p90_percent);
    let mut slip_gate = true;
    for kind in Move::ALL {
        let bucket = &m.buckets[kind as usize];
        if matches!(
            kind,
            Move::Start
                | Move::Stop
                | Move::Pivot
                | Move::Turn
                | Move::Strafe
                | Move::Run
                | Move::Backpedal
        ) {
            slip_gate &= bucket
                .p90()
                .is_some_and(|value| value < gates.slip_p90_percent);
        }
        if let Some(value) = bucket.p90() {
            print!(
                "  {}={value:.2}{}",
                kind.name(),
                if value < gates.slip_p90_percent {
                    ""
                } else {
                    " FAIL"
                }
            );
        } else {
            print!("  {}=n/a", kind.name());
        }
    }
    println!();
    if !motion_gate || run.allocations > 0 {
        failures.push(format!("{stamp}: root, tick or allocation gate failed"));
    }
    if pivot.worst_hip >= gates.pivot_hip_metres
        || !pivot
            .p90()
            .is_some_and(|value| value < gates.slip_p90_percent)
    {
        failures.push(format!("{stamp}: procedural pivot gate failed"));
    }
    if hits[1].0 > gates.bone_over_60_per_10s {
        failures.push(format!("{stamp}: severe bone step gate failed"));
    }
    let required_during_promotion = hz >= 120;
    if (complete || required_during_promotion)
        && (!hit_gate || dash.worst_bone > gates.dash_exit_degrees)
    {
        failures.push(format!("{stamp}: pose step or dash exit gate failed"));
    }
    if complete && !slip_gate {
        failures.push(format!("{stamp}: locomotion slip gate failed"));
    }
    if !complete && (!hit_gate || !slip_gate || dash.worst_bone > gates.dash_exit_degrees) {
        println!("  authored-set failures above recorded against an incomplete locomotion set");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn course_replays_a_stand_in_with_game_supplied_clip_and_bone_names() -> Result<(), Error> {
        let options = Options {
            graph: DataPath::from_bytes("stand-in.json", stand_in::GRAPH, 0),
            upper_clip: stand_in::UPPER_CLIP,
            cycle_clip: None,
            placement: None,
            foot_placement: false,
        };
        let asset = stand_in::model();
        let profile = Profile {
            hz: 60,
            jitter: false,
        };
        let first = course(&asset, "dummy", profile, 1, true, &options)?;
        let replay = course(&asset, "dummy", profile, 1, true, &options)?;
        assert_eq!(first.bones, replay.bones);
        assert_eq!(first.roots, replay.roots);
        assert!(String::from_utf8(first.bones)?.contains("stride"));
        let roots = std::str::from_utf8(&first.roots)?;
        let run_position = |at: &str| -> Result<f32, Error> {
            Ok(roots
                .lines()
                .find(|row| row.starts_with(at))
                .and_then(|row| row.split(',').nth(4))
                .ok_or("missing course trace sample")?
                .parse()?)
        };
        assert!((run_position("3.000000,")? - run_position("2.000000,")? - 3.0).abs() < 0.001);
        assert_eq!(first.allocations, 0);
        Ok(())
    }

    fn gates(units: &[&str]) -> Gates {
        Gates {
            slip_p90_percent: 0.0,
            bone_over_28_per_10s: 0.0,
            bone_over_60_per_10s: 0.0,
            hip_over_6cm_per_10s: 0.0,
            pivot_hip_metres: 0.0,
            dash_exit_degrees: 0.0,
            dash_speed_ratio: 0.0,
            root_freezes: 0,
            catch_up_ratio: 0.0,
            world_jumps: 0,
            drawn_tick_rate: 0.0,
            contact_step_pairs: 0,
            required_units: units.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn gate_rejects_an_absent_export_even_with_allow_missing() {
        // No assets path means no export directory at all.
        let error = units(None, &gates(&["aria"]), true, true).unwrap_err();
        assert!(error.to_string().contains("no configured unit"), "{error}");
    }

    #[test]
    fn gate_rejects_an_empty_export_even_with_allow_missing() {
        let error = check_measured_units(&[], &gates(&["aria", "brin"]), true).unwrap_err();
        assert!(error.to_string().contains("no configured unit"), "{error}");
    }

    #[test]
    fn allow_missing_accepts_a_partial_unit_roster() {
        check_measured_units(&["aria".to_owned()], &gates(&["aria", "brin"]), true).unwrap();
    }
}
