//! Tick-based remote entity sampling, including deferred slots and extrapolation.

use crate::{
    baseline::{BASELINES, Baselines},
    frame::{Entity, Frame},
    slots::{NetId, Slots},
};
use amper_core::{Tick, Vec2, det};
use arrayvec::ArrayVec;

pub const MAX_EXTRAPOLATION: f32 = 6.0;

#[derive(Clone, Copy, Debug, Default)]
pub enum Extrapolation {
    /// Use the last two authoritative samples.
    #[default]
    Linear,
    /// A burst of motion at a known speed: continue at `velocity` (metres per second) and stop
    /// after `remaining` metres.
    Dash { velocity: Vec2, remaining: f32 },
    /// A ballistic or scripted path the game knows in advance: continue at `velocity` until the
    /// `end` tick.
    Projectile { velocity: Vec2, end: Tick },
    /// Do not extrapolate.
    Stationary,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Motion {
    /// Pose at the requested snapshot tick, in metres.
    pub position: Vec2,
    /// Angle in turns.
    pub angle: f32,
    pub extrapolation: Extrapolation,
}

#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub min: Vec2,
    pub max: Vec2,
}

impl Default for Bounds {
    fn default() -> Self {
        Self {
            min: Vec2::new(f32::NEG_INFINITY, f32::NEG_INFINITY),
            max: Vec2::new(f32::INFINITY, f32::INFINITY),
        }
    }
}

impl Bounds {
    fn clamp(self, p: Vec2) -> Vec2 {
        Vec2::new(
            det::clamp(p.x, self.min.x, self.max.x),
            det::clamp(p.y, self.min.y, self.max.y),
        )
    }
}

