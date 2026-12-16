use std::collections::BTreeMap;

use amper_client_core::Error;
use amper_client_core::glam::{Mat4, Quat, Vec3, Vec4};
use gltf::animation::{Interpolation, Property, util::ReadOutputs};

use crate::{AnimSidecar, BoneTrack, Clip, Skin, Track};

pub(super) fn clips<'a>(
    document: &'a gltf::Document,
    skin: Option<&Skin>,
    bone_indices: &BTreeMap<usize, u32>,
    motion_bone: Option<u32>,
    sidecar: &mut AnimSidecar,
    data: impl Fn(usize) -> Option<&'a [u8]> + Clone,
    warnings: &mut Vec<String>,
) -> Result<Vec<Clip>, Error> {
    let mut pending = Vec::<Take>::new();
    for animation in document.animations() {
        let source = animation
            .name()
            .ok_or("glTF animations must have clip names")?;
        // Blender's NLA export can emit disjoint rig/socket channels as Object|Clip.
        let name = source.split_once('|').map_or(source, |(_, clip)| clip);
        if name.is_empty() {
            return Err("empty clip name".into());
        }
        let index = pending
            .iter()
            .position(|take| take.name == name)
            .unwrap_or_else(|| {
                pending.push(Take {
                    name: name.to_owned(),
                    ..Take::default()
                });
                pending.len() - 1
            });
        if let Some(extras) = animation.extras() {
            let extras: serde_json::Value = serde_json::from_str(extras.get())?;
            if let Some(events) = extras.get("events") {
                let events: Vec<crate::Marker> = serde_json::from_value(events.clone())?;
                sidecar
                    .clips
                    .entry(name.to_owned())
                    .or_default()
                    .events
                    .extend(events);
            }
        }
        let take = &mut pending[index];
        for channel in animation.channels() {
            let target = channel.target();
            let Some(&bone) = bone_indices.get(&target.node().index()) else {
                return Err(format!("{source}: channel targets a node outside the rig").into());
            };
            let interpolation = channel.sampler().interpolation();
            let reader = channel.reader(|buffer| data(buffer.index()));
            let times: Vec<_> = reader
                .read_inputs()
                .ok_or("missing animation key times")?
                .collect();
            let end = check_times(&times)?;
            take.duration = take.duration.max(end);
            let output = reader
                .read_outputs()
                .ok_or("missing animation key values")?;
            let track = take.channels.entry(bone).or_default();
            let cubic = interpolation == Interpolation::CubicSpline;
            let rest = skin.ok_or("animation requires a rig")?.bones[bone as usize].rest;
            let (slot, values): (_, Vec<_>) = match output {
                ReadOutputs::Translations(keys) => (
                    &mut track.translation,
                    keys.map(|key| Vec3::from_array(key).extend(0.0)).collect(),
                ),
                ReadOutputs::Rotations(keys) => (
                    &mut track.rotation,
                    keys.into_f32().map(Vec4::from_array).collect(),
                ),
                ReadOutputs::Scales(keys) => {
                    let scales: Vec<_> = keys.map(|v| Vec3::from_array(v).extend(0.0)).collect();
                    check_outputs(&times, &scales, cubic)?;
                    if scales.iter().enumerate().any(|(i, v)| {
                        let expected = if cubic && i % 3 != 1 {
                            Vec3::ZERO
                        } else {
                            rest.scale
                        };
                        !v.truncate().abs_diff_eq(expected, 1e-4)
                    }) {
                        take.ignored_scale = true;
                    }
                    continue;
                }
                ReadOutputs::MorphTargetWeights(_) => {
                    return Err(format!("{source}: morph animation is unsupported").into());
                }
            };
            check_outputs(&times, &values, cubic)?;
            if target.property() == Property::Rotation {
                for key in if cubic { &values[1..] } else { &values }
                    .iter()
                    .step_by(if cubic { 3 } else { 1 })
                {
                    normalise(Quat::from_array(key.to_array()))?;
                }
            }
            if slot
                .replace(Keys {
                    times,
                    values,
                    interpolation,
                })
                .is_some()
            {
                return Err(format!("{source}: duplicate channel on bone {bone}").into());
            }
        }
    }
    for name in sidecar.clips.keys() {
        if pending.iter().all(|take| &take.name != name) {
            return Err(format!("sidecar names missing clip {name}").into());
        }
    }
    pending
        .into_iter()
        .map(|take| {
            let skin = skin.ok_or("animation requires a rig")?;
            let name = take.name.clone();
            if take.ignored_scale {
                warnings.push(format!("{name}: discarded animated scale"));
            }
            let clip = take
                .bake(skin, sidecar, motion_bone)
                .map_err(|err| -> Error { format!("{name}: {err}").into() })?;
            sidecar.validate_events(&name, clip.duration)?;
            for track in &clip.tracks {
                if let Some(Track::Samples(keys)) = &track.rotation
                    && keys[0].dot(keys[1]).abs() < 0.866_025_4
                {
                    let bone = &skin.bones[track.bone as usize].name;
                    warnings.push(format!(
                        "{name}: first rotation step exceeds 60 degrees on {bone}"
                    ));
                    break;
                }
            }
            Ok(clip)
        })
        .collect()
}

