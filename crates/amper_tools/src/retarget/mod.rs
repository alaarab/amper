//! `amper retarget`: clips made for one humanoid rig, rewritten for another.
//!
//! The command reads a source model with clips and a target model, maps both skeletons onto
//! a canonical humanoid (automatically, or from a profile file), and writes the chosen clips
//! for the target skeleton into a clips-only pack. `amper pack TARGET.glb --clips FILE`
//! merges that pack into the target's model, so the game ships ordinary clips and the engine
//! does nothing new at run time. See `docs/retarget.md`.

// A build tool, not simulation code: the determinism lints for rules do not apply. The output
// is still the same bytes for the same inputs on the same machine and build; resampling goes
// through the platform's sin and acos, so other platforms may differ in the last bit.
#![allow(clippy::disallowed_methods)]

mod merge;
use amper_assets::retarget::{profile, solve};
mod quality;
#[cfg(test)]
mod tests;

use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use amper_assets::{AnimSidecar, Model, TexturePacking, read_model, write_zpak};
use amper_client_core::{DataPath, Error};

pub(crate) use merge::merge_clips;

use self::{
    profile::{BoneMap, CANONICAL, ProfileFile, Sides, map_rig, profile_json, skin_weights},
    quality::Quality,
    solve::Plan,
};

const HELP: &str = "Usage: amper retarget --source MODEL --target MODEL --out CLIPS.zpak [options]\n\
    \x20      amper retarget map MODEL [--sidecar JSON] [--profile JSON] [--write-profile JSON] [--sides-as-named]\n\
    Rewrites clips made for the source rig for the target rig and writes them, with their sidecar\n\
    markers, to a clips-only pack. Merge it into the target with amper pack TARGET.glb --clips CLIPS.zpak.\n\
    MODEL is a .glb (with its .anim.json beside it, or --*-sidecar) or a .zpak.\n\
    --clip NAME[=NEW]        retarget this source clip, optionally renamed; repeatable (default: all)\n\
    --source-sidecar JSON    the source's .anim.json or .export-report.json\n\
    --target-sidecar JSON    the target's; its fps is the rate the clips are resampled to\n\
    --source-profile JSON    bone-map profile for the source rig (overrides automatic mapping)\n\
    --target-profile JSON    bone-map profile for the target rig\n\
    --source-sides-as-named  take the source's left and right as named, though its legs look mirrored\n\
    --target-sides-as-named  the same for the target (a creature whose knees bend backward, say)\n\
    map prints how a rig maps onto the canonical humanoid; --write-profile saves it as a profile to edit,\n\
    also for a rig it refuses, and then exits with an error saying what is still to settle.";

pub(super) fn run(args: &[String]) -> Result<(), Error> {
    if args.first().map(String::as_str) == Some("map") {
        return map_command(&args[1..]);
    }
    let mut source = Input::default();
    let mut target = Input::default();
    let mut clips = Vec::new();
    let mut out = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .cloned()
                .ok_or_else(|| -> Error { format!("missing value for {arg}").into() })
        };
        match arg.as_str() {
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(());
            }
            "--source" => source.model = Some(value()?.into()),
            "--target" => target.model = Some(value()?.into()),
            "--source-sidecar" => source.sidecar = Some(value()?.into()),
            "--target-sidecar" => target.sidecar = Some(value()?.into()),
            "--source-profile" => source.profile = Some(value()?.into()),
            "--target-profile" => target.profile = Some(value()?.into()),
            "--source-sides-as-named" => source.sides_as_named = true,
            "--target-sides-as-named" => target.sides_as_named = true,
            "--out" => out = Some(PathBuf::from(value()?)),
            "--clip" => {
                let value = value()?;
                let (from, to) = value.split_once('=').unwrap_or((&value, &value));
                if from.is_empty() || to.is_empty() {
                    return Err(format!("invalid --clip {value}").into());
                }
                clips.push((from.to_owned(), to.to_owned()));
            }
            _ => return Err(format!("unknown retarget argument {arg} (see --help)").into()),
        }
    }
    let out = out.ok_or("retarget requires --out (see --help)")?;
    let (source_model, source_profile) = source.load("--source")?;
    let (target_model, target_profile) = target.load("--target")?;
    let retargeted = retarget(
        &Rig {
            label: &source.label(),
            model: &source_model,
            profile: source_profile.as_ref(),
            sides_as_named: source.sides_as_named,
        },
        &Rig {
            label: &target.label(),
            model: &target_model,
            profile: target_profile.as_ref(),
            sides_as_named: target.sides_as_named,
        },
        &clips,
    )?;
    print!("{}", retargeted.report);
    let bytes = write_zpak(&retargeted.model, 1, &TexturePacking::default())?;
    fs::write(&out, &bytes).map_err(|error| format!("{}: {error}", out.display()))?;
    println!(
        "wrote {} ({} clips, {} bytes); {}",
        out.display(),
        retargeted.model.clips.len(),
        bytes.len(),
        summary(&retargeted)
    );
    Ok(())
}

