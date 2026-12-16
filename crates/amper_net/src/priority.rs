//! Snapshot budgeting. The committed baseline is exactly the decoded partial view.

use crate::{
    event_ring::{EVENT_BUDGET, EventRing, EventWire},
    frame::{Cue, Frame, MAX_CUES, Record, Sections, record_count_bits, write_deferred},
    header::{Protocol, SnapshotHeader},
    slots::{QPos, Slots, slot_bits},
    transport::MAX_DATAGRAM,
};
use amper_core::{
    det,
    wire::{BitWriter, Delta, Full, WireCx},
};

use crate::frame::Entity;

#[derive(Clone, Copy, Debug, Default)]
pub struct SnapshotWork {
    pub length: usize,
    pub sections: Sections,
    pub deferred: usize,
    pub cues_dropped: usize,
    pub last_event: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotFull {
    Checkpoint,
    Body,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Table {
    Units,
    Effects,
    Cues,
}

struct Candidate {
    table: Table,
    slot: usize,
    score: f32,
}

pub(crate) const MAX_PENDING_CUES: usize = 256;

pub struct Priority<const NU: usize, const NX: usize> {
    units: [f32; NU],
    effects: [f32; NX],
    candidates: Vec<Candidate>,
}

impl<const NU: usize, const NX: usize> Default for Priority<NU, NX> {
    fn default() -> Self {
        Self {
            units: [0.0; NU],
            effects: [0.0; NX],
            candidates: Vec::with_capacity(NU + NX + MAX_PENDING_CUES),
        }
    }
}

impl<const NU: usize, const NX: usize> Priority<NU, NX> {
    pub(crate) fn weights(&self) -> ([f32; NU], [f32; NX]) {
        (self.units, self.effects)
    }

    pub(crate) fn restore_weights(&mut self, weights: ([f32; NU], [f32; NX])) {
        (self.units, self.effects) = weights;
    }
    pub fn clear(&mut self) {
        self.units.fill(0.0);
        self.effects.fill(0.0);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encode<F: Delta, U: Entity, X: Entity, E: EventWire>(
        &mut self,
        bytes: &mut [u8],
        protocol: Protocol,
        header: SnapshotHeader,
        base_tick: u32,
        base: &Frame<F, U, X, NU, NX>,
        current: &Frame<F, U, X, NU, NX>,
        focus: QPos,
        events: &EventRing<E>,
        cues: &[Cue<E>],
        cx: &WireCx,
        decoded: &mut Frame<F, U, X, NU, NX>,
    ) -> Result<SnapshotWork, SnapshotFull> {
        let budget = bytes.len().min(MAX_DATAGRAM);
        let mut w = BitWriter::new(&mut bytes[..budget]);
        header
            .write(&mut w, protocol, base_tick)
            .map_err(|_| SnapshotFull::Checkpoint)?;
        let header_bits = w.bits();
        current
            .fixed
            .write_change(&base.fixed, &mut w, cx)
            .map_err(|_| SnapshotFull::Checkpoint)?;
        let fixed_bits = w.bits() - header_bits;
        if w.bits().div_ceil(8) > budget.saturating_sub(200) {
            return Err(SnapshotFull::Checkpoint);
        }

        self.candidates.clear();
        let mut units = TableWork::new(
            Table::Units,
            &base.units,
            &current.units,
            &self.units,
            focus,
            &mut self.candidates,
        );
        let mut effects = TableWork::new(
            Table::Effects,
            &base.effects,
            &current.effects,
            &self.effects,
            focus,
            &mut self.candidates,
        );
        let mut cue_count = 0;
        let mut reserved = units.bits() + effects.bits() + 6;
        let mut remaining = budget * 8 - w.bits();
        if reserved + 1 > remaining {
            return Err(SnapshotFull::Body);
        }
        let mut event_bytes = [0; EVENT_BUDGET];
        let mut event_writer = BitWriter::new(&mut event_bytes);
        let (event_count, last_event) = write_events(
            &mut event_writer,
            events,
            header.tick,
            remaining - reserved,
            cx,
        );
        let first_event = events.iter().next().map(|event| event.seq);
        let start = w.bits();
        w.write_bool(event_count != 0).map_err(body_full)?;
        if event_count != 0 {
            w.write_bits(first_event.expect("nonempty event ring").into(), 16)
                .map_err(body_full)?;
            w.write_bits((event_count - 1) as u64, 6)
                .map_err(body_full)?;
            w.write_stream(event_writer.as_bytes(), event_writer.bits())
                .map_err(body_full)?;
        }
        let event_bits = w.bits() - start;
        remaining -= event_bits;

        self.candidates
            .extend(
                cues.iter()
                    .take(MAX_CUES)
                    .enumerate()
                    .map(|(slot, cue)| Candidate {
                        table: Table::Cues,
                        slot,
                        score: finite(cue.priority),
                    }),
            );
        self.candidates.sort_unstable_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(a.table.cmp(&b.table))
                .then(a.slot.cmp(&b.slot))
        });

        let mut unit_buf = [0; MAX_DATAGRAM];
        let mut effect_buf = [0; MAX_DATAGRAM];
        let mut cue_buf = [0; MAX_DATAGRAM];
        let mut unit_writer = BitWriter::new(&mut unit_buf);
        let mut effect_writer = BitWriter::new(&mut effect_buf);
        let mut cue_writer = BitWriter::new(&mut cue_buf);
        let mut misses = 0;
        for candidate in &self.candidates {
            let slot = candidate.slot;
            let success = match candidate.table {
                Table::Units => {
                    units.try_record(&mut unit_writer, slot, cx, remaining, &mut reserved)
                }
                Table::Effects => {
                    effects.try_record(&mut effect_writer, slot, cx, remaining, &mut reserved)
                }
                Table::Cues if cue_count == MAX_CUES => continue,
                Table::Cues => {
                    let mark = cue_writer.mark();
                    if cues[slot]
                        .item
                        .write(header.tick, &mut cue_writer, cx)
                        .is_ok()
                        && reserved + cue_writer.bits() - mark <= remaining
                    {
                        reserved += cue_writer.bits() - mark;
                        cue_count += 1;
                        true
                    } else {
                        cue_writer.rewind(mark);
                        false
                    }
                }
            };
            misses = if success { 0 } else { misses + 1 };
            if misses == 8 {
                break;
            }
        }

        let start = w.bits();
        units.assemble(&mut w, &unit_writer).map_err(body_full)?;
        let unit_bits = w.bits() - start;
        let start = w.bits();
        effects
            .assemble(&mut w, &effect_writer)
            .map_err(body_full)?;
        let effect_bits = w.bits() - start;
        w.write_bits(cue_count as u64, 6).map_err(body_full)?;
        w.write_stream(cue_writer.as_bytes(), cue_writer.bits())
            .map_err(body_full)?;

        decoded.fixed.clone_from(&current.fixed);
        units.commit(&mut self.units, &mut decoded.units);
        effects.commit(&mut self.effects, &mut decoded.effects);
        Ok(SnapshotWork {
            length: w.finish().len(),
            sections: Sections {
                header: header_bits,
                fixed: fixed_bits,
                events: event_bits,
                units: unit_bits,
                effects: effect_bits,
                cues: 6 + cue_writer.bits(),
            },
            deferred: units.deferred + effects.deferred,
            cues_dropped: cues.len() - cue_count,
            last_event,
        })
    }
}

fn body_full(_: Full) -> SnapshotFull {
    SnapshotFull::Body
}

fn finite(priority: f32) -> f32 {
    if priority.is_finite() {
        det::max(priority, 0.0)
    } else {
        0.0
    }
}

fn write_events<E: EventWire>(
    w: &mut BitWriter<'_>,
    events: &EventRing<E>,
    tick: u32,
    available: usize,
    cx: &WireCx,
) -> (usize, Option<u16>) {
    let limit = available.min(EVENT_BUDGET * 8).saturating_sub(23);
    let mut count = 0;
    let mut last = None;
    for event in events.iter() {
        let mark = w.mark();
        if available < 23 || event.item.write(tick, w, cx).is_err() || w.bits() > limit {
            w.rewind(mark);
            break;
        }
        count += 1;
        last = Some(event.seq);
    }
    (count, last)
}

struct TableWork<'a, E, const N: usize> {
    base: &'a Slots<E, N>,
    current: &'a Slots<E, N>,
    pending: [bool; N],
    weights: [f32; N],
    deferred: usize,
    records: usize,
}

