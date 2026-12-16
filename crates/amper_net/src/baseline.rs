//! Baselines indexed by their full sequence, with fixed storage for the last 32 views.

use crate::header::{Ack, newer};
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
