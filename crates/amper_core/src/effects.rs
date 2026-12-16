//! Tick-based effects on one target. Advance before applying at each tick.
//! Each stack owns its source and pulse clock. Iteration follows application order.

use crate::{Hasher64, Tick};
use std::num::NonZeroU32;

/// How an application interacts with existing effects of the same kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Replace the existing stack and count the new duration from now.
    Refresh,
    /// Extend the existing expiry by the incoming duration and restart its pulses.
    Add,
    /// Replace only when the new expiry is strictly later.
    Longest,
    /// Keep separate sources and pulse schedules up to a per-kind limit.
    Stacks {
        /// Maximum simultaneous stacks of this kind. Zero rejects every application.
        cap: usize,
        /// Assign the incoming expiry to all matching stacks on acceptance, even if it shortens their lifetime.
        shared_expiry: bool,
    },
}

/// Parameters for applying one effect to a target at a given tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec<K, S> {
    /// Key used to group applications under the same stacking policy.
    pub kind: K,
    /// Originator credited for the resulting stack.
    pub source: S,
    /// Positive number of ticks to grant on application.
    pub duration: NonZeroU32,
    /// Positive ticks between pulses, or `None` for an effect that only expires.
    pub interval: Option<NonZeroU32>,
}

/// One applied stack with absolute simulation deadlines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Active<K, S> {
    /// Effect key used when selecting stacks to consume or replace.
    pub kind: K,
    /// Originator of the application that owns this stack.
    pub source: S,
    /// Tick at which the stack expires instead of pulsing.
    pub expires: Tick,
    /// Ticks between successive pulses, absent for nonperiodic effects.
    pub interval: Option<NonZeroU32>,
    /// Next scheduled pulse tick if representable. Expiry at or before it suppresses the pulse.
    pub next_pulse: Option<Tick>,
}

/// Notification emitted by [`Effects::advance`] for a particular stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A periodic activation before the expiry tick.
    Pulse,
    /// Final notification as the stack is removed.
    Expire,
}

/// Clone for a rollback snapshot. Reuse the same policy and cap for each kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Effects<K, S> {
    entries: Vec<Active<K, S>>,
}