/// The last line's verdict: the worst of each measure over all clips, and any warning.
fn summary(retargeted: &Retargeted) -> String {
    let worst = |pick: fn(&Quality) -> f32| {
        retargeted
            .quality
            .iter()
            .map(|(_, quality)| pick(quality))
            .fold(0.0, f32::max)
    };
    let twist = retargeted
        .quality
        .iter()
        .filter(|(_, quality)| quality.twist.worst_at.is_some())
        .map(|(_, quality)| quality.twist.worst)
        .reduce(f32::max)
        .map_or_else(
            || "hand twist not checked".to_owned(),
            |worst| format!("hand twist {worst:.2}°"),
        );
    let mut line = format!(
        "worst over all clips: bone direction {:.2}°, whole limb {:.2}°, {twist}, foot slide {:.1} cm, foot height {:.1} cm",
        worst(|q| q.bones.worst),
        worst(|q| q.limbs.worst),
        worst(|q| q
            .slides
            .iter()
            .map(|slide| slide.target)
            .fold(0.0, f32::max))
            * 100.0,
        worst(|q| q.height.worst) * 100.0,
    );
    if retargeted.sides_warning.is_some() {
        line.push_str(
            "; WARNING: left and right could not be checked and the facing turn is 180° (see the report)",
        );
    }
    line
}

fn map_command(args: &[String]) -> Result<(), Error> {
    let mut input = Input::default();
    let mut write = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .cloned()
                .ok_or_else(|| -> Error { format!("missing value for {arg}").into() })
        };
        match arg.as_str() {
            "--sidecar" => input.sidecar = Some(value()?.into()),
            "--profile" => input.profile = Some(value()?.into()),
            "--write-profile" => write = Some(PathBuf::from(value()?)),
            "--sides-as-named" => input.sides_as_named = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown retarget map argument {flag}").into());
            }
            _ if input.model.is_none() => input.model = Some(arg.into()),
            _ => return Err("retarget map takes one model".into()),
        }
    }
    let (model, profile) = input.load("map MODEL")?;
    let skin = model.skin.as_ref().ok_or("model has no skeleton")?;
    let profile::Mapped { map, unsettled } = profile::resolve(
        skin,
        skin_weights(&model).as_deref(),
        profile.as_ref(),
        Sides {
            as_named: input.sides_as_named,
            option: "--sides-as-named",
        },
    )
    .map_err(|error| format!("{}: {error}", input.label()))?;
    let mut report = String::new();
    writeln!(report, "{}: {} bones", input.label(), skin.bones.len())?;
    for (index, bone) in CANONICAL.iter().enumerate() {
        if let Some(mapped) = map.bones[index] {
            writeln!(
                report,
                "  {:<12} {} ({})",
                bone.name,
                skin.bones[mapped as usize].name,
                map.found[index].label()
            )?;
        } else if !profile::is_finger(&bone.name) {
            writeln!(report, "  {:<12} -", bone.name)?;
        }
    }
    let fingers = CANONICAL
        .iter()
        .zip(&map.bones)
        .filter(|(bone, mapped)| profile::is_finger(&bone.name) && mapped.is_none())
        .count();
    if fingers > 0 {
        writeln!(report, "  ({fingers} finger bones unmapped)")?;
    }
    for note in &map.notes {
        writeln!(report, "  note: {note}")?;
    }
    print!("{report}");
    if let Some(path) = &write {
        fs::write(path, profile_json(skin, &map)?)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        println!("wrote {}", path.display());
    }
    if unsettled.is_empty() {
        return Ok(());
    }
    // The mapping above, written or not, is what a profile to fix these starts from.
    let mut message = format!("{}: {}", input.label(), unsettled.join("\n"));
    if let Some(path) = write {
        write!(
            message,
            "\n{} holds the automatic mapping as found: edit it and pass it with --profile",
            path.display()
        )?;
    }
    Err(message.into())
}

