//! Presentation types and fixed-capacity storage shared by the client crates.
//!
//! This crate holds the small vocabulary that animation, rendering, VFX, UI and audio all
//! speak: frame time, entity ids, handles, palettes and data paths. It depends on no other
//! Amper crate, so every subsystem can use it on native and `wasm32`.
//!
//! # Main types
//!
//! - [`FrameTime`] and [`Timelines`]: the presentation clock and rate-scaled timelines.
//! - [`Pool`] and [`Handle`]: generational slots with stale-handle detection.
//! - [`Capacities`]: startup reservations for rigs, instances, voices, UI nodes and actions.
//! - [`PaletteArena`]: joint matrices published once per frame for skinning.
//! - [`DataPath`], [`DataRoot`] and [`Error`]: where content is read from.
//! - [`Observer`]: an optional callback that records calls for headless tests.
//! - [`Sockets`]: final-pose socket lookup, implemented by the animation rig.
//! - [`RigId`], [`SocketId`], [`LayerId`], [`MarkerId`]: ids shared across subsystems.
//! - [`IdMap`]: an insertion-ordered map (re-exported from `indexmap`).
//! - `glam`: the math library used by every presentation crate.
//!
//! # Features
//!
//! - `heap-scopes`: enables the `heap` module's allocation tagging and the `heap_scope!` macro used by
//!   heap reports. Without it the macro expands to nothing.
//!
//! # Example
//!
//! ```
//! use amper_client_core::Pool;
//!
//! let mut voices = Pool::with_capacity(4);
//! let handle = voices.insert("step").unwrap();
//! assert_eq!(voices.get(handle), Some(&"step"));
//! voices.remove(handle);
//! assert_eq!(voices.get(handle), None);
//! ```
#![allow(clippy::disallowed_methods)]

pub mod asset_path;
mod data;
mod pool;
mod timeline;

#[cfg(feature = "heap-scopes")]
#[allow(unsafe_code)]
pub mod heap;

/// Tags a block or expression when instrumentation is enabled. A tag by
/// itself lasts to the end of the enclosing block. The async form enters
/// and leaves the scope at each poll.
///
/// Use `heap_scope!(Game("world"))` or `heap_scope!(Game("world"), work)`
/// for game-owned allocations. Labels are case-sensitive string literals and
/// appear as `game/<label>` in snapshots. The first 16 distinct labels are
/// retained process-wide. Further labels fall back to `game`. Use synchronous
/// blocks for labelled work so guards never cross an await.
#[cfg(feature = "heap-scopes")]
#[macro_export]
macro_rules! heap_scope {
    (Game($label:literal)) => {
        let _heap_scope = {
            const _: &str = $label;
            static LABEL: $crate::heap::GameLabel =
                $crate::heap::GameLabel::new(concat!("game/", $label));
            LABEL.enter()
        };
    };
    (Game($label:literal), $work:expr) => {{
        $crate::heap_scope!(Game($label));
        $work
    }};
    ($scope:ident) => {
        let _heap_scope = $crate::heap::enter($crate::heap::Scope::$scope);
    };
    (async $scope:ident, $future:expr) => {
        $crate::heap::scoped_future($crate::heap::Scope::$scope, $future)
    };
    ($scope:ident, $work:expr) => {{
        let _heap_scope = $crate::heap::enter($crate::heap::Scope::$scope);
        $work
    }};
}

#[doc(hidden)]
#[cfg(not(feature = "heap-scopes"))]
#[macro_export]
macro_rules! heap_scope {
    (Game($label:literal)) => {};
    (Game($label:literal), $work:expr) => {
        $work
    };
    ($scope:ident) => {};
    (async $scope:ident, $future:expr) => {
        $future
    };
    ($scope:ident, $work:expr) => {
        $work
    };
}

pub use data::{DataPath, DataRoot, Error};
pub use glam;
pub use indexmap::IndexMap as IdMap;

/// Payload reserved by a vector, including spare capacity.
pub fn vec_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity() * size_of::<T>()
}

