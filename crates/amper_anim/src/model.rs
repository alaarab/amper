use amper_assets::{Model as AssetModel, Track};
use amper_client_core::{Error, IdMap};
use glam::{Mat4, Quat, Vec3};
use std::sync::OnceLock;

use crate::{
    Clip, ClipId, MarkerId, Pose, Skeleton, SocketId,
    feet::{Feet, point},
    pose::{masked_out, rotation_delta, sample_frames, sample_time, shortest},
};

pub(crate) struct Model {
    pub skeleton: Skeleton,
    pub clips: Vec<Take>,
    clip_names: IdMap<String, ClipId>,
    clip_slots: Vec<Option<usize>>,
    pub feet: Option<Feet>,
    pub socket_ids: Vec<(SocketId, usize)>,
    mirror: Vec<(usize, Quat)>,
    markers: IdMap<String, MarkerId>,
    /// The markers this model was built from, kept to recognise an unchanged reload.
    pub(crate) sidecar: amper_assets::AnimSidecar,
}

pub(crate) struct Take {
    pub id: ClipId,
    pub clip: Clip,
    pub reference: Pose,
    pub looped: bool,
    pub speed: f32,
    pub events: Vec<(f64, MarkerId)>,
    pub seconds: f64,
    pub phase: Option<f32>,
    contacts: Vec<FootIntervals>,
    /// The toes a rig with feet first played the take with, and the lowest point each reaches.
    /// Doing it for every clip was most of the work of registering a model.
    floor: OnceLock<([usize; 2], [f32; 2])>,
    track_slots: Vec<TrackSlots>,
    pub strike: Option<[f32; 2]>,
}

struct FootIntervals {
    ankle: usize,
    spans: Vec<[f32; 2]>,
}

#[derive(Clone, Copy, Default)]
struct TrackSlots {
    translation: Option<usize>,
    rotation: Option<usize>,
}

impl Take {
    pub(crate) fn root_tracks(&self) -> (Option<&Track<Vec3>>, Option<&Track<Quat>>) {
        let slots = self.track_slots[0];
        let tracks = &self.clip.tracks;
        (
            slots
                .translation
                .and_then(|i| tracks[i].translation.as_ref()),
            slots.rotation.and_then(|i| tracks[i].rotation.as_ref()),
        )
    }
}

impl Model {
    pub(crate) fn heap_bytes(&self) -> usize {
        use amper_client_core::{map_entry_bytes, vec_bytes};

        self.skeleton.heap_bytes()
            + vec_bytes(&self.clips)
            + self
                .clips
                .iter()
                .map(|take| {
                    take.clip.heap_bytes()
                        + take.reference.heap_bytes()
                        + vec_bytes(&take.events)
                        + vec_bytes(&take.contacts)
                        + take
                            .contacts
                            .iter()
                            .map(|contact| vec_bytes(&contact.spans))
                            .sum::<usize>()
                        + vec_bytes(&take.track_slots)
                })
                .sum::<usize>()
            + map_entry_bytes(&self.clip_names)
            + self.clip_names.keys().map(String::capacity).sum::<usize>()
            + vec_bytes(&self.clip_slots)
            + vec_bytes(&self.socket_ids)
            + vec_bytes(&self.mirror)
            + map_entry_bytes(&self.markers)
            + self.markers.keys().map(String::capacity).sum::<usize>()
    }

    /// True when `asset` carries the skeleton, clips and markers this model was built from.
    /// Its meshes, materials and textures do not reach the animation data.
    pub(crate) fn built_from(&self, asset: &AssetModel) -> bool {
        asset.skin.as_ref() == Some(&self.skeleton.skin)
            && asset.sidecar == self.sidecar
            && asset
                .clips
                .iter()
                .eq(self.clips.iter().map(|take| &take.clip))
    }

