//! Fixed storage with handles that detect slot reuse.
use std::{cmp::Ordering, fmt, marker::PhantomData};

/// A typed slot reference. It carries the slot generation, so a handle to a removed value is
/// reported as stale instead of naming whatever takes the slot next. [`Handle::INVALID`] names
/// nothing.
pub struct Handle<T> {
    slot: u32,
    generation: u32,
    marker: PhantomData<fn() -> T>,
}

impl<T> Handle<T> {
    /// Sentinel with no live slot, suitable for an unset reference.
    pub const INVALID: Self = Self::new(u32::MAX, 0);

    const fn new(slot: u32, generation: u32) -> Self {
        Self {
            slot,
            generation,
            marker: PhantomData,
        }
    }

    /// Zero-based storage identifier that may be reused after removal.
    pub fn slot(self) -> u32 {
        self.slot
    }
    /// Slot version used to reject references to previous occupants.
    pub fn generation(self) -> u32 {
        self.generation
    }
}

impl<T> Copy for Handle<T> {}
impl<T> Clone for Handle<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> PartialEq for Handle<T> {
    fn eq(&self, other: &Self) -> bool {
        self.slot == other.slot && self.generation == other.generation
    }
}
impl<T> Eq for Handle<T> {}
impl<T> std::hash::Hash for Handle<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.slot.hash(state);
        self.generation.hash(state);
    }
}
impl<T> fmt::Debug for Handle<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Handle")
            .field(&self.slot)
            .field(&self.generation)
            .finish()
    }
}

/// What a handle names in its pool, from [Pool::status].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HandleStatus {
    /// The value the handle was issued for is still in the pool.
    Live,
    /// The pool issued this handle and has since removed its value. The slot may hold a newer value under a
    /// newer generation; this handle never reaches it.
    Stale,
    /// The pool never issued this handle: [Handle::INVALID], a slot past its capacity, or a generation its slot
    /// has not reached.
    Unknown,
}

struct Slot {
    generation: u32,
    dense: Option<usize>,
    /// Emptied by [Pool::remove_held] and waiting for [Pool::release].
    held: bool,
}

/// Fixed-capacity storage with dense iteration and generational handles.
pub struct Pool<T> {
    slots: Vec<Slot>,
    entries: Vec<(u32, T)>,
    free: Vec<u32>,
}

impl<T> Pool<T> {
    /// Allocate a fixed number of slots up front.
    ///
    /// # Panics
    ///
    /// Panics if the count exceeds `u32::MAX` or the allocation size exceeds the vector limit.
    pub fn with_capacity(capacity: usize) -> Self {
        let count = u32::try_from(capacity).expect("pool capacity fits in u32");
        Self {
            slots: (0..count)
                .map(|_| Slot {
                    generation: 1,
                    dense: None,
                    held: false,
                })
                .collect(),
            entries: Vec::with_capacity(capacity),
            free: (0..count).rev().collect(),
        }
    }

    /// Occupy a free slot or drop the value and yield `None` when none remain.
    pub fn insert(&mut self, value: T) -> Option<Handle<T>> {
        let id = self.free.pop()?;
        let slot = &mut self.slots[id as usize];
        slot.dense = Some(self.entries.len());
        self.entries.push((id, value));
        Some(Handle::new(id, slot.generation))
    }

    fn dense(&self, handle: Handle<T>) -> Option<usize> {
        let slot = self.slots.get(handle.slot as usize)?;
        (slot.generation == handle.generation)
            .then_some(slot.dense)
            .flatten()
    }

    /// Take the occupant and invalidate its handle, or yield `None` if already invalid.
    pub fn remove(&mut self, handle: Handle<T>) -> Option<T> {
        self.take(handle, false)
    }

    /// Removes a value like [Self::remove], but keeps its slot out of the free list until [Self::release], for an
    /// owner that still uses the slot's index elsewhere. The handle is invalid at once.
    pub fn remove_held(&mut self, handle: Handle<T>) -> Option<T> {
        self.take(handle, true)
    }

    /// Returns a slot emptied by [Self::remove_held] to the free list; the next insert takes it. Does nothing for
    /// any other slot.
    pub fn release(&mut self, slot: u32) {
        if let Some(entry) = self.slots.get_mut(slot as usize)
            && entry.held
        {
            entry.held = false;
            self.free.push(slot);
        }
    }

