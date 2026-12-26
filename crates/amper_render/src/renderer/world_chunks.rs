//! Spatial chunks over a static world's jobs. A frame tests a chunk's bounds first and skips
//! the jobs inside when no view can reach any of them.
use glam::{Vec3, Vec4};

use super::{VIEWS, Visibility, WorldJob, reaches_a_view};

/// The most jobs one chunk holds.
const CHUNK: usize = 64;

/// Covers the rounding of a job's own plane or distance test and of its chunk's: together
/// under 20 operations, each off by at most 2⁻²⁴ of the coordinates that went in.
const ROUNDING: f32 = 64.0 / (1 << 24) as f32;

/// Coordinates past this could overflow in a chunk's test.
const FAR: f32 = 1e15;

#[derive(Default)]
pub(super) struct WorldChunks {
    /// Indices into the world's jobs: the jobs no chunk may skip, then each chunk's.
    members: Vec<u32>,
    /// How many of the leading members belong to no chunk.
    loose: usize,
    chunks: Vec<Chunk>,
    /// One bit per job, set when the frame has to test it.
    marks: Vec<u64>,
}

struct Chunk {
    /// The box around the members' centers, and their largest radius.
    center: Vec3,
    half: Vec3,
    radius: f32,
    /// The largest of the members' [`super::Program::reach`].
    reach: [f32; 2],
    /// One past the chunk's last member. It starts where the previous one ends.
    end: usize,
    /// Whether a view may reach it this frame.
    seen: bool,
}

impl WorldChunks {
    pub(super) fn heap_bytes(&self) -> usize {
        self.members.capacity() * size_of::<u32>()
            + self.chunks.capacity() * size_of::<Chunk>()
            + self.marks.capacity() * size_of::<u64>()
    }

    /// Groups `jobs` by where they are and how large.
    pub(super) fn rebuild(&mut self, jobs: &[WorldJob]) {
        self.members.clear();
        self.chunks.clear();
        self.marks.clear();
        self.marks.resize(jobs.len().div_ceil(64), 0);
        // One job that is always drawn would keep the rest of its chunk, so those stay out.
        let loose = |job: &WorldJob| {
            let bounded = job.center.abs().max_element() < FAR && job.radius.abs() < FAR;
            !(bounded && job.center.is_finite() && job.reach.iter().all(|&r| r < f32::INFINITY))
        };
        // The sort reads positions many times over: keep them apart from the large jobs.
        let mut places = Vec::with_capacity(jobs.len());
        for (index, job) in jobs.iter().enumerate() {
            if loose(job) {
                self.members.push(index as u32);
            } else {
                places.push((job.center.extend(job.radius), index as u32));
            }
        }
        self.loose = self.members.len();
        split(&mut places, &mut |places, low, high| {
            let mut reach = [f32::NEG_INFINITY; 2];
            for &(_, member) in places {
                let job = jobs[member as usize].reach;
                reach = [reach[0].max(job[0]), reach[1].max(job[1])];
                self.members.push(member);
            }
            self.chunks.push(Chunk {
                center: ((low + high) * 0.5).truncate(),
                half: ((high - low) * 0.5).truncate(),
                radius: high.w,
                reach,
                end: self.members.len(),
                seen: false,
            });
        });
    }

    /// Finds the jobs a frame has to test: every job that reaches a view, and its neighbours.
    pub(super) fn mark(&mut self, visibility: Option<&Visibility>, cascades: usize) {
        let mut all = true;
        for chunk in &mut self.chunks {
            chunk.seen = visibility.is_none_or(|visibility| {
                reaches_a_view(&visibility.chunk_clearance(chunk), chunk.reach, cascades)
            });
            all &= chunk.seen;
        }
        if all {
            // Nothing to skip: do not pay for each job's bit.
            self.marks.fill(u64::MAX);
            if let Some(last) = self.marks.last_mut() {
                *last >>= self.members.len().wrapping_neg() % 64;
            }
            return;
        }
        self.marks.fill(0);
        let mut start = 0;
        let chunks = self.chunks.iter().map(|chunk| (chunk.seen, chunk.end));
        for (seen, end) in std::iter::once((true, self.loose)).chain(chunks) {
            if seen {
                for &member in &self.members[start..end] {
                    self.marks[member as usize / 64] |= 1 << (member % 64);
                }
            }
            start = end;
        }
    }

    /// The marked jobs in ascending order, which is batch order.
    pub(super) fn marked(&self) -> impl Iterator<Item = usize> + '_ {
        let mut words = self.marks.iter();
        let (mut bits, mut next) = (0_u64, 0);
        std::iter::from_fn(move || {
            while bits == 0 {
                bits = *words.next()?;
                next += 64;
            }
            let index = next - 64 + bits.trailing_zeros() as usize;
            bits &= bits - 1;
            Some(index)
        })
    }
}