    pub(crate) fn new(
        model: &AssetModel,
        previous: Option<&Self>,
        markers: &mut IdMap<String, MarkerId>,
        sockets: &mut IdMap<String, SocketId>,
    ) -> Result<Self, Error> {
        let skeleton = Skeleton::from_skin(model.skin.as_ref().ok_or("model has no skin")?)?;
        let ankles = model
            .sidecar
            .feet
            .clone()
            .unwrap_or_else(|| ["foot_l".into(), "foot_r".into()]);
        let toes = model
            .sidecar
            .toes
            .clone()
            .unwrap_or_else(|| ["ball_l".into(), "ball_r".into()]);
        let feet = Feet::bind(&skeleton, &ankles, &toes).ok();
        let mut global = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(&skeleton.rest, Mat4::IDENTITY, &mut global);
        let mirror = skeleton
            .skin
            .bones
            .iter()
            .enumerate()
            .map(|(i, bone)| {
                let match_bone = bone
                    .name
                    .rsplit_once('_')
                    .and_then(|(stem, side)| {
                        let opposite = match side {
                            "l" => "r",
                            "r" => "l",
                            _ => return None,
                        };
                        skeleton.find(&format!("{stem}_{opposite}"))
                    })
                    .unwrap_or(i);
                let parent = skeleton.parents[i].map_or(Quat::IDENTITY, |parent| {
                    global[parent].to_scale_rotation_translation().1.normalize()
                });
                (match_bone, parent)
            })
            .collect();
        let socket_ids = skeleton
            .skin
            .sockets
            .iter()
            .map(|socket| {
                let next = SocketId(sockets.len() as u32);
                (
                    *sockets.entry(socket.name.clone()).or_insert(next),
                    socket.bone as usize,
                )
            })
            .collect();
        let mut used_markers = IdMap::new();
        let mut sample = Pose::rest(&skeleton);
        let mut clips = Vec::with_capacity(model.clips.len());
        let mut clip_names =
            previous.map_or_else(IdMap::new, |previous| previous.clip_names.clone());
        let mut clip_slots = vec![None; clip_names.len()];
        for clip in &model.clips {
            let count = clip.sample_count as usize;
            if clip.fps == 0
                || count == 0
                || !clip.duration.is_finite()
                || clip.duration < 0.0
                || clip.tracks.iter().any(|track| {
                    track.bone as usize >= skeleton.bone_count()
                        || invalid_track(&track.translation, count)
                        || invalid_track(&track.rotation, count)
                })
            {
                return Err(format!("invalid tracks in {}", clip.name).into());
            }
            let metadata = model.sidecar.clips.get(&clip.name);
            let seconds =
                |frame: f32| (frame / f32::from(model.sidecar.fps)).clamp(0.0, clip.duration);
            let fps = f64::from(model.sidecar.fps);
            // Restore the exact frame span for frame-aligned takes.
            let span = metadata
                .filter(|m| m.frames as f32 / f32::from(model.sidecar.fps) == clip.duration)
                .map_or(f64::from(clip.duration), |m| f64::from(m.frames) / fps);
            let mut events: Vec<_> = metadata
                .into_iter()
                .flat_map(|m| &m.events)
                .map(|event| {
                    let next = MarkerId(markers.len() as u32);
                    let id = *markers.entry(event.name.clone()).or_insert(next);
                    used_markers.insert(event.name.clone(), id);
                    ((f64::from(event.frame) / fps).clamp(0.0, span), id)
                })
                .collect();
            events.sort_by(|a, b| a.0.total_cmp(&b.0));
            let contacts: Vec<_> = metadata
                .into_iter()
                .flat_map(|markers| &markers.contacts)
                .filter_map(|(name, spans)| {
                    let ankle = skeleton.find(name)?;
                    Some(FootIntervals {
                        ankle,
                        spans: spans.iter().map(|span| span.map(seconds)).collect(),
                    })
                })
                .collect();
            let speed = metadata
                .and_then(|m| m.cycle_speed)
                .filter(|&speed| speed > 0.0);
            let measure_speed = feet
                .as_ref()
                .filter(|_| speed.is_none() && clip.duration > 0.0 && !contacts.is_empty());
            let mut previous_toes = None::<[Vec3; 2]>;
            let mut stance_speeds = Vec::new();
            if let Some(feet) = measure_speed {
                each_pose(&skeleton, clip, |time, sample_dt, global| {
                    let toes = feet.legs.map(|leg| point(global[leg.toe]));
                    if let Some(previous) = previous_toes.replace(toes) {
                        for (side, leg) in feet.legs.iter().enumerate() {
                            let speed = (previous[side] - toes[side]).dot(feet.forward) / sample_dt;
                            if speed > 0.05
                                && contacts.iter().any(|contact| {
                                    contact.ankle == leg.ankle
                                        && contains(&contact.spans, time - 0.5 * sample_dt)
                                })
                            {
                                stance_speeds.push(speed);
                            }
                        }
                    }
                });
            }
            stance_speeds.sort_by(f32::total_cmp);
            let speed = speed
                .or_else(|| stance_speeds.get(stance_speeds.len() / 2).copied())
                .unwrap_or(0.0);
            skeleton.sample(clip, 0.0, false, &mut sample);
            let next = ClipId(clip_names.len() as u32);
            let id = *clip_names.entry(clip.name.clone()).or_insert(next);
            if id == next {
                clip_slots.push(None);
            }
            if clip_slots[id.0 as usize].replace(clips.len()).is_some() {
                return Err(format!("duplicate animation clip {}", clip.name).into());
            }
            let mut track_slots = vec![TrackSlots::default(); skeleton.bone_count()];
            for (index, track) in clip.tracks.iter().enumerate() {
                let slots = &mut track_slots[track.bone as usize];
                if track.translation.is_some() {
                    slots.translation = Some(index);
                }
                if track.rotation.is_some() {
                    slots.rotation = Some(index);
                }
            }
            clips.push(Take {
                id,
                clip: clip.clone(),
                reference: sample.clone(),
                looped: metadata.is_some_and(|m| m.looped),
                speed,
                events,
                seconds: span,
                phase: metadata.and_then(|m| m.run_phase),
                contacts,
                floor: OnceLock::new(),
                track_slots,
                strike: metadata
                    .and_then(|m| m.strike)
                    .map(|span| span.map(seconds)),
            });
        }
        Ok(Self {
            skeleton,
            clips,
            clip_names,
            clip_slots,
            feet,
            socket_ids,
            mirror,
            sidecar: model.sidecar.clone(),
            markers: used_markers,
        })
    }

