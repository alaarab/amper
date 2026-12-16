//! The canonical humanoid bone set, the automatic mapping of a rig's bones onto it, and the
//! profile file that overrides the automatic mapping.
//!
//! Automatic mapping starts from the bones it can find by name (head, hands, feet, toes and
//! fingers) and walks the hierarchy for the rest: the two bones above a hand are the lower
//! and upper arm, the bone between the upper arm and the spine is the shoulder, the common
//! parent of the legs is the hips, and the bones between the hips and the head are the spine
//! chain. Names alone are ambiguous across conventions (a "leg" is the thigh in one rig and
//! the shin in another), so the hierarchy decides wherever it can.

use std::{collections::BTreeMap, sync::LazyLock};

use crate::{Model, Skin};
use amper_client_core::{Error, glam::Vec3};
use serde::Deserialize;

use super::solve::Globals;

/// One bone of the canonical humanoid.
pub struct Canonical {
    /// Case-sensitive bone name used in profiles and reports.
    pub name: String,
    /// The canonical bone this one hangs from. Missing bones are skipped when walking up.
    pub parent: Option<usize>,
    /// Whether a rig must map this bone to pass validation.
    pub required: bool,
    /// Canonical bones whose head marks this bone's direction. The first one mapped in both
    /// rigs is used; with none, the bone keeps its rest relation to its parent.
    pub tips: Vec<usize>,
}

const SIDES: [&str; 2] = ["l", "r"];
const FINGERS: [&str; 5] = ["thumb", "index", "middle", "ring", "little"];

/// The canonical bones in parent-before-child order.
pub static CANONICAL: LazyLock<Vec<Canonical>> = LazyLock::new(|| {
    // (name, parent, required, tips)
    let mut table: Vec<(String, Option<String>, bool, Vec<String>)> = Vec::new();
    let mut add = |name: String, parent: Option<String>, required: bool, tips: &[String]| {
        table.push((name, parent, required, tips.to_vec()));
    };
    let s = |text: &str| text.to_owned();
    add(s("hips"), None, true, &[s("spine")]);
    add(
        s("spine"),
        Some(s("hips")),
        true,
        &[s("spine_mid"), s("chest"), s("neck"), s("head")],
    );
    add(
        s("spine_mid"),
        Some(s("spine")),
        false,
        &[s("chest"), s("neck"), s("head")],
    );
    add(
        s("chest"),
        Some(s("spine_mid")),
        false,
        &[s("neck"), s("head")],
    );
    add(s("neck"), Some(s("chest")), false, &[s("head")]);
    add(s("head"), Some(s("neck")), true, &[]);
    for side in SIDES {
        let n = |part: &str| format!("{part}_{side}");
        add(n("shoulder"), Some(s("chest")), false, &[n("upper_arm")]);
        add(n("upper_arm"), Some(n("shoulder")), true, &[n("lower_arm")]);
        add(n("lower_arm"), Some(n("upper_arm")), true, &[n("hand")]);
        add(
            n("hand"),
            Some(n("lower_arm")),
            true,
            &[n("middle_1"), n("index_1"), n("ring_1"), n("little_1")],
        );
        add(n("upper_leg"), Some(s("hips")), true, &[n("lower_leg")]);
        add(n("lower_leg"), Some(n("upper_leg")), true, &[n("foot")]);
        add(n("foot"), Some(n("lower_leg")), true, &[n("toes")]);
        add(n("toes"), Some(n("foot")), false, &[]);
    }
    for side in SIDES {
        for finger in FINGERS {
            for segment in 1..=3 {
                let name = format!("{finger}_{segment}_{side}");
                let parent = if segment == 1 {
                    format!("hand_{side}")
                } else {
                    format!("{finger}_{}_{side}", segment - 1)
                };
                let tips = if segment < 3 {
                    vec![format!("{finger}_{}_{side}", segment + 1)]
                } else {
                    Vec::new()
                };
                add(name, Some(parent), false, &tips);
            }
        }
    }
    let index = |name: &str| {
        table
            .iter()
            .position(|(other, ..)| other == name)
            .expect("canonical bone names are unique and complete")
    };
    table
        .iter()
        .map(|(name, parent, required, tips)| Canonical {
            name: name.clone(),
            parent: parent.as_deref().map(index),
            required: *required,
            tips: tips.iter().map(|tip| index(tip)).collect(),
        })
        .collect()
});

/// True for the optional finger bones, which reports list in a summary line.
pub fn is_finger(name: &str) -> bool {
    FINGERS.iter().any(|finger| name.starts_with(finger))
}

/// Returns the zero-based index in [`CANONICAL`] for an exact name match, or `None`.
pub fn canonical(name: &str) -> Option<usize> {
    CANONICAL.iter().position(|bone| bone.name == name)
}

/// How a canonical bone was found in a rig.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Matched by its name.
    Name,
    /// Placed by the hierarchy around bones matched by name.
    Chain,
    /// Given by a profile file.
    Profile,
    /// The rig has no such bone (or a profile says so).
    Missing,
}

impl Found {
    /// Returns the lowercase mapping method for reports, or `-` for a missing bone.
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Chain => "chain",
            Self::Profile => "profile",
            Self::Missing => "-",
        }
    }
}