impl<K, S> Default for Effects<K, S> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<K: Eq, S> Effects<K, S> {
    /// Visits active stacks in slot order, with replacements retaining their original positions.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Active<K, S>> {
        self.entries.iter()
    }

    /// Consume the oldest matching stack, for example on a shield hit.
    pub fn take(&mut self, kind: &K) -> Option<Active<K, S>> {
        let index = self.entries.iter().position(|a| a.kind == *kind)?;
        Some(self.entries.remove(index))
    }

    /// Checks immunity before attempting [`Self::apply`]. Gives false if immune or if the application is rejected.
    pub fn apply_unless(
        &mut self,
        spec: Spec<K, S>,
        now: Tick,
        policy: Policy,
        immune: impl FnOnce(&Self, &Spec<K, S>) -> bool,
    ) -> bool {
        !immune(self, &spec) && self.apply(spec, now, policy)
    }

    /// Accepted replacements keep their slot, take the new source and restart pulses.
    /// Ties under Longest and stacks beyond the cap leave all state untouched.
    /// Deadlines saturate at the final tick. No application can start there.
    pub fn apply(&mut self, spec: Spec<K, S>, now: Tick, policy: Policy) -> bool {
        if now == Tick::MAX {
            return false;
        }
        let mut incoming = Active {
            kind: spec.kind,
            source: spec.source,
            expires: now.saturating_add(spec.duration.get()),
            interval: spec.interval,
            next_pulse: spec.interval.and_then(|i| now.checked_add(i.get())),
        };
        let mut matching = self.entries.iter_mut().filter(|a| a.kind == incoming.kind);
        if let Policy::Stacks { cap, shared_expiry } = policy {
            if matching.count() >= cap {
                return false;
            }
            if shared_expiry {
                for a in &mut self.entries {
                    if a.kind == incoming.kind {
                        a.expires = incoming.expires;
                    }
                }
            }
        } else if let Some(old) = matching.next() {
            if policy == Policy::Longest && old.expires >= incoming.expires {
                return false;
            }
            if policy == Policy::Add {
                incoming.expires = old.expires.saturating_add(spec.duration.get());
            }
            *old = incoming;
            return true;
        }
        self.entries.push(incoming);
        true
    }

    /// No pulse on apply or expiry. Catch up missed ticks chronologically,
    /// breaking ties by slot. Idle ticks scan the entries once.
    pub fn advance(&mut self, tick: Tick, mut emit: impl FnMut(Tick, Event, &Active<K, S>)) {
        loop {
            let due = self
                .entries
                .iter()
                .map(|a| a.next_pulse.unwrap_or(a.expires).min(a.expires))
                .min();
            let Some(at) = due.filter(|&t| t <= tick) else {
                break;
            };
            self.entries.retain_mut(|a| {
                if a.expires == at {
                    emit(at, Event::Expire, a);
                    return false;
                }
                if a.next_pulse == Some(at) {
                    emit(at, Event::Pulse, a);
                    a.next_pulse = a.interval.and_then(|i| at.checked_add(i.get()));
                }
                true
            });
            if at == tick {
                break;
            }
        }
    }

    /// Supply stable numeric IDs. Repeated entries encode stack count and order.
    pub fn digest(&self, kind: impl Fn(&K) -> u64, source: impl Fn(&S) -> u64) -> u64 {
        let mut hash = Hasher64::new();
        hash.u64(self.entries.len() as u64);
        for a in self.iter() {
            hash.u64(kind(&a.kind))
                .u64(source(&a.source))
                .u32(a.expires)
                .u32(a.interval.map_or(0, NonZeroU32::get))
                .u32(a.next_pulse.unwrap_or(0));
        }
        hash.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Policy::*;
    type List = Effects<u8, u8>;

    fn spec(source: u8, duration: u32) -> Spec<u8, u8> {
        Spec {
            kind: 1,
            source,
            duration: duration.try_into().unwrap(),
            interval: NonZeroU32::new(2),
        }
    }
    fn digest(list: &List) -> u64 {
        list.digest(|&k| k.into(), |&s| s.into())
    }

    #[test]
    fn duration_policies() {
        for (policy, end, source) in [(Refresh, 4, 2), (Add, 9, 2), (Longest, 6, 1)] {
            let mut list = List::default();
            list.apply(spec(1, 6), 0, policy);
            list.advance(1, |_, _, _| unreachable!());
            list.apply(spec(2, 3), 1, policy);
            let a = list.iter().next().unwrap();
            assert_eq!((a.expires, a.source), (end, source));
            assert!(list.apply(spec(3, 10), 1, policy));
        }
    }

    #[test]
    fn immunity_precedes_refresh() {
        let mut list = List::default();
        list.apply(spec(1, 3), 0, Refresh);
        let before = list.clone();
        assert!(!list.apply_unless(spec(2, 8), 0, Refresh, |_, s| s.kind == 1 && s.source != 1));
        assert_eq!(before, list);
    }

    #[test]
    fn stack_expiry_and_cap() {
        for shared_expiry in [false, true] {
            let policy = Stacks {
                cap: 2,
                shared_expiry,
            };
            let mut list = List::default();
            list.apply(spec(1, 3), 0, policy);
            list.advance(1, |_, _, _| unreachable!());
            list.apply(spec(2, 5), 1, policy);
            let before = list.clone();
            assert!(!list.apply(spec(3, 20), 1, policy));
            assert_eq!(before, list);
            list.advance(3, |_, _, _| {});
            assert_eq!(list.iter().len(), if shared_expiry { 2 } else { 1 });
            assert_eq!(
                list.take(&1).unwrap().source,
                if shared_expiry { 1 } else { 2 }
            );
            list.advance(6, |_, _, _| {});
            assert_eq!(list.iter().len(), 0);
        }
    }

    #[test]
    fn catch_up_in_tick_then_slot_order() {
        let mut list = List::default();
        for id in [3, 1] {
            list.apply(
                spec(id, 4),
                2,
                Stacks {
                    cap: 2,
                    shared_expiry: false,
                },
            );
        }
        let mut events = Vec::new();
        list.advance(9, |t, e, a| events.push((t, e, a.source)));
        use Event::*;
        assert_eq!(
            events,
            [(4, Pulse, 3), (4, Pulse, 1), (6, Expire, 3), (6, Expire, 1)]
        );
    }

    #[test]
    fn snapshot_digest_tracks_clock_and_stacks() {
        let mut list = List::default();
        let policy = Stacks {
            cap: 2,
            shared_expiry: false,
        };
        list.apply(spec(1, 8), 0, policy);
        let mut replay = list.clone();
        let before = digest(&list);
        assert_eq!(before, 0x862b_26fe_9428_a78c);
        list.advance(2, |_, _, _| {});
        assert_ne!(before, digest(&list));
        replay.advance(2, |_, _, _| {});
        assert_eq!(digest(&list), digest(&replay));
        list.apply(spec(1, 6), 2, policy);
        assert_ne!(digest(&list), digest(&replay));
    }
}