    pub(crate) fn clip(&self, name: &str) -> Option<ClipId> {
        let id = *self.clip_names.get(name)?;
        self.take(id).map(|_| id)
    }

    pub(crate) fn take(&self, id: ClipId) -> Option<&Take> {
        self.clips.get((*self.clip_slots.get(id.0 as usize)?)?)
    }

    pub(crate) fn marker(&self, name: &str) -> Option<MarkerId> {
        self.markers.get(name).copied()
    }

    /// Mirrors a pose. A bone that `mask` leaves out is not written.
    pub(crate) fn reflect(&self, sample: &Pose, mask: &[f32], out: &mut Pose) {
        for to in (0..self.mirror.len()).filter(|&to| !masked_out(mask, to)) {
            self.reflect_bone(to, sample, out);
        }
    }

    /// Samples a take mirrored at `seconds`, or each output bone at its own of `times`. A bone that
    /// `mask` leaves out keeps its rest transform. Several bones may mirror the same one.
    pub(crate) fn sample_mirrored_at_times(
        &self,
        take: &Take,
        seconds: f32,
        times: &[Option<f32>],
        mask: &[f32],
        scratch: &mut Pose,
        out: &mut Pose,
    ) {
        let rest = &self.skeleton.rest;
        out.copy_from(rest);
        for to in (0..self.mirror.len()).filter(|&to| !masked_out(mask, to)) {
            let time = times.get(to).copied().flatten().unwrap_or(seconds);
            let source = self.mirror[to].0;
            scratch.translations[source] = rest.translations[source];
            scratch.rotations[source] = rest.rotations[source];
            let slots = take.track_slots[source];
            if let Some(track) = slots.translation {
                self.skeleton
                    .sample_translation_at(&take.clip, track, time, scratch);
            }
            if let Some(track) = slots.rotation {
                self.skeleton
                    .sample_rotation_at(&take.clip, track, time, scratch);
            }
            self.reflect_bone(to, scratch, out);
        }
    }

