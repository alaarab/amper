//! A rig's local pose with the bone transforms that follow from it.
//!
//! Only an [`Evaluation`] can write the pose, and while it lives nothing else can read the
//! transforms. It works out a transform when somebody asks for it, keeps it until a write reaches
//! the bone or one above it, and works out the rest when it ends. So no reader can get a transform
//! from before a write, and a bone nobody moved is worked out once.

use glam::{Mat4, Quat, Vec3};

use crate::{Pose, Skeleton};

pub(crate) struct Body {
    pose: Pose,
    globals: Vec<Mat4>,
    /// How many transforms the evaluation had worked out with this one. 0 marks a bone whose own
    /// pose changed since. A bone also has to be newer than its parent to hold.
    built: Vec<u32>,
    count: u32,
    /// Bones still to look at, up to the root. As long as the deepest chain.
    path: Vec<usize>,
}

impl Body {
    /// The rest pose at the origin.
    pub(crate) fn new(skeleton: &Skeleton) -> Self {
        let mut depths: Vec<usize> = Vec::with_capacity(skeleton.bone_count());
        for parent in &skeleton.parents {
            depths.push(parent.map_or(0, |parent| depths[parent]) + 1);
        }
        let mut body = Self {
            pose: Pose::rest(skeleton),
            globals: vec![Mat4::IDENTITY; skeleton.bone_count()],
            built: vec![0; skeleton.bone_count()],
            count: 0,
            path: Vec::with_capacity(depths.into_iter().max().unwrap_or(0)),
        };
        body.evaluate(skeleton, Mat4::IDENTITY).finish();
        body
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.pose.heap_bytes()
            + amper_client_core::vec_bytes(&self.globals)
            + amper_client_core::vec_bytes(&self.built)
            + amper_client_core::vec_bytes(&self.path)
    }

    pub(crate) fn pose(&self) -> &Pose {
        &self.pose
    }

    /// One transform per bone, under the root of the last evaluation.
    pub(crate) fn globals(&self) -> &[Mat4] {
        &self.globals
    }

    /// Starts over under `root`: every transform is worked out again.
    pub(crate) fn evaluate<'a>(&'a mut self, skeleton: &'a Skeleton, root: Mat4) -> Evaluation<'a> {
        self.built.fill(0);
        self.count = 0;
        Evaluation {
            body: self,
            skeleton,
            root,
        }
    }

    /// Transforms worked out by the last evaluation. One pass over the skeleton is one per bone.
    #[cfg(test)]
    pub(crate) fn count(&self) -> usize {
        self.count as usize
    }

    /// [`count`](Self::count), and 0 from then on until the next evaluation.
    #[cfg(test)]
    pub(crate) fn take_count(&mut self) -> usize {
        std::mem::take(&mut self.count) as usize
    }
}

pub(crate) struct Evaluation<'a> {
    body: &'a mut Body,
    skeleton: &'a Skeleton,
    root: Mat4,
}

impl Evaluation<'_> {
    pub(crate) fn pose(&self) -> &Pose {
        &self.body.pose
    }

    /// The whole pose, to write to. Every transform counts as changed.
    pub(crate) fn pose_mut(&mut self) -> &mut Pose {
        self.body.built.fill(0);
        &mut self.body.pose
    }

    pub(crate) fn set_translation(&mut self, bone: usize, value: Vec3) {
        let old = std::mem::replace(&mut self.body.pose.translations[bone], value);
        if old.to_array().map(f32::to_bits) != value.to_array().map(f32::to_bits) {
            self.body.built[bone] = 0;
        }
    }

    pub(crate) fn set_rotation(&mut self, bone: usize, value: Quat) {
        let old = std::mem::replace(&mut self.body.pose.rotations[bone], value);
        if old.to_array().map(f32::to_bits) != value.to_array().map(f32::to_bits) {
            self.body.built[bone] = 0;
        }
    }

    /// The bone's transform for the pose as it is now.
    pub(crate) fn global(&mut self, bone: usize) -> Mat4 {
        self.refresh(bone);
        self.body.globals[bone]
    }

    /// The transform the bone is placed under: its parent's, or the root.
    pub(crate) fn parent(&mut self, bone: usize) -> Mat4 {
        match self.skeleton.parents[bone] {
            Some(parent) => self.global(parent),
            None => self.root,
        }
    }

    /// Works out what is still missing and gives the transforms back to the rig, also while a
    /// panic unwinds.
    pub(crate) fn finish(self) {
        std::mem::ManuallyDrop::new(self).complete();
    }

    fn complete(&mut self) {
        for bone in 0..self.skeleton.bone_count() {
            self.build(bone);
        }
    }

    /// Brings a bone and everything above it up to date. Not recursive: nothing limits how deep a
    /// loaded skeleton is.
    fn refresh(&mut self, bone: usize) {
        self.body.path.clear();
        let mut next = Some(bone);
        while let Some(bone) = next {
            self.body.path.push(bone);
            next = self.skeleton.parents[bone];
        }
        while let Some(bone) = self.body.path.pop() {
            self.build(bone);
        }
    }

    /// Brings one bone up to date below a parent that is.
    fn build(&mut self, bone: usize) {
        let body = &mut *self.body;
        let (parent, parent_built) = self.skeleton.parents[bone].map_or((self.root, 0), |parent| {
            (body.globals[parent], body.built[parent])
        });
        if body.built[bone] > parent_built {
            return;
        }
        body.globals[bone] = parent * self.skeleton.local(&body.pose, bone);
        body.count += 1;
        body.built[bone] = body.count;
    }
}