    fn take(&mut self, handle: Handle<T>, hold: bool) -> Option<T> {
        let index = self.dense(handle)?;
        let (_, value) = self.entries.swap_remove(index);
        if let Some((moved, _)) = self.entries.get(index) {
            self.slots[*moved as usize].dense = Some(index);
        }
        let slot = &mut self.slots[handle.slot as usize];
        slot.dense = None;
        if let Some(next) = slot.generation.checked_add(1) {
            slot.generation = next;
            if hold {
                slot.held = true;
            } else {
                self.free.push(handle.slot);
            }
        }
        Some(value)
    }

    /// Whether `handle` names a value in this pool, one it removed, or nothing it issued.
    pub fn status(&self, handle: Handle<T>) -> HandleStatus {
        let Some(slot) = self.slots.get(handle.slot as usize) else {
            return HandleStatus::Unknown;
        };
        match handle.generation.cmp(&slot.generation) {
            Ordering::Less => HandleStatus::Stale,
            Ordering::Equal if slot.dense.is_some() => HandleStatus::Live,
            _ => HandleStatus::Unknown,
        }
    }

    /// Borrow the current occupant, or `None` for a stale or unknown handle.
    pub fn get(&self, handle: Handle<T>) -> Option<&T> {
        Some(&self.entries[self.dense(handle)?].1)
    }

    /// Edit the current occupant, or `None` if the handle no longer resolves.
    pub fn get_mut(&mut self, handle: Handle<T>) -> Option<&mut T> {
        let index = self.dense(handle)?;
        Some(&mut self.entries[index].1)
    }

    /// Visit live entries in dense order, which can change on removal.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, value)| value)
    }

    /// Edit live entries in dense order, skipping free slots.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.iter_mut().map(|(_, value)| value)
    }

    /// Keep entries passing the predicate and invalidate handles to discarded values.
    pub fn retain(&mut self, mut keep: impl FnMut(&mut T) -> bool) {
        let mut index = 0;
        while let Some((slot, value)) = self.entries.get_mut(index) {
            if keep(value) {
                index += 1;
            } else {
                let id = *slot;
                self.remove(Handle::new(id, self.slots[id as usize].generation));
            }
        }
    }

    /// Heap payload reserved for values, slot metadata and the free list.
    pub fn reserved_bytes(&self) -> usize {
        crate::vec_bytes(&self.slots)
            + crate::vec_bytes(&self.entries)
            + crate::vec_bytes(&self.free)
    }

    /// Maximum number of entries this pool can hold.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Number of live entries, excluding held slots.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// Whether the pool contains no live entries, even if slots are held.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{Handle, HandleStatus, Pool};

    #[test]
    fn status_tells_a_reused_slot_from_the_handle_it_replaced() {
        let mut pool = Pool::with_capacity(1);
        let first = pool.insert('a').unwrap();
        assert_eq!(pool.status(first), HandleStatus::Live);
        pool.remove(first);
        let second = pool.insert('b').unwrap();
        assert_eq!(second.slot(), first.slot());
        assert_eq!(pool.status(first), HandleStatus::Stale);
        assert_eq!(pool.status(second), HandleStatus::Live);
        // Never issued: no slot, or a generation the slot has not reached.
        assert_eq!(pool.status(Handle::INVALID), HandleStatus::Unknown);
        let ahead = Handle::new(second.slot(), second.generation() + 1);
        assert_eq!(pool.status(ahead), HandleStatus::Unknown);
    }

    #[test]
    fn a_held_slot_is_reused_only_after_release() {
        let mut pool = Pool::with_capacity(2);
        let a = pool.insert('a').unwrap();
        assert_eq!(pool.remove_held(a), Some('a'));
        assert!(pool.get(a).is_none() && pool.is_empty());
        let b = pool.insert('b').unwrap();
        assert_ne!(b.slot(), a.slot());
        assert!(pool.insert('c').is_none());
        pool.release(b.slot()); // Not held: ignored.
        pool.release(a.slot());
        pool.release(a.slot()); // Released once only.
        let c = pool.insert('c').unwrap();
        assert_eq!(c.slot(), a.slot());
        assert_ne!(c, a);
        assert!(pool.insert('d').is_none());
        assert_eq!(pool.get(b), Some(&'b'));
    }
}