/// Lower bound on an index map's entry storage. The index table and any
/// capacity above the map's publicly reported capacity are opaque.
pub fn map_entry_bytes<K, V, S>(map: &IdMap<K, V, S>) -> usize {
    map.capacity() * size_of::<(usize, K, V)>()
}
pub use pool::{Handle, HandleStatus, Pool};
pub use timeline::{FrameTime, HitStop, HitStopLimits, PresentationLayer, TimelineId, Timelines};

use glam::{Affine3A, Mat4};
use std::rc::Rc;

macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash, PartialOrd, Ord)]
        pub struct $name(pub u32);
    )+};
}

ids!(RigId, SocketId, LayerId, MarkerId);
/// Red, green and blue components in channel order, without alpha.
pub type Rgb = [f32; 3];

/// Final-pose socket lookup, implemented by the animation rig and consumed by rendering and
/// VFX. A missing socket returns `None`; callers skip the attachment rather than guess.
pub trait Sockets {
    /// Returns the attachment transform in world space, or in model space for model-space rigs.
    /// Returns `None` if the rig or socket cannot be resolved.
    fn socket(&self, rig: RigId, s: SocketId) -> Option<Affine3A>;
    /// World transform of the rig origin, or `None` for an unavailable rig.
    fn root(&self, rig: RigId) -> Option<Affine3A>;
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// A marker reached on entry or during playback, or a newly planted foot, reported after pose
/// evaluation.
pub enum AnimEvent {
    /// A playback layer started at or crossed an authored marker.
    Marker {
        /// Rig playing the marked clip.
        rig: RigId,
        /// Playback layer that emitted the marker.
        layer: LayerId,
        /// Identifier of the authored marker for cue lookup.
        name: MarkerId,
    },
    /// A foot entered contact during this update.
    FootContact {
        /// Rig whose contact state changed.
        rig: RigId,
        /// Zero-based index of the foot in the rig’s contact pair.
        foot: u8,
        /// Nonnegative locomotion speed from the graph parameter or velocity magnitude.
        speed: f32,
    },
}

/// Optional instrumentation for the headless call recorder.
pub struct Observer<C>(Option<Rc<dyn Fn(C)>>);

impl<C> Default for Observer<C> {
    fn default() -> Self {
        Self(None)
    }
}

impl<C> Observer<C> {
    /// Install a callback to receive each emitted call.
    pub fn new(f: impl Fn(C) + 'static) -> Self {
        Self(Some(Rc::new(f)))
    }

    /// Invoke the callback synchronously if one is installed.
    pub fn emit(&self, call: C) {
        if let Some(observe) = &self.0 {
            observe(call);
        }
    }

    /// Whether emitting a call will invoke a callback.
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }
}

/// Shared for calls emitted by core timelines and the shell recorder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoldCall {
    /// Clock targeted by the request.
    pub timeline: TimelineId,
    /// Duration and playback rate requested by the caller.
    pub hit_stop: HitStop,
    /// Whether the timeline accepted this request, including a full-speed no-op.
    pub accepted: bool,
}

/// Startup reservations for the fixed pools the client builds. A reservation is not a limit:
/// a pool that needs more grows once, which costs an allocation on that frame.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Capacities {
    /// Number of animated rigs to reserve space for.
    pub rigs: usize,
    /// Maximum palette matrices per rig.
    pub joints_per_rig: usize,
    /// Instances reserved for the main scene and each render target at startup. This is a
    /// starting reservation, not a limit: a scene that submits more grows instead of dropping
    /// instances, and reserving the peak frame's count only avoids that reallocation.
    pub scene_instances: usize,
    /// Visual effect instance reservation.
    pub vfx_instances: usize,
    /// Number of audio voices to reserve.
    pub voices: usize,
    /// Currently unused. The client creates the UI with its default storage.
    pub ui_nodes: usize,
    /// Maximum number of actions an input map can load, capped at 256.
    pub actions: usize,
}