impl Drop for Evaluation<'_> {
    fn drop(&mut self) {
        // Only an evaluation that was cut short ends here. A hook that panicked may have left the
        // pose with too few bones.
        if !std::thread::panicking() {
            self.complete();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use amper_assets::{Bone, Skin, Trs};

    /// Small numbers that look random and are the same on every machine.
    struct Dice(u32);

    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 17;
            self.0 ^= self.0 << 5;
            self.0 as usize % sides
        }
        fn number(&mut self) -> f32 {
            self.roll(2001) as f32 / 1000.0 - 1.0
        }
        fn vector(&mut self) -> Vec3 {
            Vec3::new(self.number(), self.number(), self.number())
        }
        fn turn(&mut self) -> Quat {
            Quat::from_scaled_axis(self.vector() * 2.0)
        }
        fn root(&mut self) -> Mat4 {
            // Mirrored and uneven roots too.
            let scale = [Vec3::ONE, Vec3::splat(2.5), Vec3::new(-1.0, 1.0, 0.7)][self.roll(3)];
            Mat4::from_scale_rotation_translation(scale, self.turn(), self.vector() * 50.0)
        }
        fn skeleton(&mut self, bones: usize) -> Skeleton {
            let bones = (0..bones)
                .map(|i| Bone {
                    name: format!("bone{i}"),
                    // Now and then a second root.
                    parent: (i > 0 && self.roll(12) > 0).then(|| self.roll(i) as _),
                    rest: Trs {
                        translation: self.vector(),
                        rotation: self.turn(),
                        scale: Vec3::splat(1.0 + 0.5 * self.number()),
                    },
                })
                .collect();
            Skeleton::from_skin(&Skin {
                bones,
                sockets: vec![],
                joints: vec![],
            })
            .expect("a valid skeleton")
        }
    }

    fn bits(matrix: Mat4) -> [u32; 16] {
        matrix.to_cols_array().map(f32::to_bits)
    }

    fn whole(skeleton: &Skeleton, pose: &Pose, root: Mat4) -> Vec<[u32; 16]> {
        let mut out = vec![Mat4::IDENTITY; skeleton.bone_count()];
        skeleton.globals(pose, root, &mut out);
        out.into_iter().map(bits).collect()
    }

    fn assert_whole(body: &Body, skeleton: &Skeleton, root: Mat4) {
        let found: Vec<_> = body.globals().iter().copied().map(bits).collect();
        assert_eq!(found, whole(skeleton, body.pose(), root));
    }

    #[test]
    fn every_read_between_random_writes_equals_a_whole_pass_to_the_bit() {
        let mut dice = Dice(0x2545_f491);
        for _ in 0..40 {
            let bones = 1 + dice.roll(40);
            let skeleton = dice.skeleton(bones);
            let mut body = Body::new(&skeleton);
            assert_whole(&body, &skeleton, Mat4::IDENTITY);
            for _ in 0..6 {
                let root = dice.root();
                let mut evaluation = body.evaluate(&skeleton, root);
                for _ in 0..60 {
                    let bone = dice.roll(bones);
                    match dice.roll(8) {
                        0 => evaluation.set_translation(bone, dice.vector()),
                        1 | 2 => evaluation.set_rotation(bone, dice.turn()),
                        3 => evaluation.pose_mut().rotations[bone] = dice.turn(),
                        4 => {
                            let parent = skeleton.parents[bone];
                            let wanted = whole(&skeleton, evaluation.pose(), root);
                            assert_eq!(
                                bits(evaluation.parent(bone)),
                                parent.map_or(bits(root), |parent| wanted[parent])
                            );
                        }
                        _ => {
                            let wanted = whole(&skeleton, evaluation.pose(), root);
                            assert_eq!(bits(evaluation.global(bone)), wanted[bone]);
                        }
                    }
                }
                evaluation.finish();
                assert_whole(&body, &skeleton, root);
            }
        }
    }

    /// A chain of four bones with a fifth beside it, evaluated once.
    fn chain() -> Skeleton {
        let bone = |name: &str, parent| Bone {
            name: name.into(),
            parent,
            rest: Trs {
                translation: Vec3::Y,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        };
        Skeleton::from_skin(&Skin {
            bones: vec![
                bone("a", None),
                bone("b", Some(0)),
                bone("c", Some(1)),
                bone("d", Some(2)),
                bone("beside", Some(0)),
            ],
            sockets: vec![],
            joints: vec![],
        })
        .expect("a valid skeleton")
    }

    #[test]
    fn only_what_a_write_reaches_is_worked_out_again() {
        let skeleton = chain();
        let mut body = Body::new(&skeleton);
        assert_eq!(body.count(), 5);
        let count = |body: &mut Body, write: &dyn Fn(&mut Evaluation<'_>)| {
            let mut evaluation = body.evaluate(&skeleton, Mat4::IDENTITY);
            for bone in 0..5 {
                evaluation.global(bone);
            }
            write(&mut evaluation);
            evaluation.finish();
            assert_whole(body, &skeleton, Mat4::IDENTITY);
            body.count() - 5
        };
        let turn = Quat::from_rotation_z(0.3);
        assert_eq!(count(&mut body, &|_| ()), 0);
        assert_eq!(count(&mut body, &|e| e.set_rotation(2, turn)), 2);
        assert_eq!(
            count(&mut body, &|e| e.set_rotation(2, turn)),
            0,
            "the same turn"
        );
        assert_eq!(count(&mut body, &|e| e.set_translation(4, Vec3::X)), 1);
        assert_eq!(count(&mut body, &|e| e.set_translation(0, Vec3::X)), 5);
        assert_eq!(count(&mut body, &|e| e.pose_mut().rotations[3] = turn), 5);
        // A read in between brings the parent up to date, and the child has to notice.
        assert_eq!(
            count(&mut body, &|e| {
                e.set_translation(1, Vec3::X);
                e.global(1);
            }),
            3
        );
    }

    #[test]
    fn a_skeleton_may_be_deeper_than_the_stack() {
        const BONES: usize = 100_000;
        let bone = |i: usize| Bone {
            name: String::new(),
            parent: i.checked_sub(1).map(|parent| parent as _),
            rest: Trs {
                translation: Vec3::Y,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        };
        let skeleton = Skeleton::from_skin(&Skin {
            bones: (0..BONES).map(bone).collect(),
            sockets: vec![],
            joints: vec![],
        })
        .expect("a valid skeleton");
        let mut body = Body::new(&skeleton);
        let mut evaluation = body.evaluate(&skeleton, Mat4::IDENTITY);
        assert_eq!(evaluation.global(BONES - 1).w_axis.y, BONES as f32);
        evaluation.finish();
        assert_eq!(body.count(), BONES);
    }

    #[test]
    fn an_evaluation_finished_by_a_cleanup_during_a_panic_is_complete() {
        struct Cleanup<'a>(&'a mut Body, &'a Skeleton);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let mut evaluation = self.0.evaluate(self.1, Mat4::IDENTITY);
                evaluation.set_rotation(1, Quat::from_rotation_z(0.3));
                evaluation.finish();
            }
        }
        let skeleton = chain();
        let mut body = Body::new(&skeleton);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _cleanup = Cleanup(&mut body, &skeleton);
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(result.is_err());
        assert_ne!(body.pose().rotations[1], Quat::IDENTITY);
        assert_whole(&body, &skeleton, Mat4::IDENTITY);
    }

    #[test]
    fn another_root_moves_every_bone() {
        let skeleton = chain();
        let mut body = Body::new(&skeleton);
        for root in [
            Mat4::from_translation(Vec3::X),
            Mat4::from_scale(Vec3::splat(-2.0)),
        ] {
            body.evaluate(&skeleton, root).finish();
            assert_whole(&body, &skeleton, root);
        }
    }
}
