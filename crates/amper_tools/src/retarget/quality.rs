//! Measures of a retargeted clip a person can judge without watching it.
//!
//! Every measure compares the target's pose, sampled from the clip as written, with the
//! source's pose at the same moment, turned into the target's facing.
//!
//! - Bone direction: the angle between each mapped bone's direction (its head to the head of
//!   its mapped child) in the two rigs, for bones whose child is the same canonical bone in
//!   both. The maths makes these match for any mapping, so this only shows that the solve ran:
//!   anything above a hundredth of a degree is a fault in it. It cannot show a wrong mapping or
//!   twist. A segment that spans a bone only one rig has (the source's middle spine bone, say)
//!   bends differently by construction and shows in the whole-limb measure instead.
//! - Whole-limb direction: shoulder to hand, hip to foot, hips to head. These differ when the
//!   rigs' proportions differ (a longer shin bends the line from hip to ankle differently).
//!   Like the bone measure it follows bone heads only, so it cannot see twist.
//! - Hand twist: the angle between the palm's normal in the two rigs (hand to index finger
//!   crossed with hand to little or ring finger). Finger heads sit beside the hand's axis, so
//!   this sees the hand turned about its own axis, which nothing else here does: a difference
//!   in how the rigs hold their palms at rest, which retargeting carries into every frame, or
//!   fingers mapped to the wrong bones. Without those fingers in both rigs it is not measured,
//!   nor when the two finger heads are in line with the hand at rest in either rig (every
//!   finger starting at one point, say): then they show no palm. Feet have no such cue: foot
//!   to toes is already part of the bone measure, and there is no bone beside the toes to show
//!   the foot turned about its own axis.
//! - Foot slide: during each contact interval of the sidecar, how far the planted foot moves
//!   over the ground. The ground moves under the model at the clip's root travel per second,
//!   or at its cycle speed for an in-place cycle, against the direction the planted feet move.
//!   The same measure on the source, scaled by the leg ratio, shows what the clip brought in.
//!   Slip is the per-frame slide speed as a percentage of the ground speed, the unit
//!   `amper motion` gates on.
//! - Foot height: during contact, how far the target foot's height above its rest height
//!   differs from the source's, scaled. Retargeting keeps rotations, so a target whose legs
//!   bend differently plants its feet higher or lower; there is no IK pass to correct it.

use amper_assets::{Clip, ClipMarkers, Skin};
use amper_client_core::{
    Error,
    glam::{Quat, Vec3},
};

use super::{
    profile::{CANONICAL, canonical},
    solve::{Globals, Local, Plan, Position, timing},
};

/// A mean and worst value with where the worst happened.
#[derive(Clone, Debug, Default)]
pub(super) struct Spread {
    pub mean: f32,
    pub worst: f32,
    pub worst_at: Option<(String, usize)>,
    count: usize,
}

impl Spread {
    fn add(&mut self, value: f32, what: &str, frame: usize) {
        self.count += 1;
        self.mean += (value - self.mean) / self.count as f32;
        if value > self.worst || self.worst_at.is_none() {
            self.worst = value;
            self.worst_at = Some((what.to_owned(), frame));
        }
    }
}

