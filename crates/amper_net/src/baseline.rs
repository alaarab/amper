//! Baselines indexed by their full sequence, with fixed storage for the last 32 views.

use crate::{
    frame::Frame,
    header::{Ack, newer},
    slots::Packed,
};
use amper_core::Tick;

pub const BASELINES: usize = 32;

#[cfg(test)]
std::thread_local! {
    pub(crate) static LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub struct Baseline<V> {
    pub seq: u16,
    pub tick: Tick,
    pub view: V,
    pub last_event: Option<u16>,
    pub acknowledged: bool,
}

pub struct Baselines<V> {
    entries: Vec<Option<Baseline<V>>>,
    newest: Option<u16>,
}

impl<V> Default for Baselines<V> {
    fn default() -> Self {
        let mut entries = Vec::with_capacity(BASELINES);
        entries.resize_with(BASELINES, || None);
        Self {
            entries,
            newest: None,
        }
    }
}

impl<V> Baselines<V> {
    pub(crate) fn reserved_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Option<Baseline<V>>>()
    }

    pub fn clear(&mut self) {
        self.entries.fill_with(|| None);
        self.newest = None;
    }

    pub fn get(&self, seq: u16) -> Option<&Baseline<V>> {
        #[cfg(test)]
        LOOKUPS.update(|count| count + 1);
        self.entries[usize::from(seq) % BASELINES]
            .as_ref()
            .filter(|entry| entry.seq == seq)
    }

    pub fn newest(&self) -> Option<&Baseline<V>> {
        self.newest.and_then(|seq| self.get(seq))
    }

    pub fn insert(&mut self, entry: Baseline<V>) -> bool {
        let seq = entry.seq;
        if let Some(newest) = self.newest {
            if newer(seq, newest) {
                for distance in 1..=usize::from(seq.wrapping_sub(newest)).min(BASELINES) {
                    self.entries[(usize::from(newest) + distance) % BASELINES] = None;
                }
            } else if newest.wrapping_sub(seq) >= BASELINES as u16 || self.get(seq).is_some() {
                return false;
            }
        }
        if self.newest.is_none_or(|latest| newer(seq, latest)) {
            self.newest = Some(seq);
        }
        self.entries[usize::from(seq) % BASELINES] = Some(entry);
        true
    }

    pub fn acknowledge(&mut self, ack: Ack, mut newly_acked: impl FnMut(&Baseline<V>)) {
        for entry in self.entries.iter_mut().flatten() {
            if !entry.acknowledged && ack.contains(entry.seq) {
                entry.acknowledged = true;
                newly_acked(entry);
            }
        }
    }

    pub fn for_snapshot(&self, next: u16) -> Option<&Baseline<V>> {
        (1..BASELINES as u16).find_map(|distance| {
            self.get(next.wrapping_sub(distance))
                .filter(|entry| entry.acknowledged)
        })
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &Baseline<V>> {
        let newest = self.newest;
        (0..BASELINES as u16)
            .rev()
            .filter_map(move |distance| self.get(newest?.wrapping_sub(distance)))
    }
}

/// The views a server sent to one connection. A client reads several of its views each frame and
/// keeps them whole in [`Baselines`]; a server reads one per snapshot, so it keeps them packed.
pub(crate) struct SentViews<F, U, X, const NU: usize, const NX: usize> {
    sent: Baselines<F>,
    /// The tables of the view in the same place of `sent`.
    units: Vec<Packed<U, NU>>,
    effects: Vec<Packed<X, NX>>,
}

impl<F, U, X, const NU: usize, const NX: usize> Default for SentViews<F, U, X, NU, NX> {
    fn default() -> Self {
        Self {
            sent: Baselines::default(),
            units: (0..BASELINES).map(|_| Packed::default()).collect(),
            effects: (0..BASELINES).map(|_| Packed::default()).collect(),
        }
    }
}

impl<F: Clone + Default, U: Clone, X: Clone, const NU: usize, const NX: usize>
    SentViews<F, U, X, NU, NX>
{
    /// Forgets every view, as for a connection that starts over.
    pub fn clear(&mut self) {
        self.sent.clear();
        for table in &mut self.units {
            table.clear();
        }
        for table in &mut self.effects {
            table.clear();
        }
    }

    /// The tick of the newest view kept, `None` before the first.
    pub fn newest_tick(&self) -> Option<Tick> {
        self.sent.newest().map(|sent| sent.tick)
    }

    /// Keeps a view that was just sent, and leaves `view` without its contents. It takes the
    /// place of the oldest one.
    pub fn insert(
        &mut self,
        seq: u16,
        tick: Tick,
        view: &mut Frame<F, U, X, NU, NX>,
        last_event: Option<u16>,
    ) {
        let place = usize::from(seq) % BASELINES;
        if self.sent.insert(Baseline {
            seq,
            tick,
            view: std::mem::take(&mut view.fixed),
            last_event,
            acknowledged: false,
        }) {
            self.units[place].store(&mut view.units);
            self.effects[place].store(&mut view.effects);
        }
    }

    /// Marks the views `ack` names and calls `newly_acked` for each one it had not named before.
    pub fn acknowledge(
        &mut self,
        ack: Ack,
        mut newly_acked: impl FnMut(&Baseline<F>, &Packed<U, NU>, &Packed<X, NX>),
    ) {
        self.sent.acknowledge(ack, |sent| {
            let place = usize::from(sent.seq) % BASELINES;
            newly_acked(sent, &self.units[place], &self.effects[place]);
        });
    }

    /// Writes the newest acknowledged view the snapshot `next` can build on to `view`, and gives
    /// its sequence and tick.
    pub fn for_snapshot(
        &self,
        next: u16,
        view: &mut Frame<F, U, X, NU, NX>,
    ) -> Option<(u16, Tick)> {
        let sent = self.sent.for_snapshot(next)?;
        self.unpack(sent, view);
        Some((sent.seq, sent.tick))
    }

    /// Writes the view that went out last under `seq` to `view`. False if there is none.
    pub fn get(&self, seq: u16, view: &mut Frame<F, U, X, NU, NX>) -> bool {
        let sent = self.sent.get(seq);
        if let Some(sent) = sent {
            self.unpack(sent, view);
        }
        sent.is_some()
    }

    fn unpack(&self, sent: &Baseline<F>, view: &mut Frame<F, U, X, NU, NX>) {
        let place = usize::from(sent.seq) % BASELINES;
        view.fixed.clone_from(&sent.view);
        self.units[place].unpack(&mut view.units);
        self.effects[place].unpack(&mut view.effects);
    }
}

#[test]
fn cleared_views_release_entity_payloads() {
    use std::sync::Arc;
    let held = Arc::new(());
    let mut views = SentViews::default();
    let mut view = Frame::<(), Arc<()>, Arc<()>, 1, 1>::default();
    view.units.entities[0] = Some(held.clone());
    view.effects.entities[0] = Some(held.clone());
    views.insert(1, 1, &mut view, None);
    assert_eq!(Arc::strong_count(&held), 3);
    views.clear();
    assert_eq!(Arc::strong_count(&held), 1);
}