impl Default for Capacities {
    fn default() -> Self {
        Self {
            rigs: 64,
            joints_per_rig: 255,
            scene_instances: 1024,
            vfx_instances: if cfg!(target_arch = "wasm32") {
                256
            } else {
                512
            },
            voices: if cfg!(target_arch = "wasm32") { 32 } else { 64 },
            ui_nodes: 4096,
            actions: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Coordinate system of a rig’s published skinning transforms.
pub enum PaletteSpace {
    /// Apply the instance transform after skinning.
    Model,
    /// Skinning already places vertices in world space.
    World,
}

/// Joint matrices for the rigs published this frame, packed from the start of the arena
/// in publish order. A rig's offset is only valid for the frame that published it.
pub struct PaletteArena {
    joints: usize,
    rigs: usize,
    matrices: Vec<Mat4>,
    writes: Vec<PaletteWrite>,
    /// Each published rig's place in `writes`, sorted by rig, so a lookup is a binary
    /// search however many rigs publish. Rigs mostly publish in rising order, which appends.
    index: Vec<(RigId, u32)>,
    used: usize,
}

#[derive(Clone, Copy)]
struct PaletteWrite {
    space: PaletteSpace,
    base: usize,
    len: usize,
}

impl PaletteArena {
    /// Room for `rigs` published rigs of at most `joints` joints each.
    pub fn new(rigs: usize, joints: usize) -> Self {
        crate::heap_scope!(Anim);
        Self {
            joints,
            rigs,
            matrices: vec![Mat4::IDENTITY; rigs * joints],
            writes: Vec::with_capacity(rigs),
            index: Vec::with_capacity(rigs),
            used: 0,
        }
    }

    /// Full backing storage, including slots unused this frame. Use rig offsets to locate current
    /// writes.
    pub fn matrices(&self) -> &[Mat4] {
        &self.matrices
    }

    /// Starts palette publication for a display frame.
    pub fn begin_frame(&mut self) {
        self.writes.clear();
        self.index.clear();
        self.used = 0;
    }

    fn slot(&self, rig: RigId) -> Result<usize, usize> {
        self.index.binary_search_by_key(&rig, |&(owner, _)| owner)
    }

    fn current(&self, rig: RigId) -> Option<&PaletteWrite> {
        let at = self.slot(rig).ok()?;
        Some(&self.writes[self.index[at].1 as usize])
    }

    fn write(&mut self, rig: RigId, joints: usize, space: PaletteSpace) -> Option<&mut [Mat4]> {
        let len = joints.min(self.joints);
        if len == 0 {
            return None;
        }
        let index = match self.slot(rig) {
            Ok(at) => self.index[at].1 as usize,
            Err(at) if self.writes.len() < self.rigs => {
                self.index.insert(at, (rig, self.writes.len() as u32));
                self.writes.push(PaletteWrite {
                    space,
                    base: self.used,
                    len: 0,
                });
                self.writes.len() - 1
            }
            Err(_) => return None,
        };
        let last = index + 1 == self.writes.len();
        let write = &mut self.writes[index];
        write.space = space;
        if last {
            // Only the newest range can change length without moving another rig's.
            write.len = len;
            self.used = write.base + len;
        }
        let end = write.base + len.min(write.len);
        Some(&mut self.matrices[write.base..end])
    }

    /// Matrix offset for a rig published this frame.
    pub fn base(&self, rig: RigId) -> Option<usize> {
        self.current(rig).map(|write| write.base)
    }

    /// Publishes world-space joints with room for a full rig.
    pub fn write_rig(&mut self, rig: RigId) -> Option<&mut [Mat4]> {
        self.write(rig, self.joints, PaletteSpace::World)
    }

    /// Publishes world-space joints for a skin of `joints` joints, as the animation runtime
    /// does. The slice is shorter than `joints` when the skin has more than a rig may publish;
    /// the caller reports the joints it could not write.
    pub fn write_joints(&mut self, rig: RigId, joints: usize) -> Option<&mut [Mat4]> {
        self.write(rig, joints, PaletteSpace::World)
    }

    /// Publishes a skin of `joints` joints relative to the rig's own root: every instance
    /// drawn from it is placed by the root it is submitted with, so one pose serves many.
    pub fn write_model_joints(&mut self, rig: RigId, joints: usize) -> Option<&mut [Mat4]> {
        self.write(rig, joints, PaletteSpace::Model)
    }

    /// Rigs this arena has room to publish in a frame.
    pub fn rig_capacity(&self) -> usize {
        self.rigs
    }

    /// Matrix offset for a rig published this frame.
    pub fn rig_base(&self, rig: RigId) -> Option<usize> {
        self.base(rig)
    }

    /// Returns the published base and space for rendering.
    pub fn published(&self, rig: RigId) -> Option<(usize, PaletteSpace)> {
        self.current(rig).map(|write| (write.base, write.space))
    }

    /// The joints a rig published this frame, with their offset and space.
    pub fn published_joints(&self, rig: RigId) -> Option<(usize, &[Mat4], PaletteSpace)> {
        let write = self.current(rig)?;
        let joints = &self.matrices[write.base..write.base + write.len];
        Some((write.base, joints, write.space))
    }

    /// The matrices to upload, with their offset: one range covering the joints published
    /// this frame, or none.
    pub fn published_ranges(&self) -> impl Iterator<Item = (usize, &[Mat4])> {
        (self.used > 0)
            .then(|| (0, &self.matrices[..self.used]))
            .into_iter()
    }

    /// Publishes model-space joints in the bring-up palette, with room for a full rig.
    pub fn rig_mut(&mut self, rig: RigId) -> Option<&mut [Mat4]> {
        self.write(rig, self.joints, PaletteSpace::Model)
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;

    #[test]
    fn rigs_pack_in_publish_order_and_a_new_frame_starts_over() {
        let mut arena = PaletteArena::new(3, 4);
        arena.rig_mut(RigId(7)).unwrap()[0] = Mat4::from_translation(glam::Vec3::X);
        assert_eq!(arena.write_joints(RigId(2), 3).unwrap().len(), 3);
        assert_eq!(arena.write_joints(RigId(9), 1).unwrap().len(), 1);
        assert!(arena.write_joints(RigId(4), 1).is_none(), "three rigs fit");
        assert_eq!(arena.published(RigId(7)), Some((0, PaletteSpace::Model)));
        assert_eq!(arena.published(RigId(2)), Some((4, PaletteSpace::World)));
        assert_eq!(arena.published(RigId(9)), Some((7, PaletteSpace::World)));
        assert_eq!(arena.published(RigId(4)), None);
        let ranges: Vec<_> = arena
            .published_ranges()
            .map(|(start, data)| (start, data.len()))
            .collect();
        assert_eq!(ranges, [(0, 8)], "only the joints in use are uploaded");

        // Publishing a rig again keeps its range and every later rig's offset.
        assert_eq!(arena.write_joints(RigId(2), 3).unwrap().len(), 3);
        assert_eq!(arena.base(RigId(9)), Some(7));

        arena.begin_frame();
        assert_eq!(arena.published_ranges().count(), 0);
        assert_eq!(arena.published(RigId(7)), None);
        let expected = Mat4::from_translation(glam::Vec3::Y);
        arena.write_joints(RigId(9), 2).unwrap()[0] = expected;
        assert_eq!(arena.rig_base(RigId(9)), Some(0));
        assert_eq!(arena.matrices()[0], expected);
    }

    #[test]
    fn a_rig_is_found_whatever_order_a_crowd_published_in() {
        let mut arena = PaletteArena::new(600, 2);
        // Rig ids arrive shuffled, as they do once a game has removed and added units.
        let ids = |i: u32| RigId((i * 7919) % 6007);
        for i in 0..600 {
            let palette = arena
                .write_model_joints(ids(i), 2)
                .expect("room for 600 rigs");
            palette[0] = Mat4::from_translation(glam::Vec3::X * i as f32);
        }
        assert!(
            arena.write_joints(RigId(6007), 2).is_none(),
            "601 is one too many"
        );
        for i in 0..600 {
            let base = i as usize * 2;
            assert_eq!(arena.published(ids(i)), Some((base, PaletteSpace::Model)));
            assert_eq!(arena.matrices()[base].w_axis.x, i as f32);
        }
        assert_eq!(arena.published(RigId(1)), None);
        assert_eq!(arena.rig_capacity(), 600);
    }

    #[test]
    fn a_skin_past_the_joint_limit_gets_a_shorter_palette() {
        let mut arena = PaletteArena::new(2, 4);
        assert_eq!(arena.write_joints(RigId(0), 6).unwrap().len(), 4);
        assert_eq!(arena.write_joints(RigId(1), 2).unwrap().len(), 2);
        assert_eq!(arena.base(RigId(1)), Some(4));
        assert!(PaletteArena::new(1, 0).write_rig(RigId(0)).is_none());
    }
}