#[derive(Default)]
struct Take {
    name: String,
    duration: f32,
    channels: BTreeMap<u32, Channels>,
    ignored_scale: bool,
}

#[derive(Default)]
struct Channels {
    rotation: Option<Keys>,
    translation: Option<Keys>,
}

struct Keys {
    times: Vec<f32>,
    values: Vec<Vec4>,
    interpolation: Interpolation,
}

impl Take {
    fn bake(
        self,
        skin: &Skin,
        sidecar: &mut AnimSidecar,
        motion_bone: Option<u32>,
    ) -> Result<Clip, Error> {
        let fps = sidecar.fps;
        let sample_count =
            ((self.duration * f32::from(fps) - 0.001).ceil().max(0.0) as u32).saturating_add(1);
        if sample_count > 100_000 || sample_count as usize * self.channels.len() > 4_000_000 {
            return Err("animation exceeds the sample limit".into());
        }
        let markers = sidecar.clips.entry(self.name.clone()).or_default();
        if markers.frames == 0 {
            markers.frames = sample_count - 1;
        }
        if markers.frames.abs_diff(sample_count - 1) > 1 {
            return Err("sidecar frame count does not match clip duration".into());
        }

        let times =
            || (0..sample_count).map(|frame| (frame as f32 / f32::from(fps)).min(self.duration));
        let mut tracks = Vec::new();
        let mut travel = Vec3::ZERO;
        for (bone, channels) in self.channels {
            let rest = skin.bones[bone as usize].rest;
            let rotation = if let Some(keys) = channels.rotation {
                let mut previous = rest.rotation;
                let samples = times()
                    .map(|seconds| {
                        let mut q = normalise(Quat::from_array(keys.at(seconds, true).to_array()))?;
                        if previous.dot(q) < 0.0 {
                            q = -q;
                        }
                        previous = q;
                        Ok(q)
                    })
                    .collect::<Result<Vec<_>, Error>>()?;
                compact(samples, rest.rotation, |a, b| a.abs_diff_eq(b, 1e-6))
            } else {
                None
            };
            let translation = if let Some(keys) = channels.translation {
                let mut samples: Vec<_> = times()
                    .map(|seconds| keys.at(seconds, false).truncate())
                    .collect();
                if Some(bone) == motion_bone {
                    travel = strip_motion(skin, bone, &mut samples)?;
                }
                if samples.iter().any(|v| !v.is_finite()) {
                    return Err("non-finite translation sample".into());
                }
                compact(samples, rest.translation, |a, b| a.abs_diff_eq(b, 1e-6))
            } else {
                None
            };
            if rotation.is_some() || translation.is_some() {
                tracks.push(BoneTrack {
                    bone,
                    rotation,
                    translation,
                });
            }
        }
        let root_travel = *markers.root_travel.get_or_insert(travel);
        if markers.looped && root_travel.length_squared() > 1e-8 && self.duration > 0.0 {
            markers
                .cycle_speed
                .get_or_insert(root_travel.length() / self.duration);
        }
        Ok(Clip {
            name: self.name,
            fps,
            duration: self.duration,
            sample_count,
            tracks,
        })
    }
}