/// Halves `places` along the axis they spread most on until each part fits a chunk, and hands
/// each part over with its bounds. The radius counts as an axis, so a few large meshes do not
/// widen the chunks of small ones.
fn split(places: &mut [(Vec4, u32)], chunk: &mut impl FnMut(&[(Vec4, u32)], Vec4, Vec4)) {
    if places.is_empty() {
        return;
    }
    let (mut low, mut high) = (Vec4::INFINITY, Vec4::NEG_INFINITY);
    for &(point, _) in &*places {
        low = low.min(point);
        high = high.max(point);
    }
    if places.len() <= CHUNK {
        chunk(places, low, high);
        return;
    }
    let axis = (high - low).max_position();
    // Whole chunks on the left, so only the last one is partly filled.
    let middle = places.len().div_ceil(CHUNK).div_ceil(2) * CHUNK;
    places.select_nth_unstable_by(middle, |a, b| {
        a.0[axis].total_cmp(&b.0[axis]).then(a.1.cmp(&b.1))
    });
    let (left, right) = places.split_at_mut(middle);
    split(left, chunk);
    split(right, chunk);
}

impl Visibility {
    /// At least the [`clearance`](Self::clearance) of every member, in each view.
    fn chunk_clearance(&self, chunk: &Chunk) -> [f32; VIEWS] {
        let size = (chunk.center.abs() + chunk.half).element_sum();
        self.each_view(
            |plane| {
                plane.dot(chunk.center.extend(1.0))
                    + plane.truncate().abs().dot(chunk.half)
                    + (size + plane.w.abs()) * ROUNDING
            },
            chunk.radius,
            |eye| {
                let outside = ((eye - chunk.center).abs() - chunk.half).max(Vec3::ZERO);
                outside.length() - (size + eye.abs().element_sum()) * ROUNDING
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use glam::{Mat4, Quat, camera::rh::proj::directx};

    use super::*;
    use crate::{
        Preset,
        renderer::Instance,
        shadows::{ShadowFrame, ShadowSettings, frustum},
    };

    /// Repeatable numbers from 0 to 1.
    struct Noise(u32);

    impl Noise {
        fn unit(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as f32 / (1 << 24) as f32
        }

        fn point(&mut self) -> Vec3 {
            Vec3::new(self.unit(), self.unit(), self.unit()) * 2.0 - 1.0
        }
    }

    fn job(order: usize, center: Vec3, radius: f32, reach: [f32; 2]) -> WorldJob {
        WorldJob {
            key: (0, 0, 0, None, 0, false),
            instance: Instance::new(Mat4::IDENTITY, None, Default::default(), [0; 3]),
            mesh: order,
            center,
            radius,
            reach,
            can_occlude: true,
            transparent: false,
            order,
        }
    }

    /// A camera at `eye` with sun cascades and local light faces around it.
    fn views(noise: &mut Noise, eye: Vec3, cascades: usize, faces: usize) -> Visibility {
        let mut turn = |at: Vec3| {
            let axis = noise.point().normalize_or(Vec3::Y);
            Mat4::from_quat(Quat::from_axis_angle(axis, noise.unit() * 6.0))
                * Mat4::from_translation(-at)
        };
        let mut shadow = ShadowFrame::default();
        let sun = turn(eye);
        for (i, cascade) in shadow.cascades.iter_mut().enumerate() {
            let half = 6.0 * (i + 1) as f32;
            cascade.clip = directx::orthographic(-half, half, -half, half, 0.0, 80.0) * sun;
            cascade.texel_size = 0.01;
        }
        let settings = ShadowSettings {
            count: cascades,
            ..ShadowSettings::for_preset(Preset::High)
        };
        let camera = directx::perspective(1.1, 1.6, 0.1, 60.0) * turn(eye);
        let distance = (faces % 2 == 1).then_some(25.0);
        let mut views = Visibility::new(camera, &shadow, settings, Some(eye), distance);
        for (face, planes) in views.local.iter_mut().enumerate().take(faces) {
            let light = directx::perspective(1.57, 1.0, 0.05, 12.0) * turn(eye + face as f32);
            *planes = frustum(light);
        }
        views.faces = faces;
        views
    }

    fn reaching(jobs: &[WorldJob], views: &Visibility, cascades: usize) -> Vec<usize> {
        let reaches = |job: &WorldJob| {
            let clearance = views.clearance(job.center, job.radius);
            reaches_a_view(&clearance, job.reach, cascades)
        };
        (0..jobs.len()).filter(|&i| reaches(&jobs[i])).collect()
    }

    /// Checks chunks against testing every job, and returns (jobs marked, jobs reaching).
    fn compare(jobs: &[WorldJob], views: &Visibility, cascades: usize) -> (usize, usize) {
        let mut chunks = WorldChunks::default();
        chunks.rebuild(jobs);
        let mut members = chunks.members.clone();
        members.sort_unstable();
        assert!(members.into_iter().eq(0..jobs.len() as u32));

        let before = chunks.heap_bytes();
        chunks.mark(None, cascades);
        assert!(chunks.marked().eq(0..jobs.len()), "warmup takes every job");
        chunks.mark(Some(views), cascades);
        assert_eq!(chunks.heap_bytes(), before, "marking allocates nothing");

        let reaches = |&index: &usize| {
            let clearance = views.clearance(jobs[index].center, jobs[index].radius);
            reaches_a_view(&clearance, jobs[index].reach, cascades)
        };
        let marked = chunks.marked().count();
        let kept: Vec<_> = chunks.marked().filter(reaches).collect();
        let all = reaching(jobs, views, cascades);
        assert_eq!(kept, all, "the same jobs in the same order");
        (marked, all.len())
    }

    #[test]
    fn chunks_select_the_jobs_that_testing_every_one_selects() {
        let mut noise = Noise(7);
        let (mut marked, mut reaching, mut total) = (0, 0, 0);
        for round in 0..120 {
            // Far from the origin a coordinate has few digits left below a metre.
            let origin = noise.point() * [0.0, 100.0, 1e4, 1e6][round % 4];
            let cascades = round % 5;
            let faces = [0, 1, 6, 12][round / 5 % 4];
            let views = views(&mut noise, origin, cascades, faces);
            let count = [1, 63, 64, 65, 129, 4000][round % 6];
            let jobs: Vec<_> = (0..count)
                .map(|i| {
                    let radius = noise.unit().powi(8) * 20.0;
                    let reach = [[0.0, 0.0], [0.5, 0.0], [0.0, f32::NEG_INFINITY]][i % 3];
                    // A wide, low world, as a level is.
                    let offset = noise.point() * Vec3::new(300.0, 15.0, 300.0);
                    job(i, origin + offset, radius, reach)
                })
                .collect();
            let (tested, kept) = compare(&jobs, &views, cascades + faces);
            if count == 4000 {
                marked += tested;
                reaching += kept;
                total += count;
            }
        }
        assert!(reaching > 0, "some jobs reach a view");
        assert!(marked * 2 < total, "chunks skip most: {marked} of {total}");
    }

    #[test]
    fn chunks_keep_a_job_that_only_touches_a_view() {
        let mut noise = Noise(11);
        let (mut touching, mut missing) = (0, 0);
        for round in 0..4000 {
            let origin = noise.point() * [1.0, 100.0, 1e4, 1e6][round % 4];
            let mut views = views(&mut noise, origin, 0, 0);
            if round % 8 >= 4 {
                // Past the draw distance instead of a plane.
                views.draw_distance = Some(5.0);
            }
            let center = origin + noise.point() * 100.0;
            let clearance = views.clearance(center, 0.0)[0];
            // The radius that brings the job to the edge, or one step short of it.
            let mut radius = (-clearance).max(0.0);
            if round % 2 == 1 {
                radius = radius.next_down().max(0.0);
            }
            let edge = job(0, center, radius, [0.0; 2]);
            // Its neighbour lies away from the view along every axis, so the job sits on the
            // corner of the chunk that the test measures from.
            let depth = |plane: &&Vec4| plane.dot(center.extend(1.0));
            let nearest = views
                .main
                .iter()
                .min_by(|a, b| depth(a).total_cmp(&depth(b)));
            let inward = if views.draw_distance.is_some() {
                origin - center
            } else {
                nearest.unwrap().truncate()
            };
            let away = -inward.signum() * (Vec3::ONE + noise.point() * 0.9);
            let behind = job(1, center + away, 0.0, [0.0; 2]);
            let (_, kept) = compare(&[edge, behind], &views, 0);
            touching += kept.min(1);
            missing += 1 - kept.min(1);
        }
        assert!(touching > 0 && missing > 0, "{touching} {missing}");
    }

    #[test]
    fn jobs_without_usable_bounds_are_never_skipped() {
        let mut noise = Noise(3);
        let views = views(&mut noise, Vec3::ZERO, 2, 1);
        let away = Vec3::splat(5000.0);
        let mut jobs: Vec<_> = (0..200)
            .map(|i| job(i, away + noise.point(), 0.5, [0.0; 2]))
            .collect();
        jobs[20].center = Vec3::NAN;
        jobs[50].center.y = f32::NAN;
        jobs[90].radius = f32::INFINITY;
        jobs[130].radius = f32::NAN;
        jobs[150].reach = [f32::INFINITY, 0.0];
        jobs[170].reach = [f32::NEG_INFINITY, f32::INFINITY];
        jobs[199].center.x = f32::INFINITY;
        let mut chunks = WorldChunks::default();
        chunks.rebuild(&jobs);
        chunks.mark(Some(&views), 3);
        let marked: Vec<_> = chunks.marked().collect();
        assert_eq!(marked, [20, 50, 90, 130, 150, 170, 199]);
        compare(&jobs, &views, 3);

        chunks.rebuild(&[]);
        chunks.mark(Some(&views), 3);
        assert_eq!(chunks.marked().count(), 0);
    }
}