    fn reflect_bone(&self, to: usize, sample: &Pose, out: &mut Pose) {
        let rest = &self.skeleton.rest;
        let reflect = |v: Vec3| v * Vec3::new(-1.0, 1.0, 1.0);
        let (from, to_parent) = self.mirror[to];
        let from_parent = self.mirror[from].1;
        out.translations[to] = rest.translations[to]
            + to_parent.conjugate()
                * reflect(from_parent * (sample.translations[from] - rest.translations[from]));
        let rotation =
            -reflect(from_parent * rotation_delta(rest.rotations[from], sample.rotations[from]));
        out.rotations[to] = (Quat::from_scaled_axis(to_parent.conjugate() * rotation)
            * rest.rotations[to])
            .normalize();
    }
}

impl Take {
    pub(crate) fn contacts(&self, feet: Option<&Feet>, side: usize) -> &[[f32; 2]] {
        let Some(feet) = feet else { return &[] };
        let ankle = feet.legs[side].ankle;
        self.contacts
            .iter()
            .find(|contact| contact.ankle == ankle)
            .map_or(&[], |contact| &contact.spans)
    }

    /// Estimates floors for the spatial check, including toes selected by a rig preset. Only
    /// sidecar intervals determine stance timing.
    pub(crate) fn floor(&self, skeleton: &Skeleton, feet: Option<&Feet>) -> [f32; 2] {
        let Some(feet) = feet else { return [0.0; 2] };
        let toes = feet.legs.map(|leg| leg.toe);
        let measure = || toes.map(|toe| self.lowest(skeleton, toe));
        let &(known, floor) = self.floor.get_or_init(|| (toes, measure()));
        if known == toes { floor } else { measure() }
    }

    /// The lowest point a bone reaches. A frame that starts a clip runs this, so it samples only
    /// the bone's own chain and allocates nothing.
    fn lowest(&self, skeleton: &Skeleton, bone: usize) -> f32 {
        pose_times(&self.clip)
            .map(|time| {
                let time = sample_time(time, self.clip.duration, false);
                let (a, b, t) = sample_frames(&self.clip, time);
                let global = skeleton.global_of(bone, &|bone| {
                    let slots = self.track_slots[bone];
                    let tracks = &self.clip.tracks;
                    let translation = slots.translation.map(|i| &tracks[i].translation);
                    let rotation = slots.rotation.map(|i| &tracks[i].rotation);
                    (
                        match translation {
                            Some(Some(Track::Constant(value))) => *value,
                            Some(Some(Track::Samples(keys))) => keys[a].lerp(keys[b], t),
                            _ => skeleton.rest.translations[bone],
                        },
                        match rotation {
                            Some(Some(Track::Constant(value))) => *value,
                            Some(Some(Track::Samples(keys))) => shortest(keys[a], keys[b], t),
                            _ => skeleton.rest.rotations[bone],
                        },
                    )
                });
                point(global).y
            })
            .fold(f32::INFINITY, f32::min)
    }

    // A command start or seek is f32. Restore an exact marker time so
    // rounding down cannot cause a second crossing on the next step.
    pub(crate) fn precise_time(&self, at: f32) -> f64 {
        if at == self.clip.duration {
            return self.seconds;
        }
        self.events
            .iter()
            .find(|(time, _)| *time as f32 == at)
            .map_or(f64::from(at), |event| event.0)
    }

    pub(crate) fn marker(&self, id: MarkerId) -> Option<f32> {
        self.events
            .iter()
            .find_map(|&(time, name)| (name == id).then_some(time as f32))
    }
}

/// The middles of 32 equal parts of `clip`.
fn pose_times(clip: &Clip) -> impl Iterator<Item = f32> {
    let step = clip.duration / 32.0;
    (0..32).map(move |frame| step * (frame as f32 + 0.5))
}