/// A rig's bone for each canonical bone, in [`CANONICAL`] order.
#[derive(Clone, Debug, PartialEq)]
pub struct BoneMap {
    /// Zero-based rig bone indices, with `None` for unmapped canonical bones.
    pub bones: Vec<Option<u32>>,
    /// How each canonical bone was matched, in the same order as `bones`.
    pub found: Vec<Found>,
    /// Why automatic mapping could not place a bone, or which of two it chose, for the report.
    pub notes: Vec<String>,
    /// Canonical bones that two rig bones match equally well, with nothing in the rig to tell
    /// them apart; an error unless a profile maps them.
    pub ambiguous: Vec<(usize, String)>,
    /// Why nothing in the rest pose could show whether left and right are named the right way
    /// round, when nothing could.
    pub sides_unchecked: Option<String>,
}

impl BoneMap {
    /// Returns the rig bone index for a canonical index, or `None` if unmapped.
    ///
    /// # Panics
    ///
    /// Panics if `canonical` is outside `0..self.bones.len()`.
    pub fn get(&self, canonical: usize) -> Option<u32> {
        self.bones[canonical]
    }

    /// The canonical bone a rig bone stands for.
    pub fn canonical_of(&self, bone: u32) -> Option<usize> {
        self.bones.iter().position(|&mapped| mapped == Some(bone))
    }
}

/// A bone-map profile file: `{"bones": {"hips": "pelvis", "toes_l": null}}`. A name maps the
/// canonical bone to that rig bone; `null` says the rig has none. Canonical bones the file
/// leaves out keep the automatic mapping.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFile {
    /// Overrides by canonical name, with `None` explicitly removing a match.
    #[serde(deserialize_with = "unique_keys")]
    pub bones: BTreeMap<String, Option<String>>,
}

/// The `bones` map, refusing a canonical bone named twice: JSON readers keep only the last
/// value, so a profile edited by hand could otherwise lose an entry without a word.
fn unique_keys<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, Option<String>>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, Option<String>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a map from canonical bone names to rig bone names or null")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut bones = BTreeMap::new();
            while let Some((key, value)) = map.next_entry::<String, Option<String>>()? {
                if bones.contains_key(&key) {
                    return Err(serde::de::Error::custom(format!("{key} appears twice")));
                }
                bones.insert(key, value);
            }
            Ok(bones)
        }
    }
    deserializer.deserialize_map(Unique)
}

impl ProfileFile {
    /// Parses a JSON profile, leaving bone name checks to rig mapping.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed JSON, invalid profile structure, unknown
    /// top-level fields or duplicate bone keys.
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        Ok(serde_json::from_slice(bytes)?)
    }
}

/// Each bone's total skin weight over the model's skinned vertices, in whole vertices (a
/// vertex fully on the bone adds 1), by bone index; `None` when the model has no skinned
/// vertex to tell by (a clips-only pack, say).
pub fn skin_weights(model: &Model) -> Option<Vec<f32>> {
    let skin = model.skin.as_ref()?;
    let mut weights = vec![0.0; skin.bones.len()];
    let mut any = false;
    for mesh in model.meshes.iter().filter(|mesh| mesh.skinned) {
        for vertex in mesh
            .primitives
            .iter()
            .flat_map(|primitive| &primitive.vertices)
        {
            for (joint, weight) in vertex.joints.iter().zip(vertex.weights) {
                if weight > 0
                    && let Some(joint) = skin.joints.get(usize::from(*joint))
                    && let Some(total) = weights.get_mut(joint.bone as usize)
                {
                    *total += f32::from(weight) / 255.0;
                    any = true;
                }
            }
        }
    }
    any.then_some(weights)
}

/// A bone skins the mesh when it carries at least one whole vertex's weight in total: a stray
/// vertex or two at a sliver of weight is export noise, not skinning.
const SKINS: f32 = 1.0;

/// One of two bones that match a canonical bone carries the skin over the other only when the
/// other's total weight is under this share of its own.
const SKIN_SHARE: f32 = 0.1;

/// How a rig's left and right are checked.
#[derive(Clone, Copy, Debug)]
pub struct Sides<'a> {
    /// The person says the rig's left and right are right as named (a creature whose knees bend
    /// backward, say): legs that look mirrored are a note, not an error.
    pub as_named: bool,
    /// The option that says so, for the error to name.
    pub option: &'a str,
}

/// Where the errors about a mapping send the person for a profile to edit.
const WRITE_PROFILE: &str =
    "amper retarget map MODEL --write-profile FILE writes the automatic mapping to start from";

/// A rig mapped onto the canonical humanoid, with what keeps the mapping from being used.
pub struct Mapped {
    /// Bone assignments, which may be incomplete when `unsettled` lists mapping issues.
    pub map: BoneMap,
    /// Bones the mapping could not tell apart, required bones it could not find, and left and
    /// right swapped. [`map_rig`] refuses a rig with any; `retarget map` still writes the
    /// mapping as a profile to edit.
    pub unsettled: Vec<String>,
}