impl<'a, E: Entity, const N: usize> TableWork<'a, E, N> {
    fn new(
        table: Table,
        base: &'a Slots<E, N>,
        current: &'a Slots<E, N>,
        accumulator: &[f32; N],
        focus: QPos,
        candidates: &mut Vec<Candidate>,
    ) -> Self {
        let mut work = Self {
            base,
            current,
            pending: [false; N],
            weights: [0.0; N],
            deferred: 0,
            records: 0,
        };
        for (slot, &accumulated) in accumulator.iter().enumerate() {
            let Some(record) = work.record(slot) else {
                continue;
            };
            let (entity, bonus) = match record {
                Record::Update { current, .. } => (Some(current), 0.0),
                Record::Spawn(entity) => (Some(entity), 4.0),
                Record::Despawn(_) => (base.entities[slot].as_ref(), 6.0),
            };
            // A tiny floor also guarantees progress for a game assigning zero priority.
            let priority = det::max(
                entity.map_or(0.0, |entity| finite(entity.priority(focus))) + bonus,
                0.001,
            );
            work.pending[slot] = true;
            work.weights[slot] = priority;
            work.deferred += 1;
            candidates.push(Candidate {
                table,
                slot,
                score: det::min(accumulated + priority, f32::MAX),
            });
        }
        work
    }