pub struct Sampled<E> {
    pub entity: E,
    pub motion: Option<Motion>,
    pub held: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InterpolationCounters {
    pub holds: u64,
    pub stale_samples: u64,
}

pub struct Interpolated<F, U, X, const NU: usize = 128, const NX: usize = 128> {
    pub fixed: Option<F>,
    pub units: [Option<Sampled<U>>; NU],
    pub effects: [Option<Sampled<X>>; NX],
    pub spawned: Vec<NetId>,
    pub despawned: Vec<NetId>,
}

impl<F, U, X, const NU: usize, const NX: usize> Default for Interpolated<F, U, X, NU, NX> {
    fn default() -> Self {
        Self {
            fixed: None,
            units: std::array::from_fn(|_| None),
            effects: std::array::from_fn(|_| None),
            spawned: Vec::with_capacity(NU + NX),
            despawned: Vec::with_capacity(NU + NX),
        }
    }
}

impl<F: Clone, U: Entity, X: Entity, const NU: usize, const NX: usize>
    Interpolated<F, U, X, NU, NX>
{
    pub(crate) fn clear(&mut self) {
        self.fixed = None;
        self.units.fill_with(|| None);
        self.effects.fill_with(|| None);
        self.spawned.clear();
        self.despawned.clear();
    }

    pub fn sample(
        &mut self,
        snapshots: &Baselines<Frame<F, U, X, NU, NX>>,
        tick: f64,
        bounds: Bounds,
    ) -> u64 {
        self.spawned.clear();
        self.despawned.clear();
        let frames: ArrayVec<_, BASELINES> = snapshots.iter().collect();
        let (past, future) =
            frames.split_at(frames.partition_point(|entry| f64::from(entry.tick) <= tick));
        // A replacement keyframe can discard every sample before the render
        // clock. Keep the displayed view until its replacement is due.
        if past.is_empty() && !future.is_empty() && self.fixed.is_some() {
            let mut holds = 0;
            for sample in self.units.iter_mut().flatten() {
                sample.held = true;
                holds += 1;
            }
            for sample in self.effects.iter_mut().flatten() {
                sample.held = true;
                holds += 1;
            }
            return holds;
        }
        self.fixed = past
            .last()
            .or_else(|| future.first())
            .map(|entry| entry.view.fixed.clone());
        let mut holds = 0;
        for (slot, out) in self.units.iter_mut().enumerate() {
            let shown = out.take();
            let from = shown.as_ref().map(|sample| sample.entity.net_id());
            let sampled = sample_slot(
                shown,
                past.iter()
                    .rev()
                    .map(|entry| (entry.tick, &entry.view.units)),
                future.iter().map(|entry| (entry.tick, &entry.view.units)),
                slot,
                tick,
                bounds,
            );
            replace(
                out,
                from,
                sampled,
                &mut holds,
                &mut self.spawned,
                &mut self.despawned,
            );
        }
        for (slot, out) in self.effects.iter_mut().enumerate() {
            let shown = out.take();
            let from = shown.as_ref().map(|sample| sample.entity.net_id());
            let sampled = sample_slot(
                shown,
                past.iter()
                    .rev()
                    .map(|entry| (entry.tick, &entry.view.effects)),
                future.iter().map(|entry| (entry.tick, &entry.view.effects)),
                slot,
                tick,
                bounds,
            );
            replace(
                out,
                from,
                sampled,
                &mut holds,
                &mut self.spawned,
                &mut self.despawned,
            );
        }
        holds
    }
}

fn replace<E: Entity>(
    out: &mut Option<Sampled<E>>,
    from: Option<NetId>,
    next: Option<Sampled<E>>,
    holds: &mut u64,
    spawned: &mut Vec<NetId>,
    despawned: &mut Vec<NetId>,
) {
    let into = next.as_ref().map(|sample| sample.entity.net_id());
    if from != into {
        spawned.extend(into);
        despawned.extend(from);
    }
    *holds += u64::from(next.as_ref().is_some_and(|sample| sample.held));
    *out = next;
}

fn sample_slot<'a, E: Entity + 'a, const N: usize>(
    shown: Option<Sampled<E>>,
    mut past: impl Iterator<Item = (Tick, &'a Slots<E, N>)>,
    mut future: impl Iterator<Item = (Tick, &'a Slots<E, N>)>,
    slot: usize,
    render: f64,
    bounds: Bounds,
) -> Option<Sampled<E>> {
    // Stale records did not carry a fresh sample. An empty, non-stale record
    // still bounds the entity's lifetime, so the search stops there.
    let fresh = |(_, table): &(Tick, &Slots<E, N>)| !table.stale[slot];
    let entity = |(tick, table): (Tick, &'a Slots<E, N>)| {
        table.entities[slot].as_ref().map(|entity| (tick, entity))
    };
    let mut newest = None;
    let Some(older) = past.find(|entry| {
        newest.get_or_insert(*entry);
        fresh(entry)
    }) else {
        // Deferred in every view the client still has. What is shown stays; what is not shown
        // may have despawned before, so it waits for a fresh sample. The record is empty if the
        // server built on a view from before the spawn.
        let waiting = entity(newest?);
        return shown
            .filter(|shown| {
                waiting.is_none_or(|(_, entity)| entity.net_id() == shown.entity.net_id())
            })
            .map(|shown| Sampled {
                held: true,
                ..shown
            });
    };
    let older = entity(older)?;
    let next = future.find(fresh);
    let newer = next.and_then(entity);
    let previous = if next.is_none() && render > f64::from(older.0) {
        past.find(fresh).and_then(entity)
    } else {
        None
    };
    sample_motion(previous, older, newer, next.is_some(), render, bounds)
}

fn sample_motion<E: Entity>(
    previous: Option<(Tick, &E)>,
    older: (Tick, &E),
    newer: Option<(Tick, &E)>,
    has_newer: bool,
    render: f64,
    bounds: Bounds,
) -> Option<Sampled<E>> {
    let (tick, entity) = older;
    let interpolation = newer
        .filter(|(later, next)| *later > tick && next.net_id() == entity.net_id())
        .map(|(later, next)| {
            let fraction =
                ((render - f64::from(tick)) / f64::from(later - tick)).clamp(0.0, 1.0) as f32;
            (later, next, fraction)
        });
    let mut held = false;
    let motion = entity.motion(tick).map(|mut motion| {
        if let Some((later, next, fraction)) = interpolation {
            if let Some(next) = next.motion(later) {
                motion.position = motion.position + (next.position - motion.position) * fraction;
                let turn = (next.angle - motion.angle + 0.5).rem_euclid(1.0) - 0.5;
                motion.angle = (motion.angle + turn * fraction).rem_euclid(1.0);
            }
        } else if !has_newer && render > f64::from(tick) {
            let ahead = (render - f64::from(tick)) as f32;
            held = ahead > MAX_EXTRAPOLATION
                && matches!(
                    motion.extrapolation,
                    Extrapolation::Linear | Extrapolation::Dash { .. }
                );
            let offset = match motion.extrapolation {
                Extrapolation::Linear => previous
                    .filter(|(prior, old)| *prior < tick && old.net_id() == entity.net_id())
                    .and_then(|(prior, old)| {
                        old.motion(prior).map(|old| {
                            (motion.position - old.position)
                                * (det::min(ahead, MAX_EXTRAPOLATION) / (tick - prior) as f32)
                        })
                    })
                    .unwrap_or(Vec2::ZERO),
                Extrapolation::Dash {
                    velocity,
                    remaining,
                } => (velocity * (det::min(ahead, MAX_EXTRAPOLATION) / 60.0))
                    .clamp_length(det::max(remaining, 0.0)),
                Extrapolation::Projectile { velocity, end } => {
                    velocity * (det::min(ahead, end.saturating_sub(tick) as f32) / 60.0)
                }
                Extrapolation::Stationary => Vec2::ZERO,
            };
            motion.position = bounds.clamp(motion.position + offset);
        }
        motion
    });
    Some(Sampled {
        entity: interpolation.map_or_else(
            || entity.clone(),
            |(_, next, fraction)| entity.interpolate(next, fraction),
        ),
        motion,
        held,
    })
}
