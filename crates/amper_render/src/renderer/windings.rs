//! Sorts copies of one mesh by winding, so that both sides draw in few batches.
#![allow(clippy::disallowed_types, reason = "lookup only, never iterated")]
use std::{collections::HashMap, hash::BuildHasherDefault};

use glam::Vec3;

use crate::shadows::Mark;

/// Gives each copy a batch of its own winding, for passes that settle by depth.
///
/// Only a tie in depth can show that the order changed. Copies at one point tie everywhere, so
/// there a later copy never gets an earlier batch. Two batches hold everything else.
pub(super) struct Windings {
    /// Points within a cell count as one. A mirrored transform can round differently.
    cell: f32,
    /// The batch of the last copy at each point. The points of one copy have a kind each.
    last: HashMap<(usize, [u32; 3]), u32, BuildHasherDefault<Mark>>,
}

impl Windings {
    /// `radius` is the smallest one among the copies.
    pub(super) fn new(radius: f32) -> Self {
        Self {
            cell: (radius / 16.0).max(f32::MIN_POSITIVE),
            last: HashMap::default(),
        }
    }

    /// The batch of the next copy in submission order. Ordinary copies get even numbers and
    /// mirrored ones odd numbers.
    pub(super) fn batch(&mut self, mirrored: bool, points: &[Vec3]) -> u32 {
        // The sum turns a negative zero into the other one.
        let cell = |point: Vec3| (point.floor() + Vec3::ZERO).to_array().map(f32::to_bits);
        let mut batch = u32::from(mirrored);
        for (kind, &point) in points.iter().enumerate() {
            let point = point / self.cell;
            // A point near a border looks into the cells beyond it too.
            let low = cell(point - Vec3::splat(0.125));
            let high = cell(point + Vec3::splat(0.125));
            for corner in 0..8 {
                let far = [0, 1, 2].map(|axis| (corner >> axis) & 1 == 1);
                if (0..3).any(|axis| far[axis] && low[axis] == high[axis]) {
                    continue;
                }
                let near = [0, 1, 2].map(|axis| if far[axis] { high[axis] } else { low[axis] });
                if let Some(&last) = self.last.get(&(kind, near)) {
                    let turned = last % 2 != u32::from(mirrored);
                    batch = batch.max(last + u32::from(turned));
                }
            }
        }
        for (kind, &point) in points.iter().enumerate() {
            self.last.insert((kind, cell(point / self.cell)), batch);
        }
        batch
    }
}

#[test]
fn alternating_copies_take_two_batches() {
    let mut windings = Windings::new(0.5);
    for i in 0..500 {
        let mirrored = i % 2 == 1;
        let place = Vec3::new(i as f32 * 0.7 - 200.0, 0.0, (i / 20) as f32);
        assert_eq!(
            windings.batch(mirrored, &[place, place + Vec3::Y]),
            u32::from(mirrored)
        );
    }
}

#[test]
fn copies_at_one_point_keep_their_order() {
    let mut windings = Windings::new(0.5);
    let place = Vec3::new(3.0, 0.0, -2.0);
    let sides = [false, true, true, false, false, true];
    let batches = sides.map(|mirrored| windings.batch(mirrored, &[place]));
    assert_eq!(batches, [0, 1, 1, 2, 2, 3]);
    // The point lies on a border between cells, and rounding can move it over.
    let rounded = place - Vec3::splat(1e-5);
    assert_eq!(windings.batch(false, &[rounded]), 4);
    assert_eq!(windings.batch(true, &[place + Vec3::X]), 1);
    // Meeting at either point counts, but not one copy's first at another's second.
    let mut windings = Windings::new(0.5);
    let [a, b, c] = [Vec3::ZERO, Vec3::X, Vec3::Z];
    assert_eq!(windings.batch(true, &[a, b]), 1);
    assert_eq!(windings.batch(false, &[c, b]), 2);
    assert_eq!(windings.batch(false, &[b, a]), 0);
}