fn strip_motion(skin: &Skin, bone: u32, samples: &mut [Vec3]) -> Result<Vec3, Error> {
    let mut basis = Mat4::IDENTITY;
    let mut parent = skin.bones[bone as usize].parent;
    while let Some(bone) = parent {
        let ancestor = &skin.bones[bone as usize];
        basis = ancestor.rest.matrix() * basis;
        parent = ancestor.parent;
    }
    let first = samples[0];
    let inverse = basis.inverse();
    if !inverse.is_finite() {
        return Err("root motion has a singular parent transform".into());
    }
    let mut travel = Vec3::ZERO;
    for sample in samples {
        // The simulation drives ground motion. Keep vertical pose offsets, including jumps.
        travel = basis.transform_vector3(*sample - first);
        travel.y = 0.0;
        *sample -= inverse.transform_vector3(travel);
    }
    Ok(travel)
}

fn compact<T: Copy>(samples: Vec<T>, rest: T, equal: impl Fn(T, T) -> bool) -> Option<Track<T>> {
    let first = samples[0];
    if samples.iter().copied().all(|sample| equal(sample, first)) {
        (!equal(first, rest)).then_some(Track::Constant(first))
    } else {
        Some(Track::Samples(samples))
    }
}

impl Keys {
    fn at(&self, time: f32, rotation: bool) -> Vec4 {
        let right = self.times.partition_point(|&key| key <= time + 1e-6);
        let left = right.saturating_sub(1);
        let cubic = self.interpolation == Interpolation::CubicSpline;
        let value = |index| self.values[if cubic { index * 3 + 1 } else { index }];
        let a = value(left);
        if right == 0 || right == self.times.len() || self.interpolation == Interpolation::Step {
            return a;
        }
        let b = value(right);
        let dt = self.times[right] - self.times[left];
        let t = ((time - self.times[left]) / dt).clamp(0.0, 1.0);
        if cubic {
            let t2 = t * t;
            let t3 = t2 * t;
            return (2.0 * t3 - 3.0 * t2 + 1.0) * a
                + (t3 - 2.0 * t2 + t) * dt * self.values[left * 3 + 2]
                + (-2.0 * t3 + 3.0 * t2) * b
                + (t3 - t2) * dt * self.values[right * 3];
        }
        if rotation {
            let a = Quat::from_array(a.to_array()).normalize();
            let b = Quat::from_array(b.to_array()).normalize();
            return Vec4::from_array(a.slerp(b, t).to_array());
        }
        a.lerp(b, t)
    }
}

fn check_times(times: &[f32]) -> Result<f32, Error> {
    if times.is_empty()
        || times.iter().any(|&time| !time.is_finite() || time < 0.0)
        || times.windows(2).any(|keys| keys[0] >= keys[1])
    {
        return Err("invalid animation key times".into());
    }
    Ok(times[times.len() - 1])
}

fn check_outputs(times: &[f32], values: &[Vec4], cubic: bool) -> Result<(), Error> {
    if times.len().checked_mul(if cubic { 3 } else { 1 }) != Some(values.len())
        || values.iter().any(|v| !v.is_finite())
    {
        return Err("invalid animation key values".into());
    }
    Ok(())
}

pub(super) fn normalise(q: Quat) -> Result<Quat, Error> {
    let length = q.length_squared();
    if length.is_finite() && length > 0.0 {
        Ok(q.normalize())
    } else {
        Err("invalid rotation quaternion".into())
    }
}