    fn record(&self, slot: usize) -> Option<Record<'a, E>> {
        Record::between(
            self.base.entities[slot].as_ref(),
            self.current.entities[slot].as_ref(),
            self.current.despawned[slot].unwrap_or_default(),
        )
    }

    fn bits(&self) -> usize {
        usize::from(record_count_bits::<N>()) + 1 + self.deferred_bits()
    }

    fn deferred_bits(&self) -> usize {
        if self.deferred == 0 {
            0
        } else {
            (self.deferred + 1) * usize::from(slot_bits::<N>())
        }
    }

    fn try_record(
        &mut self,
        w: &mut BitWriter<'_>,
        slot: usize,
        cx: &WireCx,
        remaining: usize,
        reserved: &mut usize,
    ) -> bool {
        let mark = w.mark();
        let released = usize::from(slot_bits::<N>()) * if self.deferred == 1 { 2 } else { 1 };
        let record = self.record(slot).expect("changed entity");
        if record.write::<N>(slot, w, cx).is_err()
            || *reserved - released + w.bits() - mark > remaining
        {
            w.rewind(mark);
            return false;
        }
        *reserved = *reserved - released + w.bits() - mark;
        self.pending[slot] = false;
        self.deferred -= 1;
        self.records += 1;
        true
    }

    fn assemble(&self, out: &mut BitWriter<'_>, records: &BitWriter<'_>) -> Result<(), Full> {
        out.write_bits(self.records as u64, record_count_bits::<N>())?;
        out.write_stream(records.as_bytes(), records.bits())?;
        write_deferred(out, &self.pending)
    }

    fn commit(&self, accumulator: &mut [f32; N], decoded: &mut Slots<E, N>) {
        for (slot, accumulated) in accumulator.iter_mut().enumerate() {
            let stale = self.pending[slot];
            let source = if stale { self.base } else { self.current };
            decoded.entities[slot].clone_from(&source.entities[slot]);
            decoded.stale[slot] = stale;
            decoded.despawned[slot] = if stale
                || self.current.entities[slot].is_some()
                || self.base.entities[slot].is_none()
            {
                None
            } else {
                Some(self.current.despawned[slot].unwrap_or_default())
            };
            *accumulated = if stale {
                det::min(*accumulated + self.weights[slot], f32::MAX)
            } else {
                0.0
            };
        }
    }
}
