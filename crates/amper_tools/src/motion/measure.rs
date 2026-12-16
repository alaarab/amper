//! Accumulate per-movement foot slip, pose and root motion statistics.

use std::collections::VecDeque;

use amper_anim::trace::{DrawnRoot, Motion};
use amper_client_core::glam::Vec3;
use serde::Deserialize;

use super::course::Move;

#[derive(Deserialize)]
pub(super) struct Gates {
    pub slip_p90_percent: f32,
    pub bone_over_28_per_10s: f64,
    pub bone_over_60_per_10s: f64,
    pub hip_over_6cm_per_10s: f64,
    pub pivot_hip_metres: f32,
    pub dash_exit_degrees: f32,
    pub dash_speed_ratio: f32,
    pub root_freezes: usize,
    pub catch_up_ratio: f32,
    pub world_jumps: usize,
    pub drawn_tick_rate: f64,
    pub contact_step_pairs: usize,
    #[serde(default, alias = "complete_heroes")]
    pub required_units: Vec<String>,
}

pub(super) struct Measures {
    pub buckets: [Bucket; Move::ALL.len()],
    pub total: Bucket,
    pub freezes: usize,
    pub catch_up: f32,
    pub dash_ratio: f32,
    pub tick_rate: f64,
    pub jumps: usize,
    pub step_pairs: usize,
    samples: VecDeque<(f64, [[Vec3; 2]; 2])>,
    planted: [Option<usize>; 2],
    root: Option<DrawnRoot>,
    previous_step: Option<(f32, f32)>,
    reference: f32,
    previous_hip: Option<Vec3>,
}

pub(super) struct Bucket {
    pub seconds: f64,
    pub over_28: usize,
    pub over_60: usize,
    pub hips_over_6: usize,
    pub world_hips_over_6: usize,
    pub worst_hip: f32,
    pub worst_bone: f32,
    slip: [usize; 81],
}

impl Default for Bucket {
    fn default() -> Self {
        Self {
            seconds: 0.0,
            over_28: 0,
            over_60: 0,
            hips_over_6: 0,
            world_hips_over_6: 0,
            worst_hip: 0.0,
            worst_bone: 0.0,
            slip: [0; 81],
        }
    }
}

impl Bucket {
    fn add(&mut self, m: &Motion, hip_step: f32, dt: f64, slip: [Option<f32>; 2]) {
        if !m.strike {
            self.seconds += dt;
            self.over_28 += usize::from(m.bone_step_degrees > 28.0);
            self.over_60 += usize::from(m.bone_step_degrees > 60.0);
            self.hips_over_6 += usize::from(hip_step > 0.06);
            self.world_hips_over_6 += usize::from(m.hip_step > 0.06);
            self.worst_hip = self.worst_hip.max(hip_step);
            self.worst_bone = self.worst_bone.max(m.bone_step_degrees);
        }
        for slip in slip.into_iter().flatten() {
            self.slip[((slip * 40.0) as usize).min(80)] += 1;
        }
    }

    /// Estimate 90th-percentile foot slip as a percentage of reference speed using 2.5-point bin
    /// midpoints. No samples yield `None` and the final bin includes all values at or above
    /// 200%.
    pub fn p90(&self) -> Option<f32> {
        let mut rank = (self.slip.iter().sum::<usize>() * 9).div_ceil(10);
        if rank == 0 {
            return None;
        }
        self.slip
            .iter()
            .position(|&count| {
                rank = rank.saturating_sub(count);
                rank == 0
            })
            .map(|bin| (bin as f32 + 0.5) * 2.5)
    }

    /// Normalize an event count to ten seconds of observed time, flooring the divisor at machine
    /// epsilon.
    pub fn rate(&self, count: usize) -> f64 {
        count as f64 * 10.0 / self.seconds.max(f64::EPSILON)
    }
}

