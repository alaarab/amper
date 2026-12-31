//! Per-connection entity identities and their acknowledgement-gated reuse.

use crate::header::newer;
use amper_core::wire::{Bad, BitReader, BitWriter, Full};
use arrayvec::ArrayVec;

pub type NetId = u32;
pub type QPos = [u16; 2];

pub(crate) fn normalize<T>(entities: &mut Vec<T>, id: impl Fn(&T) -> NetId) -> usize {
    if entities.windows(2).all(|pair| id(&pair[0]) < id(&pair[1])) {
        return 0;
    }
    let count = entities.len();
    entities.sort_unstable_by_key(&id);
    entities.dedup_by_key(|entity| id(entity));
    count - entities.len()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Despawn {
    #[default]
    Removed = 0,
    Hidden = 1,
    OutOfRange = 2,
}

#[derive(Clone)]
pub struct Slots<T, const N: usize> {
    pub entities: [Option<T>; N],
    pub stale: [bool; N],
    /// The reason in this snapshot's despawn record, if present.
    pub despawned: [Option<Despawn>; N],
}

impl<T, const N: usize> Default for Slots<T, N> {
    fn default() -> Self {
        Self {
            entities: std::array::from_fn(|_| None),
            stale: [false; N],
            despawned: [None; N],
        }
    }
}

/// Which slots of a sent view were empty on purpose, so that their old entity is gone for good.
pub(crate) trait Vacancy<const N: usize> {
    fn vacant(&self) -> [bool; N];
}

impl<T, const N: usize> Vacancy<N> for Slots<T, N> {
    fn vacant(&self) -> [bool; N] {
        std::array::from_fn(|slot| self.entities[slot].is_none() && !self.stale[slot])
    }
}

/// [`Slots`] that writes memory for its entities only: the empty slots of a sparse table cost
/// nothing. The space for a full table is reserved once, so storing a view never allocates.
pub(crate) struct Packed<T, const N: usize> {
    entities: Vec<(u16, T)>,
    stale: [bool; N],
    despawned: [Option<Despawn>; N],
}

impl<T, const N: usize> Default for Packed<T, N> {
    fn default() -> Self {
        Self {
            entities: Vec::with_capacity(N),
            stale: [false; N],
            despawned: [None; N],
        }
    }
}

impl<T: Clone, const N: usize> Packed<T, N> {
    /// Drop entity payloads while retaining the space reserved for the next view.
    pub fn clear(&mut self) {
        self.entities.clear();
    }

    /// Replaces what is packed with the taken slots of `table`, and leaves those empty.
    pub fn store(&mut self, table: &mut Slots<T, N>) {
        self.entities.clear();
        let taken = table.entities.iter_mut().enumerate();
        self.entities
            .extend(taken.filter_map(|(slot, entity)| Some((slot as u16, entity.take()?))));
        self.stale = table.stale;
        self.despawned = table.despawned;
    }

    /// Makes `table` equal to the one last stored.
    pub fn unpack(&self, table: &mut Slots<T, N>) {
        table.entities.fill_with(|| None);
        table.stale = self.stale;
        table.despawned = self.despawned;
        for (slot, entity) in &self.entities {
            table.entities[usize::from(*slot)] = Some(entity.clone());
        }
    }
}

impl<T, const N: usize> Vacancy<N> for Packed<T, N> {
    fn vacant(&self) -> [bool; N] {
        let mut vacant = self.stale.map(|stale| !stale);
        for (slot, _) in &self.entities {
            vacant[usize::from(*slot)] = false;
        }
        vacant
    }
}

pub(crate) const fn slot_bits<const N: usize>() -> u8 {
    (usize::BITS - N.saturating_sub(1).leading_zeros()) as u8
}

pub(crate) fn write_slot<const N: usize>(w: &mut BitWriter<'_>, slot: usize) -> Result<(), Full> {
    if slot >= N {
        return Err(Full);
    }
    w.write_bits(slot as u64, slot_bits::<N>())
}

pub(crate) fn read_slot<const N: usize>(r: &mut BitReader<'_>) -> Result<usize, Bad> {
    let slot = r.read_bits(slot_bits::<N>())? as usize;
    (slot < N).then_some(slot).ok_or(Bad)
}

#[derive(Clone, Copy, Default)]
enum Assigned {
    #[default]
    Free,
    Taken(NetId),
    Quarantined {
        id: NetId,
        removed: u16,
    },
}

pub(crate) struct Assignment<const N: usize> {
    slots: [Assigned; N],
}

impl<const N: usize> Default for Assignment<N> {
    fn default() -> Self {
        Self {
            slots: [Assigned::Free; N],
        }
    }
}

impl<const N: usize> Assignment<N> {
    /// Writes the table of `entities` for the view `seq` over what `table` held.
    pub fn sync<T>(
        &mut self,
        seq: u16,
        entities: &[T],
        id: impl Fn(&T) -> NetId,
        table: &mut Slots<T, N>,
    ) where
        T: Clone,
    {
        debug_assert!(entities.windows(2).all(|pair| id(&pair[0]) < id(&pair[1])));
        table.entities.fill_with(|| None);
        table.stale.fill(false);
        table.despawned.fill(None);
        let mut retained = ArrayVec::<NetId, N>::new();
        for (slot, assigned) in self.slots.iter_mut().enumerate() {
            let entity_id = match *assigned {
                Assigned::Taken(id) | Assigned::Quarantined { id, .. } => id,
                Assigned::Free => continue,
            };
            if let Ok(index) = entities.binary_search_by_key(&entity_id, &id) {
                retained.push(entity_id);
                *assigned = Assigned::Taken(entity_id);
                table.entities[slot] = Some(entities[index].clone());
            } else if matches!(assigned, Assigned::Taken(_)) {
                *assigned = Assigned::Quarantined {
                    id: entity_id,
                    removed: seq,
                };
            }
        }
        retained.sort_unstable();
        let available = self
            .slots
            .iter_mut()
            .enumerate()
            .filter(|(_, slot)| matches!(slot, Assigned::Free));
        let entering = entities
            .iter()
            .filter(|entity| retained.binary_search(&id(entity)).is_err());
        for ((slot, assigned), entity) in available.zip(entering) {
            *assigned = Assigned::Taken(id(entity));
            table.entities[slot] = Some(entity.clone());
        }
    }

    /// Like [`Self::sync`] for the last view of all, which cannot wait for an acknowledgement: a
    /// new entity takes the slot of one that left. Only for a view sent as a keyframe, because the
    /// client drops the older ones for it.
    pub fn sync_last<T>(
        &mut self,
        seq: u16,
        entities: &[T],
        id: impl Fn(&T) -> NetId,
        table: &mut Slots<T, N>,
    ) where
        T: Clone,
    {
        self.sync(seq, entities, &id, table);
        for assigned in &mut self.slots {
            if matches!(assigned, Assigned::Quarantined { .. }) {
                *assigned = Assigned::Free;
            }
        }
        self.sync(seq, entities, id, table);
    }

    /// Whether a slot is kept from new entities until an acknowledgement.
    pub fn waits(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, Assigned::Quarantined { .. }))
    }

    pub fn acknowledge(&mut self, seq: u16, view: &impl Vacancy<N>) {
        for (assigned, vacant) in self.slots.iter_mut().zip(view.vacant()) {
            if vacant
                && let Assigned::Quarantined { removed, .. } = *assigned
                && (seq == removed || newer(seq, removed))
            {
                *assigned = Assigned::Free;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packed_table_gives_back_what_was_stored_and_reuses_its_space() {
        let mut packed = Packed::<u32, 128>::default();
        let space = packed.entities.capacity();
        let start = packed.entities.as_ptr();
        // Neither table is new each time: nothing of the last one may stay.
        let mut back = Slots::default();
        for taken in [0..0, 0..128, 40..43] {
            let mut table = Slots::default();
            for slot in taken {
                table.entities[slot] = Some(slot as u32 * 3);
                table.stale[slot] = slot % 2 == 0;
            }
            table.stale[127] = true;
            table.despawned[5] = Some(Despawn::Hidden);
            let mut stored = table.clone();
            packed.store(&mut stored);
            assert_eq!(stored.entities, [None; 128]);
            packed.unpack(&mut back);
            assert_eq!(back.entities, table.entities);
            assert_eq!(back.stale, table.stale);
            assert_eq!(back.despawned, table.despawned);
            assert_eq!(packed.vacant(), table.vacant());
            assert_eq!(packed.entities.capacity(), space);
            assert_eq!(packed.entities.as_ptr(), start);
        }
    }

    #[test]
    fn reused_slot_waits_for_acknowledged_despawn() {
        let mut slots = Assignment::<1>::default();
        // The match writes each view over the last one, so what that held must not stay.
        let mut table = Slots::default();
        let mut sync = |slots: &mut Assignment<1>, seq, entities: &[NetId]| {
            table.stale[0] = true;
            table.despawned[0] = Some(Despawn::Hidden);
            slots.sync(seq, entities, |id| *id, &mut table);
            assert_eq!((table.stale, table.despawned), ([false], [None]));
            table.clone()
        };
        assert_eq!(sync(&mut slots, 65534, &[1]).entities, [Some(1)]);
        let empty = sync(&mut slots, 65535, &[2]);
        assert_eq!(empty.entities, [None]);
        slots.acknowledge(65533, &empty);
        assert_eq!(sync(&mut slots, 0, &[2]).entities, [None]);
        let mut deferred = empty.clone();
        deferred.stale[0] = true;
        slots.acknowledge(0, &deferred);
        assert_eq!(sync(&mut slots, 1, &[2]).entities, [None]);
        slots.acknowledge(65535, &empty);
        assert_eq!(sync(&mut slots, 2, &[2]).entities, [Some(2)]);
    }
}