#[derive(Default)]
struct Input {
    model: Option<PathBuf>,
    sidecar: Option<PathBuf>,
    profile: Option<PathBuf>,
    sides_as_named: bool,
}

impl Input {
    fn label(&self) -> String {
        self.model
            .as_deref()
            .and_then(Path::file_name)
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    fn load(&self, flag: &str) -> Result<(Model, Option<ProfileFile>), Error> {
        let path = self
            .model
            .as_ref()
            .ok_or_else(|| format!("retarget requires {flag} (see --help)"))?;
        let model = read_model(
            &DataPath::new(path),
            self.sidecar.as_ref().map(DataPath::new).as_ref(),
        )?;
        let profile = self
            .profile
            .as_ref()
            .map(|path| {
                fs::read(path)
                    .map_err(Error::from)
                    .and_then(|bytes| ProfileFile::from_json(&bytes))
                    .map_err(|error| format!("{}: {error}", path.display()))
            })
            .transpose()?;
        Ok((model, profile))
    }
}

/// One side of a retarget.
struct Rig<'a> {
    label: &'a str,
    model: &'a Model,
    profile: Option<&'a ProfileFile>,
    /// Take the rig's left and right as named, though its legs look mirrored.
    sides_as_named: bool,
}

/// The clips-only model a retarget writes, and its printed report.
#[derive(Debug)]
struct Retargeted {
    model: Model,
    report: String,
    quality: Vec<(String, Quality)>,
    /// Set when a rig's left and right could not be checked and the rigs face opposite ways,
    /// which is how a mirrored rig looks.
    sides_warning: Option<String>,
}

/// Retargets `clips` (source name, output name; empty for every source clip) from the
/// source rig to the target rig.
fn retarget(
    source: &Rig<'_>,
    target: &Rig<'_>,
    clips: &[(String, String)],
) -> Result<Retargeted, Error> {
    let source_skin = source
        .model
        .skin
        .as_ref()
        .ok_or_else(|| format!("{}: source has no skeleton", source.label))?;
    let target_skin = target
        .model
        .skin
        .as_ref()
        .ok_or_else(|| format!("{}: target has no skeleton", target.label))?;
    let source_map = map_rig(
        source_skin,
        skin_weights(source.model).as_deref(),
        source.profile,
        Sides {
            as_named: source.sides_as_named,
            option: "--source-sides-as-named",
        },
    )
    .map_err(|error| format!("source {}: {error}", source.label))?;
    let target_map = map_rig(
        target_skin,
        skin_weights(target.model).as_deref(),
        target.profile,
        Sides {
            as_named: target.sides_as_named,
            option: "--target-sides-as-named",
        },
    )
    .map_err(|error| format!("target {}: {error}", target.label))?;
    let plan = Plan::new(source_skin, &source_map, target_skin, &target_map)?;
    // A rig whose left and right are swapped in its names faces the other way from what its
    // names say, so it shows as a half turn between the rigs. Two rigs can really face
    // opposite ways, so this is a warning, given only when a rig's sides went unchecked.
    let unchecked: Vec<String> = [("source", &source_map), ("target", &target_map)]
        .into_iter()
        .filter_map(|(label, map)| {
            let reason = map.sides_unchecked.as_ref()?;
            Some(format!("the {label} ({reason})"))
        })
        .collect();
    let sides_warning = (plan.facing_degrees == 180.0 && !unchecked.is_empty()).then(|| {
        format!(
            "warning: left and right could not be checked in {}, and the rigs face opposite ways \
             (facing turn 180°). Rigs can face opposite ways, but a rig with left and right \
             swapped in its names looks just like this, and then the result walks backward with \
             its left and right limbs exchanged: look at a frame of the result to tell",
            unchecked.join(" or ")
        )
    });

    let selected: Vec<(String, String)> = if clips.is_empty() {
        source
            .model
            .clips
            .iter()
            .map(|clip| (clip.name.clone(), clip.name.clone()))
            .collect()
    } else {
        clips.to_vec()
    };
    if selected.is_empty() {
        return Err(format!("{}: source has no clips", source.label).into());
    }
    let fps = target.model.sidecar.fps;
    let mut report = String::new();
    write_map(
        &mut report,
        source,
        source_skin,
        &source_map,
        target,
        target_skin,
        &target_map,
        &plan,
    )?;
    if let Some(warning) = &sides_warning {
        writeln!(report, "  {warning}")?;
    }
    let mut out = Model {
        skin: Some(target_skin.clone()),
        sidecar: AnimSidecar {
            fps,
            feet: target.model.sidecar.feet.clone(),
            toes: target.model.sidecar.toes.clone(),
            ..AnimSidecar::default()
        },
        ..Model::default()
    };
    let mut measured = Vec::new();
    for (from, to) in &selected {
        let clip = source
            .model
            .clip(from)
            .ok_or_else(|| format!("{}: no clip named {from}", source.label))?;
        if target.model.clip(to).is_some() || target.model.sidecar.clips.contains_key(to) {
            return Err(format!(
                "{}: target already has a clip named {to}; rename it with --clip {from}=NEW",
                target.label
            )
            .into());
        }
        if out.clip(to).is_some() {
            return Err(format!("two clips would be named {to}").into());
        }
        let retargeted = plan.clip(source_skin, target_skin, clip, fps, to)?;
        let source_markers = source.model.sidecar.clips.get(from);
        let mut notes = Vec::new();
        let markers = plan.markers(
            source_skin,
            target_skin,
            source_markers,
            source.model.sidecar.fps,
            &retargeted,
            &mut notes,
        )?;
        let quality = quality::measure(
            &plan,
            source_skin,
            target_skin,
            clip,
            source_markers,
            &retargeted,
            &markers,
        )?;
        write_clip(
            &mut report,
            &plan,
            source_skin,
            clip,
            &retargeted,
            &quality,
            &notes,
        )?;
        out.sidecar.clips.insert(to.clone(), markers);
        out.clips.push(retargeted);
        measured.push((to.clone(), quality));
    }
    Ok(Retargeted {
        model: out,
        report,
        quality: measured,
        sides_warning,
    })
}

