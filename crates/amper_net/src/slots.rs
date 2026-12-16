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
    pub fn sync<T>(&mut self, seq: u16, entities: &[T], id: impl Fn(&T) -> NetId) -> Slots<T, N>
    where
        T: Clone,
    {
        debug_assert!(entities.windows(2).all(|pair| id(&pair[0]) < id(&pair[1])));
        let mut table = Slots::default();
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
        table
    }

    pub fn acknowledge<T>(&mut self, seq: u16, view: &Slots<T, N>) {
        for (assigned, (entity, stale)) in self
            .slots
            .iter_mut()
            .zip(view.entities.iter().zip(view.stale))
        {
            if entity.is_none()
                && !stale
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
    fn reused_slot_waits_for_acknowledged_despawn() {
        let mut slots = Assignment::<1>::default();
        assert_eq!(slots.sync(65534, &[1], |id| *id).entities, [Some(1)]);
        let empty = slots.sync(65535, &[2], |id| *id);
        assert_eq!(empty.entities, [None]);
        slots.acknowledge(65533, &empty);
        assert_eq!(slots.sync(0, &[2], |id| *id).entities, [None]);
        let mut deferred = empty.clone();
        deferred.stale[0] = true;
        slots.acknowledge(0, &deferred);
        assert_eq!(slots.sync(1, &[2], |id| *id).entities, [None]);
        slots.acknowledge(65535, &empty);
        assert_eq!(slots.sync(2, &[2], |id| *id).entities, [Some(2)]);
    }
}