/// Visits 32 poses spread over `clip` with their time, the time between them and the joints.
fn each_pose(skeleton: &Skeleton, clip: &Clip, mut visit: impl FnMut(f32, f32, &[Mat4])) {
    let mut sample = Pose::rest(skeleton);
    let mut global = vec![Mat4::IDENTITY; skeleton.bone_count()];
    let step = clip.duration / 32.0;
    for time in pose_times(clip) {
        skeleton.sample(clip, time, false, &mut sample);
        skeleton.globals(&sample, Mat4::IDENTITY, &mut global);
        visit(time, step, &global);
    }
}

pub(crate) fn contains(intervals: &[[f32; 2]], at: f32) -> bool {
    intervals
        .iter()
        .any(|&[start, end]| start <= at && at <= end)
}

fn invalid_track<T>(track: &Option<Track<T>>, count: usize) -> bool {
    matches!(track, Some(Track::Samples(keys)) if keys.len() != count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::{Bone, BoneTrack, Clip as AssetClip, Skin, Trs};

    #[test]
    fn binds_only_the_last_translation_and_rotation_track_per_bone() {
        let rest = Trs {
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        };
        let bone = |name: &str, parent| Bone {
            name: name.into(),
            parent,
            rest,
        };
        let translation = |x| {
            Track::Samples(vec![
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x, 1.0, 0.0),
                Vec3::new(x, 2.0, 0.0),
            ])
        };
        let rotation = |x| Track::Constant(Quat::from_rotation_z(x));
        let asset = AssetModel {
            skin: Some(Skin {
                bones: vec![
                    bone("root", None),
                    bone("arm_l", Some(0)),
                    bone("arm_r", Some(0)),
                ],
                sockets: vec![],
                joints: vec![],
            }),
            clips: vec![AssetClip {
                name: "multi".into(),
                fps: 10,
                duration: 0.2,
                sample_count: 3,
                // A combined track followed by a translation-only track: the translation slot's track is newer
                // than the rotation slot's track.
                tracks: vec![
                    BoneTrack {
                        bone: 1,
                        translation: Some(translation(1.0)),
                        rotation: Some(rotation(0.1)),
                    },
                    BoneTrack {
                        bone: 1,
                        translation: Some(translation(2.0)),
                        rotation: None,
                    },
                ],
            }],
            sidecar: amper_assets::AnimSidecar {
                fps: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut anim = crate::Anim::with_capacity(0);
        let empty = anim.presentation_copy_bytes();
        anim.register_model(amper_assets::ModelId(0), &asset)
            .expect("valid model");
        assert!(anim.presentation_copy_bytes() > empty);
        let model = &anim.models[&amper_assets::ModelId(0)].data;
        let take = model
            .take(model.clip("multi").expect("clip"))
            .expect("take");
        assert_eq!(take.track_slots[1].translation, Some(1));
        assert_eq!(take.track_slots[1].rotation, Some(0));
        assert!(take.track_slots[0].translation.is_none());
        assert!(take.track_slots[0].rotation.is_none());
        assert!(take.track_slots[2].translation.is_none());
        assert!(take.track_slots[2].rotation.is_none());

        let mut scratch = Pose::rest(&model.skeleton);
        let mut out = Pose::rest(&model.skeleton);
        let mut times = vec![None; model.skeleton.bone_count()];
        times[2] = Some(0.0);
        model.sample_mirrored_at_times(take, 0.0, &times, &[], &mut scratch, &mut out);
        // The output takes the newer translation and the older track's rotation; sampling the rotation track
        // must not replay its stale translation.
        assert!((out.translations[2].x + 2.0).abs() < 1e-6);
        assert!((out.rotations[2].to_scaled_axis().z + 0.1).abs() < 1e-6);
    }

    #[test]
    fn a_take_finds_its_foot_floors_when_it_is_first_played() {
        let bone = |name: &str, parent, y| Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation: Vec3::new(0.0, y, 0.0),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        };
        let asset = AssetModel {
            skin: Some(Skin {
                bones: vec![
                    bone("pelvis", None, 1.0),
                    bone("spine_01", Some(0), 0.2),
                    bone("thigh_l", Some(0), 0.0),
                    bone("calf_l", Some(2), -0.5),
                    bone("foot_l", Some(3), -0.5),
                    bone("thigh_r", Some(0), 0.0),
                    bone("calf_r", Some(5), -0.5),
                    bone("foot_r", Some(6), -0.5),
                ],
                sockets: vec![],
                joints: vec![],
            }),
            clips: vec![AssetClip {
                name: "stretch".into(),
                fps: 10,
                duration: 0.2,
                sample_count: 3,
                // The left foot dips halfway through and comes back.
                tracks: vec![BoneTrack {
                    bone: 4,
                    translation: Some(Track::Samples(
                        [-0.5, -0.9, -0.5].map(|y| Vec3::new(0.0, y, 0.0)).to_vec(),
                    )),
                    rotation: None,
                }],
            }],
            sidecar: amper_assets::AnimSidecar {
                fps: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut anim = crate::Anim::with_capacity(0);
        anim.register_model(amper_assets::ModelId(0), &asset)
            .expect("valid model");
        let model = &anim.models[&amper_assets::ModelId(0)].data;
        let take = &model.clips[0];
        assert!(
            take.floor.get().is_none(),
            "registering a model measures no clip"
        );
        assert_eq!(take.floor(&model.skeleton, None), [0.0; 2]);
        let [left, right] = take.floor(&model.skeleton, model.feet.as_ref());
        // The nearest of the 32 poses is 1/64 of the clip from the lowest point.
        assert!((left + 0.3875).abs() < 1e-4, "{left}");
        assert!(right.abs() < 1e-6, "{right}");
    }

    #[test]
    fn a_floor_is_the_lowest_of_the_full_poses_for_any_toe() {
        let bone = |name: &str, parent, translation: Vec3, turn: f32| Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation,
                rotation: Quat::from_rotation_z(turn),
                scale: Vec3::new(1.0, 1.1, 0.9),
            },
        };
        let track = |bone, translation, rotation| BoneTrack {
            bone,
            translation,
            rotation,
        };
        let asset = AssetModel {
            skin: Some(Skin {
                bones: vec![
                    bone("root", None, Vec3::Y, 0.1),
                    bone("thigh", Some(0), Vec3::new(0.2, -0.4, 0.0), -0.3),
                    bone("toe", Some(1), Vec3::new(0.0, -0.5, 0.2), 0.0),
                    bone("other", Some(0), Vec3::new(-0.2, -0.8, 0.0), 0.2),
                ],
                sockets: vec![],
                joints: vec![],
            }),
            clips: vec![AssetClip {
                name: "step".into(),
                fps: 10,
                duration: 0.35,
                sample_count: 5,
                tracks: vec![
                    track(0, None, Some(Track::Constant(Quat::from_rotation_x(0.4)))),
                    track(
                        1,
                        Some(Track::Samples(
                            [0.0, 0.3, -0.2, 0.1, 0.0]
                                .map(|y| Vec3::new(0.1, y, 0.0))
                                .to_vec(),
                        )),
                        Some(Track::Samples(
                            [0.0, 0.7, -0.5, 0.2, 0.1]
                                .map(Quat::from_rotation_x)
                                .to_vec(),
                        )),
                    ),
                ],
            }],
            sidecar: amper_assets::AnimSidecar {
                fps: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        let model = Model::new(&asset, None, &mut IdMap::new(), &mut IdMap::new()).unwrap();
        let take = &model.clips[0];
        let mut lowest = vec![f32::INFINITY; model.skeleton.bone_count()];
        each_pose(&model.skeleton, &take.clip, |_, _, global| {
            for (height, &joint) in lowest.iter_mut().zip(global) {
                *height = height.min(point(joint).y);
            }
        });
        for (bone, &expected) in lowest.iter().enumerate() {
            assert_eq!(take.lowest(&model.skeleton, bone), expected, "bone {bone}");
        }
    }
}