#[allow(clippy::too_many_arguments)]
fn write_map(
    report: &mut String,
    source: &Rig<'_>,
    source_skin: &amper_assets::Skin,
    source_map: &BoneMap,
    target: &Rig<'_>,
    target_skin: &amper_assets::Skin,
    target_map: &BoneMap,
    plan: &Plan,
) -> Result<(), Error> {
    writeln!(
        report,
        "source {} ({} bones) -> target {} ({} bones)",
        source.label,
        source_skin.bones.len(),
        target.label,
        target_skin.bones.len()
    )?;
    writeln!(
        report,
        "  {:<12} {:<26} {:<26} rest turn",
        "bone", "source", "target"
    )?;
    let cell = |skin: &amper_assets::Skin, map: &BoneMap, index: usize| match map.bones[index] {
        Some(bone) => format!(
            "{} ({})",
            skin.bones[bone as usize].name,
            map.found[index].label()
        ),
        None => "-".to_owned(),
    };
    let mut fingers = [0; 3];
    for (index, bone) in CANONICAL.iter().enumerate() {
        if source_map.bones[index].is_none() && target_map.bones[index].is_none() {
            continue;
        }
        let pair = plan.pairs.iter().find(|pair| pair.canonical == index);
        if profile::is_finger(&bone.name) {
            fingers[0] += usize::from(source_map.bones[index].is_some());
            fingers[1] += usize::from(target_map.bones[index].is_some());
            fingers[2] += usize::from(pair.is_some());
            continue;
        }
        let turn = match pair {
            Some(pair) if pair.tip.is_some() => format!("{:.1}°", pair.rest_degrees),
            Some(_) => "with parent".to_owned(),
            None => String::new(),
        };
        writeln!(
            report,
            "  {:<12} {:<26} {:<26} {turn}",
            bone.name,
            cell(source_skin, source_map, index),
            cell(target_skin, target_map, index),
        )?;
    }
    if fingers != [0; 3] {
        writeln!(
            report,
            "  fingers      {} in the source, {} in the target, {} mapped in both",
            fingers[0], fingers[1], fingers[2]
        )?;
    }
    writeln!(
        report,
        "leg length {:.3} m -> {:.3} m, scale {:.3}; facing turn {}°; hips {} {:.1} cm to keep the feet at rest height",
        plan.source_leg,
        plan.target_leg,
        plan.scale,
        plan.facing_degrees,
        if plan.ground < 0.0 {
            "lowered"
        } else {
            "raised"
        },
        plan.ground.abs() * 100.0
    )?;
    let mut notes = Vec::new();
    for (label, map) in [("source", source_map), ("target", target_map)] {
        notes.extend(map.notes.iter().map(|note| format!("{label} {note}")));
    }
    notes.extend(plan.notes.iter().cloned());
    for note in notes {
        writeln!(report, "  note: {note}")?;
    }
    Ok(())
}

