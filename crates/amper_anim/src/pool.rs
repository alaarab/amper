//! Shared poses for crowds: a few pose rigs, each drawn by any number of instances.

use amper_assets::ModelId;
use amper_client_core::{LayerId, RigId};

use crate::{Anim, ClipId, GraphId, Play, RigConfig};

/// Names one shared pose: a model playing a clip, and which of the clip's copies this is.
/// Units that give the same key draw the same pose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoseKey {
    /// Model whose skeleton supplies the shared pose.
    pub model: ModelId,
    /// Clip to sample on that model.
    pub clip: ClipId,
    /// What sets this copy of the clip apart: a phase step of a walk cycle, or the tick an
    /// attack began on (rounded as coarsely as the game can stand).
    pub bucket: u32,
}

struct Pooled {
    key: PoseKey,
    rig: RigId,
    asked: bool,
    /// Frames since a unit last asked for it.
    idle: u32,
}

/// Hands out pose rigs ([`RigConfig::model_space`]) by [`PoseKey`], so a crowd is animated
/// once per pose and not once per unit.
///
/// Each frame, in `present`: ask for every drawn unit's pose with [`looped`](Self::looped)
/// or [`rig`](Self::rig) and draw the unit with `Scene::skinned_at(model, lod, rig, root, ..)`,
/// its own root placing it; then call [`end_frame`](Self::end_frame) once. A pose nobody
/// asked for stops being evaluated that frame, and its rig is removed after
/// [`set_idle_frames`](Self::set_idle_frames) frames.
pub struct PosePool {
    graph: GraphId,
    layer: LayerId,
    idle_frames: u32,
    poses: Vec<Pooled>,
}

impl PosePool {
    /// A pool whose rigs run `graph` and play their clips on its driven layer `layer`.
    pub fn new(graph: GraphId, layer: LayerId) -> Self {
        Self {
            graph,
            layer,
            idle_frames: 120,
            poses: Vec::new(),
        }
    }

    /// Frames a pose nobody asks for is kept before its rig is removed (120 at first). It
    /// costs no evaluation meanwhile, only its place in the rig pool.
    pub fn set_idle_frames(&mut self, frames: u32) {
        self.idle_frames = frames;
    }

    /// The rig for `key`. A pose that is new, or that nobody asked for last frame, starts
    /// `play` from its beginning. Returns `RigId(u32::MAX)`, which draws nothing, when the
    /// rig pool is full or the model does not bind to the graph
    /// ([`Anim::binding_error`], [`Anim::report_refused_rigs`]).
    pub fn rig(&mut self, anim: &mut Anim, key: PoseKey, play: &Play) -> RigId {
        let at = match self.poses.iter().position(|pose| pose.key == key) {
            Some(at) => at,
            None => {
                let config = RigConfig {
                    model_space: true,
                    ..RigConfig::default()
                };
                let rig = anim.add_rig(key.model, self.graph, &config);
                if rig == RigId(u32::MAX) {
                    return rig;
                }
                anim.rig(rig).play(self.layer, key.clip, play);
                self.poses.push(Pooled {
                    key,
                    rig,
                    asked: true,
                    idle: 0,
                });
                return rig;
            }
        };
        let pose = &mut self.poses[at];
        if pose.idle > 0 {
            pose.idle = 0;
            let mut rig = anim.rig(pose.rig);
            rig.set_seen(true);
            rig.play(self.layer, key.clip, play);
        }
        pose.asked = true;
        pose.rig
    }

    /// The rig looping `clip` of `model`, `bucket` of `buckets` evenly spaced through the
    /// cycle. Give each unit a bucket of its own to keep (its ID modulo `buckets`), and a
    /// crowd of any size walks out of step on `buckets` rigs.
    pub fn looped(
        &mut self,
        anim: &mut Anim,
        model: ModelId,
        clip: ClipId,
        bucket: u32,
        buckets: u32,
    ) -> RigId {
        let buckets = buckets.max(1);
        let bucket = bucket % buckets;
        let seconds = anim.clip_seconds(model, clip).unwrap_or(0.0);
        let play = Play {
            looped: true,
            start: seconds * bucket as f32 / buckets as f32,
            ..Play::default()
        };
        let key = PoseKey {
            model,
            clip,
            bucket,
        };
        self.rig(anim, key, &play)
    }

    /// Ends the frame's asking: poses nobody asked for stop being evaluated, and those idle
    /// for longer than the idle frames give their rigs back.
    pub fn end_frame(&mut self, anim: &mut Anim) {
        let idle_frames = self.idle_frames;
        self.poses.retain_mut(|pose| {
            if std::mem::take(&mut pose.asked) {
                return true;
            }
            if pose.idle == 0 {
                anim.rig(pose.rig).set_seen(false);
            }
            pose.idle += 1;
            let keep = pose.idle <= idle_frames;
            if !keep {
                anim.remove_rig(pose.rig);
            }
            keep
        });
    }

    /// Removes every pose and its rig, for a change of level.
    pub fn clear(&mut self, anim: &mut Anim) {
        for pose in self.poses.drain(..) {
            anim.remove_rig(pose.rig);
        }
    }

    /// Poses alive now, asked for or idle.
    pub fn len(&self) -> usize {
        self.poses.len()
    }

    /// Returns true when the pool holds no rigs, including idle ones.
    pub fn is_empty(&self) -> bool {
        self.poses.is_empty()
    }
}