/// Maps a rig automatically, applies an optional profile on top and checks the result.
/// `weights` gives each bone's skin weight, when the model shows it; it settles which of two
/// bones that match one canonical bone equally well is used.
pub fn map_rig(
    skin: &Skin,
    weights: Option<&[f32]>,
    profile: Option<&ProfileFile>,
    sides: Sides<'_>,
) -> Result<BoneMap, Error> {
    let mapped = resolve(skin, weights, profile, sides)?;
    if mapped.unsettled.is_empty() {
        Ok(mapped.map)
    } else {
        Err(mapped.unsettled.join("\n").into())
    }
}

/// [`map_rig`] without refusing what is unsettled. A profile that names something the rig
/// does not have, or maps a chain out of order, is still an error.
pub fn resolve(
    skin: &Skin,
    weights: Option<&[f32]>,
    profile: Option<&ProfileFile>,
    sides: Sides<'_>,
) -> Result<Mapped, Error> {
    let mut map = auto_map(skin, weights)?;
    let mut unsettled: Vec<String> = map
        .ambiguous
        .iter()
        .filter(|(index, _)| {
            profile.is_none_or(|profile| !profile.bones.contains_key(&CANONICAL[*index].name))
        })
        .map(|(_, message)| message.clone())
        .collect();
    if let Some(profile) = profile {
        for (name, bone) in &profile.bones {
            let Some(index) = canonical(name) else {
                return Err(format!(
                    "profile names unknown canonical bone {name:?}; canonical bones are {}",
                    CANONICAL
                        .iter()
                        .map(|bone| bone.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
                .into());
            };
            map.bones[index] = match bone {
                Some(bone) => Some(match named(skin, bone).as_slice() {
                    [] => {
                        return Err(format!(
                            "profile maps {name} to {bone:?}, which the rig does not have"
                        )
                        .into());
                    }
                    [only] => *only,
                    several => {
                        return Err(format!(
                            "profile maps {name} to {bone:?}, but {} rig bones have that name; \
                             give them different names in the model",
                            several.len()
                        )
                        .into());
                    }
                }),
                None => None,
            };
            map.found[index] = if bone.is_some() {
                Found::Profile
            } else {
                Found::Missing
            };
        }
    }
    let missing: Vec<_> = CANONICAL
        .iter()
        .zip(&map.bones)
        .filter(|(bone, mapped)| bone.required && mapped.is_none())
        .map(|(bone, _)| bone.name.as_str())
        .collect();
    if !missing.is_empty() {
        let mut message = format!(
            "rig is missing required bones: {}. Map them in a profile file",
            missing.join(", ")
        );
        for note in &map.notes {
            message.push_str("\n  ");
            message.push_str(note);
        }
        unsettled.push(message);
    }
    validate(skin, &map)?;
    let rest = Globals::rest(skin);
    if let Some(error) = arms_against_legs(skin, &map, &rest) {
        unsettled.push(error);
    }
    match legs_handedness(skin, &map, &rest) {
        Handedness::Agrees => {}
        Handedness::Unchecked(reason) if sides.as_named => map.notes.push(format!(
            "left and right taken as named ({}); the rest pose could not show them: {reason}",
            sides.option
        )),
        Handedness::Unchecked(reason) => {
            map.notes.push(format!("handedness not checked: {reason}"));
            map.sides_unchecked = Some(reason);
        }
        Handedness::Swapped(error) if sides.as_named => map.notes.push(format!(
            "left and right taken as named ({}), though {error}",
            sides.option
        )),
        Handedness::Swapped(error) => unsettled.push(format!(
            "left and right are swapped: {error}. Fix the bone names, or map every left and right \
             bone the other way round in a profile file ({WRITE_PROFILE}). If the rig is right as \
             named (a creature whose knees bend backward, say), pass {}",
            sides.option
        )),
    }
    Ok(Mapped { map, unsettled })
}

/// The knees alone show which way a rig faces only when they sit at least this share of the
/// leg's length off the line from hip to ankle at rest: a bend of about 11° at the knee. A
/// slightly bent or overstraightened knee is a few millimetres either way.
const CLEAR_KNEE: f32 = 0.05;

/// What a rig's rest pose says about which side its left legs are on.
enum Handedness {
    /// The toes, or a clear knee bend, point the way the names say the rig faces.
    Agrees,
    /// Nothing in the rest pose shows it clearly, and why.
    Unchecked(String),
    /// They point the other way, and what shows it.
    Swapped(String),
}

/// Checks that the legs mapped as left are on the rig's left. With +Y up, the direction from
/// the right thigh to the left thigh, crossed with up, is the way the names say the rig faces;
/// its toes, or without toes clearly bent knees, must point the same way. A rig whose left and
/// right are swapped in its names or its profile would otherwise retarget as if turned half
/// round, and walk backward with its limbs mirrored.
fn legs_handedness(skin: &Skin, map: &BoneMap, rest: &Globals) -> Handedness {
    let bone = |name: &str| map.get(canonical(name).expect("canonical bone"));
    let at = |name: &str| bone(name).map(|bone| rest.position(bone));
    let name_of = |canonical: &str| {
        bone(canonical).map_or_else(String::new, |bone| skin.bones[bone as usize].name.clone())
    };
    let (Some(left), Some(right)) = (at("upper_leg_l"), at("upper_leg_r")) else {
        return Handedness::Unchecked("the rig has no thighs mapped".into());
    };
    let forward = flat(left - right).cross(Vec3::Y);
    let mut leg = 0.0;
    let mut toes = Vec3::ZERO;
    let mut knees = Vec3::ZERO;
    let mut has_toes = true;
    for side in ["l", "r"] {
        let (Some(hip), Some(knee), Some(ankle)) = (
            at(&format!("upper_leg_{side}")),
            at(&format!("lower_leg_{side}")),
            at(&format!("foot_{side}")),
        ) else {
            return Handedness::Unchecked("the rig has no whole legs mapped".into());
        };
        leg += 0.5 * (hip.distance(knee) + knee.distance(ankle));
        // How far the knee sits off the line from hip to ankle: forward for a bent knee.
        let line = ankle - hip;
        let along = (knee - hip).dot(line) / line.length_squared().max(1e-12);
        knees += flat(knee - (hip + line * along));
        match at(&format!("toes_{side}")) {
            Some(tip) => toes += flat(tip - ankle),
            None => has_toes = false,
        }
    }
    if forward.length() < 1e-3 * leg {
        return Handedness::Unchecked("the thighs sit one above the other at rest".into());
    }
    let forward = forward.normalize();
    // Both knees' offsets are summed, so half the sum is one knee's.
    let knee_share = 0.5 * knees.length() / leg;
    let (cue, what) = if has_toes && toes.length() > 0.02 * leg {
        (toes, "toes point")
    } else if knee_share >= CLEAR_KNEE {
        (knees, "knees bend")
    } else if has_toes {
        return Handedness::Unchecked("the toes and knees point nowhere clear at rest".into());
    } else if knee_share < 0.01 {
        return Handedness::Unchecked("no toes, and the knees are straight at rest".into());
    } else {
        return Handedness::Unchecked(format!(
            "no toes, and the knees sit only {:.1}% of the leg's length off straight at rest \
             (it takes {:.0}% to tell a bend)",
            knee_share * 100.0,
            CLEAR_KNEE * 100.0
        ));
    };
    let cosine = cue.normalize().dot(forward);
    if cosine < -0.5 {
        return Handedness::Swapped(format!(
            "{} (upper_leg_l) is on the rig's right side, judged by the way its {what}",
            name_of("upper_leg_l")
        ));
    }
    if cosine < 0.5 {
        return Handedness::Unchecked(format!("the {what} sideways at rest"));
    }
    Handedness::Agrees
}

/// The arms must be on the same sides as the legs. This needs no cue to which way the rig
/// faces, so it holds for every rig with thighs apart.
fn arms_against_legs(skin: &Skin, map: &BoneMap, rest: &Globals) -> Option<String> {
    let bone = |name: &str| map.get(canonical(name).expect("canonical bone"));
    let at = |name: &str| bone(name).map(|bone| rest.position(bone));
    let name_of =
        |canonical: &str| bone(canonical).map(|bone| skin.bones[bone as usize].name.clone());
    let lateral = flat(at("upper_leg_l")? - at("upper_leg_r")?);
    let arms = flat(at("upper_arm_l")? - at("upper_arm_r")?);
    (arms.dot(lateral) < 0.0).then(|| {
        format!(
            "left and right are swapped in the arms: {} (upper_arm_l) is on the side of {} \
             (upper_leg_r). Fix the bone names, or map the arms the other way round in a profile \
             file ({WRITE_PROFILE})",
            name_of("upper_arm_l").unwrap_or_default(),
            name_of("upper_leg_r").unwrap_or_default()
        )
    })
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

/// Every bone called `name`. glTF lets two bones share a name, so this can be more than one.
pub fn named(skin: &Skin, name: &str) -> Vec<u32> {
    (0..skin.bones.len() as u32)
        .filter(|&bone| skin.bones[bone as usize].name == name)
        .collect()
}

/// Checks a mapping that a profile may have changed: no rig bone stands for two canonical
/// bones, and each bone hangs below its canonical parent.
fn validate(skin: &Skin, map: &BoneMap) -> Result<(), Error> {
    let mut seen = BTreeMap::new();
    for (index, bone) in map.bones.iter().enumerate() {
        if let Some(bone) = bone
            && let Some(first) = seen.insert(*bone, index)
        {
            return Err(format!(
                "rig bone {} is mapped to both {} and {}",
                skin.bones[*bone as usize].name, CANONICAL[first].name, CANONICAL[index].name
            )
            .into());
        }
    }
    for (index, bone) in map.bones.iter().enumerate() {
        let Some(bone) = *bone else { continue };
        let mut parent = CANONICAL[index].parent;
        while let Some(above) = parent {
            if let Some(ancestor) = map.bones[above] {
                if !is_ancestor(skin, ancestor, bone) {
                    // Automatic mapping walks a chain from one bone, so a profile that moves
                    // that bone alone leaves the rest of the chain on the old one.
                    let only = |mapped: usize, left: usize| {
                        map.found[mapped] == Found::Profile
                            && matches!(map.found[left], Found::Name | Found::Chain)
                    };
                    let hint = [(index, above), (above, index)]
                        .into_iter()
                        .find(|&(mapped, left)| only(mapped, left))
                        .map_or_else(String::new, |(mapped, left)| {
                            format!(
                                ". The profile maps {} but leaves {} to the automatic mapping, \
                                 which found it from another bone: map the whole chain in the \
                                 profile",
                                CANONICAL[mapped].name, CANONICAL[left].name
                            )
                        });
                    return Err(format!(
                        "{} ({}) is not below {} ({}) in the rig{hint}",
                        CANONICAL[index].name,
                        skin.bones[bone as usize].name,
                        CANONICAL[above].name,
                        skin.bones[ancestor as usize].name
                    )
                    .into());
                }
                break;
            }
            parent = CANONICAL[above].parent;
        }
    }
    Ok(())
}

/// True when `ancestor` is a strict ancestor of `bone`.
pub fn is_ancestor(skin: &Skin, ancestor: u32, bone: u32) -> bool {
    let mut next = skin.bones[bone as usize].parent;
    while let Some(parent) = next {
        if parent == ancestor {
            return true;
        }
        next = skin.bones[parent as usize].parent;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

/// A bone name split into lower-case words, with its side and helper status.
struct Name {
    /// Words other than side markers and exporter prefixes, digits included.
    words: Vec<String>,
    /// The words without digits, joined: `forearm` for both `forearm.L` and `forearm.L.001`.
    stem: String,
    side: Option<Side>,
    /// IK targets, twist and roll helpers, end bones and sockets are never mapped.
    helper: bool,
}

const PREFIXES: &[&str] = &[
    "mixamorig",
    "def",
    "org",
    "bip",
    "bip01",
    "jnt",
    "bn",
    "b",
    "j",
    "bone",
    "sk",
];
const HELPERS: &[&str] = &[
    "ik",
    "fk",
    "pole",
    "target",
    "ctrl",
    "ctl",
    "mch",
    "twist",
    "roll",
    "end",
    "nub",
    "tip",
    "socket",
    "helper",
    "ref",
    "null",
    "metacarpal",
    "meta",
    "carpal",
];
const FINGER_WORDS: &[&str] = &[
    "thumb", "index", "pointer", "middle", "ring", "pinky", "pinkie", "little", "finger",
];

impl Name {
    fn new(name: &str) -> Self {
        let mut side = None;
        let mut sides = 0;
        let mut words = Vec::new();
        for word in split(name) {
            let found = match word.as_str() {
                "l" | "left" => Some(Side::Left),
                "r" | "right" => Some(Side::Right),
                _ => None,
            };
            if let Some(found) = found {
                if side != Some(found) {
                    sides += 1;
                }
                side = Some(found);
            } else if !PREFIXES.contains(&word.as_str()) {
                words.push(word);
            }
        }
        let helper = words.iter().any(|word| HELPERS.contains(&word.as_str()))
            || name.starts_with("socket_");
        let stem = words
            .iter()
            .filter(|word| !word.chars().all(|c| c.is_ascii_digit()))
            .map(String::as_str)
            .collect::<String>();
        Self {
            words,
            stem,
            side: if sides == 1 { side } else { None },
            helper,
        }
    }

    fn has(&self, word: &str) -> bool {
        self.words.iter().any(|w| w == word)
    }

    fn has_any(&self, words: &[&str]) -> bool {
        words.iter().any(|word| self.has(word))
    }

    fn finger(&self) -> Option<usize> {
        let words: [&[&str]; 5] = [
            &["thumb"],
            &["index", "pointer"],
            &["middle"],
            &["ring"],
            &["pinky", "pinkie", "little"],
        ];
        words.iter().position(|names| self.has_any(names))
    }
}

/// Splits `mixamorig:LeftUpLeg`, `upper_arm.L.001` and `spine_01` into lower-case words.
fn split(name: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut previous: Option<char> = None;
    for c in name.chars() {
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            previous = None;
            continue;
        }
        if let Some(p) = previous {
            let boundary = (p.is_lowercase() && c.is_uppercase())
                || (p.is_alphabetic() && c.is_ascii_digit())
                || (p.is_ascii_digit() && c.is_alphabetic());
            if boundary && !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        }
        current.extend(c.to_lowercase());
        previous = Some(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

struct Rig<'a> {
    skin: &'a Skin,
    names: Vec<Name>,
    depth: Vec<usize>,
    weights: Option<&'a [f32]>,
}

impl<'a> Rig<'a> {
    fn new(skin: &'a Skin, weights: Option<&'a [f32]>) -> Self {
        let mut depth = Vec::with_capacity(skin.bones.len());
        for bone in &skin.bones {
            let d = bone
                .parent
                .and_then(|parent| depth.get(parent as usize).copied())
                .map_or(0, |d: usize| d + 1);
            depth.push(d);
        }
        Self {
            skin,
            names: skin
                .bones
                .iter()
                .map(|bone| Name::new(&bone.name))
                .collect(),
            depth,
            weights: weights.filter(|weights| weights.len() == skin.bones.len()),
        }
    }

    fn parent(&self, bone: u32) -> Option<u32> {
        self.skin.bones[bone as usize].parent
    }

    /// The bone for canonical bone `slot` among those matching `matches`: the ones with the
    /// fewest words, settled by [`Rig::choose`].
    fn find(&self, slot: &str, map: &mut BoneMap, matches: impl Fn(&Name) -> bool) -> Option<u32> {
        let found: Vec<u32> = (0..self.names.len() as u32)
            .filter(|&bone| {
                let name = &self.names[bone as usize];
                !name.helper && matches(name)
            })
            .collect();
        let fewest = found
            .iter()
            .map(|&bone| self.names[bone as usize].words.len())
            .min()?;
        let best = found
            .into_iter()
            .filter(|&bone| self.names[bone as usize].words.len() == fewest)
            .collect();
        self.choose(slot, best, map)
    }

    /// One of several bones that match canonical bone `slot` equally well by name. A bone
    /// that carries the skin beats one that carries under a tenth as much. Otherwise a bone
    /// higher in the hierarchy wins, with a note, unless the two best sit at the same depth or
    /// have the same name but for prefixes (`DEF-hand.L` and `ORG-hand.L`): then nothing tells
    /// them apart, and the slot is recorded as ambiguous. The first is still used so the rest
    /// of the hierarchy can be walked.
    fn choose(&self, slot: &str, mut candidates: Vec<u32>, map: &mut BoneMap) -> Option<u32> {
        candidates.sort_by_key(|&bone| (self.depth[bone as usize], bone));
        let first = *candidates.first()?;
        if candidates.len() == 1 {
            return Some(first);
        }
        let name = |bone: u32| self.skin.bones[bone as usize].name.as_str();
        let others = |chosen: u32, among: &[u32]| {
            among
                .iter()
                .filter(|&&bone| bone != chosen)
                .map(|&bone| name(bone))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut reason = " (the model has no skinned mesh to show which deforms)";
        if let Some(weights) = self.weights {
            let weight = |bone: u32| weights[bone as usize];
            let heaviest = candidates
                .iter()
                .map(|&bone| weight(bone))
                .fold(0.0, f32::max);
            let skinning: Vec<u32> = candidates
                .iter()
                .copied()
                .filter(|&bone| weight(bone) >= SKINS && weight(bone) >= SKIN_SHARE * heaviest)
                .collect();
            match skinning.as_slice() {
                [only] => {
                    let rest = candidates
                        .iter()
                        .filter(|&&bone| bone != *only)
                        .map(|&bone| weight(bone))
                        .fold(0.0, f32::max);
                    map.notes.push(if rest > 0.0 {
                        format!(
                            "{slot}: chose {}, which carries the skin weight, over {} (at most \
                             {:.1}% as much)",
                            name(*only),
                            others(*only, &candidates),
                            rest / weight(*only) * 100.0
                        )
                    } else {
                        format!(
                            "{slot}: chose {}, which skins vertices, over {}",
                            name(*only),
                            others(*only, &candidates)
                        )
                    });
                    return Some(*only);
                }
                [] => reason = " (neither carries one whole vertex's skin weight)",
                _ => {
                    reason = " (both skin vertices)";
                    candidates = skinning;
                }
            }
        }
        let (first, second) = (candidates[0], candidates[1]);
        let index = canonical(slot).expect("canonical bone");
        if name(first) == name(second) {
            map.ambiguous.push((
                index,
                format!(
                    "{slot}: two bones are named {}{reason}, and a profile names bones, so it \
                     cannot pick one: rename one of them in the model",
                    name(first)
                ),
            ));
        } else if self.depth[first as usize] == self.depth[second as usize]
            || self.names[first as usize].words == self.names[second as usize].words
        {
            let walked = walked_from(slot);
            let chain = if walked.is_empty() {
                String::new()
            } else {
                format!(
                    " and the bones the mapping found from it ({})",
                    walked.join(", ")
                )
            };
            map.ambiguous.push((
                index,
                format!(
                    "{slot}: {} and {} both match and nothing in the rig tells them apart{reason}. \
                     Map {slot}{chain} in a profile file; {WRITE_PROFILE}",
                    name(first),
                    name(second)
                ),
            ));
        } else {
            map.notes.push(format!(
                "{slot}: chose {}, higher in the hierarchy, over {}",
                name(first),
                others(first, &candidates)
            ));
        }
        Some(first)
    }

    /// The highest bone of `bone`'s segment: `forearm.L` for `forearm.L.001`.
    fn segment_top(&self, bone: u32) -> u32 {
        let mut top = bone;
        while let Some(parent) = self.parent(top) {
            let (child, above) = (&self.names[top as usize], &self.names[parent as usize]);
            if child.stem.is_empty() || child.stem != above.stem || child.side != above.side {
                break;
            }
            top = parent;
        }
        top
    }

    /// The next segment up the chain from `bone`, skipping twist and other helper bones.
    fn up(&self, bone: u32) -> Option<u32> {
        let mut parent = self.parent(self.segment_top(bone))?;
        while self.names[parent as usize].helper {
            parent = self.parent(parent)?;
        }
        Some(self.segment_top(parent))
    }

    fn ancestors(&self, bone: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut next = self.parent(bone);
        while let Some(parent) = next {
            out.push(parent);
            next = self.parent(parent);
        }
        out
    }
}

/// The canonical bones automatic mapping places by walking the hierarchy from `slot`: a
/// profile that maps `slot` to another bone must map these too.
fn walked_from(slot: &str) -> Vec<String> {
    let sided =
        |parts: &[&str], side: &str| parts.iter().map(|part| format!("{part}_{side}")).collect();
    if let Some(side) = slot.strip_prefix("hand_") {
        return sided(&["lower_arm", "upper_arm", "shoulder"], side);
    }
    if let Some(side) = slot.strip_prefix("foot_") {
        return sided(&["lower_leg", "upper_leg", "toes"], side);
    }
    let names: &[&str] = match slot {
        "head" => &["neck", "chest", "spine_mid", "spine"],
        "hips" => &["spine", "spine_mid", "chest", "neck"],
        _ => &[],
    };
    names.iter().map(|&name| name.to_owned()).collect()
}

/// Maps a rig by names and hierarchy. Bones it cannot place are left unmapped with a note;
/// [`map_rig`] turns a missing required bone into an error.
pub fn auto_map(skin: &Skin, weights: Option<&[f32]>) -> Result<BoneMap, Error> {
    let rig = Rig::new(skin, weights);
    let mut map = BoneMap {
        bones: vec![None; CANONICAL.len()],
        found: vec![Found::Missing; CANONICAL.len()],
        notes: Vec::new(),
        ambiguous: Vec::new(),
        sides_unchecked: None,
    };
    let set = |map: &mut BoneMap, name: &str, bone: Option<u32>, found: Found| {
        let index = canonical(name).expect("canonical bone");
        map.bones[index] = bone;
        map.found[index] = if bone.is_some() {
            found
        } else {
            Found::Missing
        };
    };
    let sided = |side: usize| if side == 0 { Side::Left } else { Side::Right };

    let head = rig.find("head", &mut map, |name| {
        name.side.is_none() && name.has("head")
    });
    set(&mut map, "head", head, Found::Name);
    if head.is_none() {
        map.notes.push("head: no bone named head".into());
    }
    let mut hands = [None; 2];
    let mut upper_legs = [None; 2];
    for (index, side) in SIDES.iter().enumerate() {
        let hand = rig.find(&format!("hand_{side}"), &mut map, |name| {
            name.side == Some(sided(index))
                && name.has_any(&["hand", "wrist"])
                && !name.has_any(FINGER_WORDS)
        });
        hands[index] = hand;
        set(&mut map, &format!("hand_{side}"), hand, Found::Name);
        if hand.is_none() {
            map.notes
                .push(format!("hand_{side}: no {side} bone named hand or wrist"));
        }
        let foot = rig.find(&format!("foot_{side}"), &mut map, |name| {
            name.side == Some(sided(index))
                && name.has_any(&["foot", "ankle"])
                && !name.has_any(&["toe", "toes", "ball", "toebase"])
        });
        set(&mut map, &format!("foot_{side}"), foot, Found::Name);
        let Some(foot) = foot else {
            map.notes
                .push(format!("foot_{side}: no {side} bone named foot or ankle"));
            continue;
        };
        let lower = rig.up(foot);
        let upper = lower.and_then(|lower| rig.up(lower));
        set(&mut map, &format!("lower_leg_{side}"), lower, Found::Chain);
        set(&mut map, &format!("upper_leg_{side}"), upper, Found::Chain);
        upper_legs[index] = upper;
        let toes: Vec<u32> = (0..skin.bones.len() as u32)
            .filter(|&bone| rig.parent(bone) == Some(foot))
            .filter(|&bone| {
                let name = &rig.names[bone as usize];
                !name.helper && name.has_any(&["toe", "toes", "ball", "toebase"])
            })
            .collect();
        let fewest = toes
            .iter()
            .map(|&bone| rig.names[bone as usize].words.len())
            .min();
        let toes = rig.choose(
            &format!("toes_{side}"),
            toes.into_iter()
                .filter(|&bone| Some(rig.names[bone as usize].words.len()) == fewest)
                .collect(),
            &mut map,
        );
        set(&mut map, &format!("toes_{side}"), toes, Found::Name);
    }

    // The hips are the common parent of the legs, or failing that a bone named hips or pelvis,
    // as long as the spine and head hang from them too.
    let hips = match upper_legs {
        [Some(left), Some(right)] => {
            let left_up = rig.ancestors(left);
            rig.ancestors(right)
                .into_iter()
                .find(|bone| left_up.contains(bone))
        }
        _ => None,
    };
    let above_head = |bone: u32| head.is_some_and(|head| is_ancestor(skin, bone, head));
    let (hips, hips_found) = match hips.filter(|&hips| above_head(hips)) {
        Some(hips) => (Some(hips), Found::Chain),
        None => (
            rig.find("hips", &mut map, |name| {
                name.side.is_none() && name.has_any(&["hips", "hip", "pelvis"])
            })
            .filter(|&hips| above_head(hips)),
            Found::Name,
        ),
    };
    set(&mut map, "hips", hips, hips_found);
    let (Some(hips), Some(head)) = (hips, head) else {
        map.notes
            .push("hips: no common parent of both legs above the head".into());
        return Ok(map);
    };

    // The spine chain: every bone strictly between the hips and the head.
    let mut path: Vec<u32> = rig
        .ancestors(head)
        .into_iter()
        .take_while(|&bone| bone != hips)
        .collect();
    path.reverse();
    let neck = path
        .iter()
        .position(|&bone| rig.names[bone as usize].stem.contains("neck"));
    set(&mut map, "neck", neck.map(|at| path[at]), Found::Name);
    let spine: &[u32] = &path[..neck.unwrap_or(path.len())];
    if spine.is_empty() {
        map.notes
            .push("spine: no bone between the hips and the neck or head".into());
        return Ok(map);
    }
    set(&mut map, "spine", Some(spine[0]), Found::Chain);

    // The arms: the two segments above each hand, and a shoulder when one more bone sits
    // between the upper arm and the spine.
    let on_spine = |bone: u32| bone == hips || path.contains(&bone);
    let mut chest = None;
    for (index, side) in SIDES.iter().enumerate() {
        let Some(hand) = hands[index] else { continue };
        let lower = rig.up(hand).filter(|&bone| !on_spine(bone));
        let upper = lower
            .and_then(|lower| rig.up(lower))
            .filter(|&bone| !on_spine(bone));
        if upper.is_none() {
            map.notes.push(format!(
                "upper_arm_{side}: the chain above {} reaches the spine before two arm segments",
                skin.bones[hand as usize].name
            ));
        }
        set(&mut map, &format!("lower_arm_{side}"), lower, Found::Chain);
        set(&mut map, &format!("upper_arm_{side}"), upper, Found::Chain);
        let Some(upper) = upper else { continue };
        let attach = rig
            .ancestors(upper)
            .into_iter()
            .find(|&bone| on_spine(bone));
        let shoulder = rig
            .up(upper)
            .filter(|&bone| !on_spine(bone) && attach.is_some_and(|a| is_ancestor(skin, a, bone)));
        set(
            &mut map,
            &format!("shoulder_{side}"),
            shoulder,
            Found::Chain,
        );
        if let Some(attach) = attach.filter(|&a| spine.contains(&a)) {
            let at = spine.iter().position(|&bone| bone == attach);
            let current = chest.and_then(|c| spine.iter().position(|&bone| bone == c));
            if at > current {
                chest = Some(attach);
            }
        }
    }
    // Without arms on the spine, the top spine bone is the chest.
    let chest = chest.or_else(|| spine.last().copied().filter(|_| spine.len() > 1));
    let chest = chest.filter(|&chest| chest != spine[0]);
    set(&mut map, "chest", chest, Found::Chain);
    if let Some(chest) = chest {
        let at = spine
            .iter()
            .position(|&bone| bone == chest)
            .expect("chest is on the spine");
        let between = &spine[1..at];
        let middle = between.get(between.len() / 2).copied();
        set(&mut map, "spine_mid", middle, Found::Chain);
    }

    // Fingers: the first three bones under each hand named for a finger.
    for (index, side) in SIDES.iter().enumerate() {
        let Some(hand) = hands[index] else { continue };
        for (finger, label) in FINGERS.iter().enumerate() {
            let mut segments: Vec<u32> = (0..skin.bones.len() as u32)
                .filter(|&bone| {
                    let name = &rig.names[bone as usize];
                    !name.helper && name.finger() == Some(finger) && is_ancestor(skin, hand, bone)
                })
                .collect();
            segments.sort_by_key(|&bone| (rig.depth[bone as usize], bone));
            let mut depths: Vec<usize> = segments
                .iter()
                .map(|&bone| rig.depth[bone as usize])
                .collect();
            depths.dedup();
            for (segment, depth) in depths.into_iter().take(3).enumerate() {
                let slot = format!("{label}_{}_{side}", segment + 1);
                let level = segments
                    .iter()
                    .copied()
                    .filter(|&bone| rig.depth[bone as usize] == depth)
                    .collect();
                let bone = rig.choose(&slot, level, &mut map);
                set(&mut map, &slot, bone, Found::Name);
            }
        }
    }
    Ok(map)
}

/// The full mapping as a profile file a person can edit, in canonical order.
pub fn profile_json(skin: &Skin, map: &BoneMap) -> Result<String, Error> {
    let mut out = String::from("{\n  \"bones\": {\n");
    for (index, bone) in CANONICAL.iter().enumerate() {
        let value = match map.bones[index] {
            Some(mapped) => serde_json::to_string(&skin.bones[mapped as usize].name)?,
            None => "null".to_owned(),
        };
        let comma = if index + 1 < CANONICAL.len() { "," } else { "" };
        out.push_str(&format!("    \"{}\": {value}{comma}\n", bone.name));
    }
    out.push_str("  }\n}\n");
    Ok(out)
}