fn write_clip(
    report: &mut String,
    plan: &Plan,
    source_skin: &amper_assets::Skin,
    clip: &amper_assets::Clip,
    out: &amper_assets::Clip,
    quality: &Quality,
    notes: &[String],
) -> Result<(), Error> {
    writeln!(
        report,
        "clip {} -> {}: {} samples at {} fps -> {} samples at {} fps",
        clip.name, out.name, clip.sample_count, clip.fps, out.sample_count, out.fps
    )?;
    let worst = |spread: &quality::Spread| match &spread.worst_at {
        Some((what, frame)) => format!(
            "mean {:.2}° worst {:.2}° ({what}, frame {frame})",
            spread.mean, spread.worst
        ),
        None => "n/a".to_owned(),
    };
    writeln!(
        report,
        "  direction in model space: bones {}; whole limbs {}",
        worst(&quality.bones),
        worst(&quality.limbs)
    )?;
    if quality.twist.worst_at.is_some() {
        let unchecked: String = quality
            .twist_unchecked
            .iter()
            .map(|(hand, why)| format!("; {hand} not checked ({why})"))
            .collect();
        writeln!(
            report,
            "  hand twist (palm direction): {}{unchecked}",
            worst(&quality.twist)
        )?;
    } else {
        let unchecked = &quality.twist_unchecked;
        let why = match unchecked.first() {
            // Both palms show, but the clip has no frame to measure them in.
            None => "the clip has no frames".to_owned(),
            Some((_, first)) if unchecked.iter().all(|(_, why)| why == first) => first.clone(),
            Some(_) => unchecked
                .iter()
                .map(|(hand, why)| format!("{hand}: {why}"))
                .collect::<Vec<_>>()
                .join("; "),
        };
        writeln!(report, "  hand twist: not checked ({why})")?;
    }
    if quality.slides.is_empty() {
        writeln!(report, "  foot slide: no contacts in the sidecar")?;
    }
    for slide in &quality.slides {
        let slip =
            |value: Option<f32>| value.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1}%"));
        writeln!(
            report,
            "  foot slide {}: {} spans, worst {:.1} cm (source {:.1} cm scaled), slip p90 {} (source {})",
            slide.foot,
            slide.spans,
            slide.target * 100.0,
            slide.source * 100.0,
            slip(slide.target_slip_p90),
            slip(slide.source_slip_p90)
        )?;
    }
    if let Some((foot, frame)) = &quality.height.worst_at {
        writeln!(
            report,
            "  foot height in contact: mean {:.1} cm worst {:.1} cm off the scaled source ({foot}, frame {frame})",
            quality.height.mean * 100.0,
            quality.height.worst * 100.0
        )?;
    }
    // Animated source bones whose motion reaches no target bone: neither mapped nor above a
    // mapped bone (an ancestor's motion arrives through its children's model-space rotation).
    let mut dropped: Vec<&str> = clip
        .tracks
        .iter()
        .filter(|track| {
            plan.pair_for_source(track.bone).is_none()
                && !plan
                    .pairs
                    .iter()
                    .any(|pair| profile::is_ancestor(source_skin, track.bone, pair.source))
        })
        .map(|track| source_skin.bones[track.bone as usize].name.as_str())
        .collect();
    dropped.sort_unstable();
    if !dropped.is_empty() {
        let shown = dropped
            .iter()
            .take(6)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = dropped.len().saturating_sub(6);
        writeln!(
            report,
            "  not transferred: {} animated source bones ({shown}{})",
            dropped.len(),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        )?;
    }
    let moved: Vec<&str> = clip
        .tracks
        .iter()
        .filter(|track| track.bone != plan.source_hips)
        .filter(|track| plan.pair_for_source(track.bone).is_some())
        .filter(|track| {
            let rest = source_skin.bones[track.bone as usize].rest.translation;
            match &track.translation {
                Some(amper_assets::Track::Constant(value)) => value.distance(rest) > 1e-3,
                Some(amper_assets::Track::Samples(keys)) => {
                    keys.iter().any(|value| value.distance(rest) > 1e-3)
                }
                None => false,
            }
        })
        .map(|track| source_skin.bones[track.bone as usize].name.as_str())
        .collect();
    if !moved.is_empty() {
        writeln!(
            report,
            "  note: translation on {} is not transferred (only the hips move)",
            moved.join(", ")
        )?;
    }
    for note in notes {
        writeln!(report, "  note: {note}")?;
    }
    Ok(())
}