/// Foot slide for one contact bone.
#[derive(Clone, Debug)]
pub(super) struct Slide {
    pub foot: String,
    pub spans: usize,
    /// Worst distance the target foot moved over the ground in one span, in metres.
    pub target: f32,
    /// The same for the source, multiplied by the leg ratio.
    pub source: f32,
    pub target_slip_p90: Option<f32>,
    pub source_slip_p90: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Quality {
    /// Degrees between mapped bone directions.
    pub bones: Spread,
    /// Degrees between whole-limb directions.
    pub limbs: Spread,
    pub slides: Vec<Slide>,
    /// Metres between the target foot's height change and the scaled source's, in contact.
    pub height: Spread,
    /// Degrees between the palms' normals, for the hands whose fingers show it.
    pub twist: Spread,
    /// Hands whose fingers show no palm, and why.
    pub twist_unchecked: Vec<(&'static str, String)>,
}

/// Why a hand's twist is not measured when its fingers are not mapped in both rigs.
pub(super) const FINGERS_UNMAPPED: &str =
    "needs the index and the little or ring finger mapped in both rigs";

/// A palm shows which way it faces only when it is at least this wide for its length: the
/// two finger heads' spread across the line from the hand (the cross product of hand to each
/// finger head, over the farther one's distance) against the farther one's distance.
const PALM_WIDTH: f32 = 0.1;

/// True when a hand and two finger heads are too close to one line, at rest, to give a palm.
fn in_line(rest: &Globals, hand: u32, index: u32, outer: u32) -> bool {
    let a = rest.position(index) - rest.position(hand);
    let b = rest.position(outer) - rest.position(hand);
    let length = a.length().max(b.length());
    length < 1e-6 || a.cross(b).length() < PALM_WIDTH * length * length
}

/// Measures `out`, the retarget of `clip`, against the source.
pub(super) fn measure(
    plan: &Plan,
    source_skin: &Skin,
    target_skin: &Skin,
    clip: &Clip,
    source_markers: Option<&ClipMarkers>,
    out: &Clip,
    out_markers: &ClipMarkers,
) -> Result<Quality, Error> {
    let positions = timing(clip, out.fps)?;
    if positions.len() != out.sample_count as usize {
        return Err(format!("{}: sample counts disagree", out.name).into());
    }
    let mut source_local = Local::rest(source_skin);
    let mut target_local = Local::rest(target_skin);
    let mut source = Globals::new(source_skin);
    let mut target = Globals::new(target_skin);
    let mut quality = Quality::default();
    let pair = |name: &str| {
        let index = canonical(name).expect("canonical bone");
        plan.pairs.iter().find(|pair| pair.canonical == index)
    };
    let limbs: Vec<_> = [
        ("spine", "hips", "head"),
        ("arm_l", "upper_arm_l", "hand_l"),
        ("arm_r", "upper_arm_r", "hand_r"),
        ("leg_l", "upper_leg_l", "foot_l"),
        ("leg_r", "upper_leg_r", "foot_r"),
    ]
    .into_iter()
    .filter_map(|(label, from, to)| Some((label, pair(from)?, pair(to)?)))
    .collect();
    // Each hand's palm: the hand and two fingers on either side of its axis.
    let mut palms = Vec::new();
    for (hand, index, little, ring) in [
        ("hand_l", "index_1_l", "little_1_l", "ring_1_l"),
        ("hand_r", "index_1_r", "little_1_r", "ring_1_r"),
    ] {
        let outer = pair(little)
            .map(|pair| (pair, "little"))
            .or_else(|| pair(ring).map(|pair| (pair, "ring")));
        let (Some(hand_pair), Some(index), Some((outer, finger))) =
            (pair(hand), pair(index), outer)
        else {
            quality
                .twist_unchecked
                .push((hand, FINGERS_UNMAPPED.to_owned()));
            continue;
        };
        let flat: Vec<&str> = [
            (
                "source",
                &plan.source_rest,
                hand_pair.source,
                index.source,
                outer.source,
            ),
            (
                "target",
                &plan.target_rest,
                hand_pair.target,
                index.target,
                outer.target,
            ),
        ]
        .into_iter()
        .filter(|(_, rest, hand, index, outer)| in_line(rest, *hand, *index, *outer))
        .map(|(rig, ..)| rig)
        .collect();
        if flat.is_empty() {
            palms.push((hand, hand_pair, index, outer));
        } else {
            quality.twist_unchecked.push((
                hand,
                format!(
                    "the index and {finger} finger heads are in line with the hand at rest in the \
                     {}, so they show no palm",
                    flat.join(" and the ")
                ),
            ));
        }
    }
    let feet: Vec<_> = out_markers
        .contacts
        .keys()
        .filter_map(|name| {
            let bone = target_skin
                .bones
                .iter()
                .position(|bone| &bone.name == name)? as u32;
            let pair = plan.pair_for_target(bone)?;
            Some((name.clone(), pair.source, pair.target))
        })
        .collect();
    let mut tracks = vec![(Vec::new(), Vec::new()); feet.len()];
    let facing = plan.facing;
    for (frame, &at) in positions.iter().enumerate() {
        source_local.sample(source_skin, clip, at);
        source.update(source_skin, &source_local);
        target_local.sample(target_skin, out, Position(frame, frame, 0.0));
        target.update(target_skin, &target_local);
        let direction = |globals: &Globals, turn: Quat, from: u32, to: u32| {
            turn * (globals.position(to) - globals.position(from))
        };
        for pair in plan.pairs.iter().filter(|pair| pair.direct) {
            let Some(tip) = pair.tip else { continue };
            let tip = plan
                .pairs
                .iter()
                .find(|other| other.canonical == tip)
                .expect("a tip is mapped in both rigs");
            let a = direction(&source, facing, pair.source, tip.source);
            let b = direction(&target, Quat::IDENTITY, pair.target, tip.target);
            quality
                .bones
                .add(degrees(a, b), &CANONICAL[pair.canonical].name, frame);
        }
        for (label, from, to) in &limbs {
            let a = direction(&source, facing, from.source, to.source);
            let b = direction(&target, Quat::IDENTITY, from.target, to.target);
            quality.limbs.add(degrees(a, b), label, frame);
        }
        for (label, hand, index, outer) in &palms {
            let normal = |globals: &Globals, turn: Quat, hand: u32, index: u32, outer: u32| {
                turn * (globals.position(index) - globals.position(hand))
                    .cross(globals.position(outer) - globals.position(hand))
            };
            let a = normal(&source, facing, hand.source, index.source, outer.source);
            let b = normal(
                &target,
                Quat::IDENTITY,
                hand.target,
                index.target,
                outer.target,
            );
            quality.twist.add(degrees(a, b), label, frame);
        }
        for (index, (_, source_bone, target_bone)) in feet.iter().enumerate() {
            tracks[index].0.push(facing * source.position(*source_bone));
            tracks[index].1.push(target.position(*target_bone));
        }
    }

    let fps = f32::from(out.fps);
    let time = |frame: usize| (frame as f32 / fps).min(out.duration);
    let duration = out.duration;
    let source_travel = source_markers
        .and_then(|markers| markers.root_travel)
        .map(|travel| facing * travel);
    let source_speed = source_markers.and_then(|markers| markers.cycle_speed);
    for (index, (name, source_bone, target_bone)) in feet.iter().enumerate() {
        let spans: Vec<(usize, usize)> = out_markers.contacts[name]
            .iter()
            .filter_map(|span| {
                let start = span[0].ceil().max(0.0) as usize;
                let end = (span[1].floor().max(0.0) as usize).min(positions.len() - 1);
                (end > start).then_some((start, end))
            })
            .collect();
        let (source_path, target_path) = &tracks[index];
        let source_ground = ground(source_travel, source_speed, duration, source_path, &spans);
        let target_ground = ground(
            out_markers.root_travel,
            out_markers.cycle_speed,
            duration,
            target_path,
            &spans,
        );
        let (source_slide, source_slip) = slide(source_path, &spans, source_ground, &time);
        let (target_slide, target_slip) = slide(target_path, &spans, target_ground, &time);
        let source_rest = plan.source_rest.position(*source_bone).y;
        let target_rest = plan.target_rest.position(*target_bone).y;
        for &(start, end) in &spans {
            for frame in start..=end {
                let lift = (target_path[frame].y - target_rest)
                    - plan.scale * (source_path[frame].y - source_rest);
                quality.height.add(lift.abs(), name, frame);
            }
        }
        quality.slides.push(Slide {
            foot: name.clone(),
            spans: spans.len(),
            target: target_slide,
            source: source_slide * plan.scale,
            target_slip_p90: p90(target_slip),
            source_slip_p90: p90(source_slip),
        });
    }
    Ok(quality)
}

fn degrees(a: Vec3, b: Vec3) -> f32 {
    if a.length_squared() < 1e-12 || b.length_squared() < 1e-12 {
        return 0.0;
    }
    // atan2 of the cross and dot products keeps its precision near zero, where acos does not.
    a.cross(b).length().atan2(a.dot(b)).to_degrees()
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

/// The ground's velocity under the model: the root travel per second, or for an in-place
/// cycle its cycle speed against the direction the planted feet move.
fn ground(
    travel: Option<Vec3>,
    speed: Option<f32>,
    duration: f32,
    path: &[Vec3],
    spans: &[(usize, usize)],
) -> Vec3 {
    if let Some(travel) = travel.map(flat)
        && travel.length() > 1e-4
        && duration > 0.0
    {
        return travel / duration;
    }
    let Some(speed) = speed.filter(|&speed| speed > 0.0) else {
        return Vec3::ZERO;
    };
    let drift: Vec3 = spans
        .iter()
        .map(|&(start, end)| flat(path[end] - path[start]))
        .sum();
    if drift.length() < 1e-6 {
        Vec3::ZERO
    } else {
        -drift.normalize() * speed
    }
}

/// The worst slide over the ground in any span, and each frame's slip as a percentage of
/// the ground speed.
fn slide(
    path: &[Vec3],
    spans: &[(usize, usize)],
    ground: Vec3,
    time: &impl Fn(usize) -> f32,
) -> (f32, Vec<f32>) {
    let mut worst = 0.0_f32;
    let mut slips = Vec::new();
    let speed = ground.length();
    for &(start, end) in spans {
        for frame in start + 1..=end {
            let offset = flat(path[frame] - path[start]) + ground * (time(frame) - time(start));
            worst = worst.max(offset.length());
            let dt = time(frame) - time(frame - 1);
            if speed > 1e-3 && dt > 0.0 {
                let step = flat(path[frame] - path[frame - 1]) + ground * dt;
                slips.push(step.length() / dt / speed * 100.0);
            }
        }
    }
    (worst, slips)
}

fn p90(mut values: Vec<f32>) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f32::total_cmp);
    let rank = (values.len() * 9).div_ceil(10);
    Some(values[rank - 1])
}