impl Measures {
    /// Start empty movement buckets with an initial reference run speed in metres per second.
    pub fn new(run_speed: f32) -> Self {
        Self {
            buckets: std::array::from_fn(|_| Bucket::default()),
            total: Bucket::default(),
            freezes: 0,
            catch_up: 0.0,
            dash_ratio: 0.0,
            tick_rate: 1.0,
            jumps: 0,
            step_pairs: 0,
            samples: VecDeque::with_capacity(256),
            planted: [None; 2],
            root: None,
            previous_step: None,
            reference: run_speed,
            previous_hip: None,
        }
    }

    /// Record a drawn frame in the movement and overall totals using elapsed seconds. Each foot
    /// yields a slip speed ratio when measurable.
    pub fn add(&mut self, m: &Motion, root: DrawnRoot, kind: Move, dt: f64) -> [Option<f32>; 2] {
        let slip = self.slip(root.time, dt, m, kind);
        // Measure pose discontinuity independently of legitimate root translation.
        let hip = m.hip - m.root;
        let hip_step = self
            .previous_hip
            .replace(hip)
            .map_or(0.0, |old| hip.distance(old));
        self.buckets[kind as usize].add(m, hip_step, dt, slip);
        self.total.add(m, hip_step, dt, slip);
        if let Some(previous) = self.root.replace(root)
            && dt > 0.0
        {
            let sim = previous.simulated.distance(root.simulated);
            let drawn = previous.drawn.distance(root.drawn);
            if root.hit_stop && sim > 1e-5 && drawn <= 1e-5 {
                self.freezes += 1;
            }
            if sim > 1e-5 {
                if previous.hit_stop && !root.hit_stop {
                    self.catch_up = self.catch_up.max(drawn / sim);
                }
                if kind == Move::Dash {
                    self.dash_ratio = self.dash_ratio.max(drawn / sim);
                }
                if let Some((old_sim, old_drawn)) = self.previous_step
                    && (sim - old_sim).abs() <= sim * 0.03
                    && ((old_drawn < sim * 0.1 && drawn > sim * 1.9)
                        || (drawn < sim * 0.1 && old_drawn > sim * 1.9))
                {
                    self.step_pairs += 1;
                }
                self.previous_step = Some((sim, drawn));
            } else {
                self.previous_step = None;
            }
            self.jumps += usize::from(
                (root.drawn - previous.drawn - (root.simulated - previous.simulated)).length()
                    > 0.001,
            );
            let rate = (root.tick - previous.tick) / (60.0 * dt);
            if (rate - 1.0).abs() > (self.tick_rate - 1.0).abs() {
                self.tick_rate = rate;
            }
        }
        slip
    }

    fn slip(&mut self, time: f64, dt: f64, m: &Motion, kind: Move) -> [Option<f32>; 2] {
        let previous = self.samples.back().map(|&(_, feet)| feet);
        if self.samples.len() == 256 {
            self.samples.pop_front();
        }
        self.samples.push_back((time, m.feet));
        while self.samples.front().is_some_and(|&(at, _)| time - at > 0.7) {
            self.samples.pop_front();
        }
        if kind == Move::Run && m.speed > 0.3 {
            self.reference += 0.02 * (m.speed - self.reference);
        }
        let reference = if m.speed > 0.3 && kind != Move::Pivot {
            m.speed
        } else {
            self.reference
        };
        std::array::from_fn(|side| {
            let mut planted = None;
            let mut lowest = 0.02;
            for bone in 0..2 {
                let floor = self
                    .samples
                    .iter()
                    .map(|&(_, feet)| feet[side][bone].y)
                    .fold(f32::INFINITY, f32::min);
                let above = m.feet[side][bone].y - floor;
                if above <= 0.02 && (planted.is_none() || above < lowest) {
                    lowest = above;
                    planted = Some(bone);
                }
            }
            let old = std::mem::replace(&mut self.planted[side], planted);
            if let (Some(bone), Some(previous)) = (planted, previous)
                && dt > 0.0
                && old == planted
            {
                let shift = m.feet[side][bone] - previous[side][bone];
                Some(Vec3::new(shift.x, 0.0, shift.z).length() / dt as f32 / reference)
            } else {
                None
            }
        })
    }
}
