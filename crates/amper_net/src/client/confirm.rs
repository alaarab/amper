//! Keyed predictions waiting for the authoritative event that confirms them.

use amper_core::Tick;
use arrayvec::ArrayVec;

/// How many unconfirmed keyed predictions a session tracks. A new prediction
/// past this evicts the oldest, counted in
/// [ClientCounters::predictions_evicted](super::ClientCounters::predictions_evicted).
pub const PREDICTION_CAPACITY: usize = 64;

/// A keyed prediction whose authoritative copy did not arrive in time. The
/// game retracts what it presented for `key`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mispredicted {
    /// The [predicted key](crate::replicate::PredictReplication::predicted_key).
    pub key: u64,
    /// The tick of the predicted event, as in its [Due](super::Due).
    pub tick: Tick,
}

#[derive(Default)]
pub(crate) struct Confirmations {
    pending: ArrayVec<Mispredicted, PREDICTION_CAPACITY>,
    expired: ArrayVec<Mispredicted, PREDICTION_CAPACITY>,
}

impl Confirmations {
    pub(crate) fn begin_frame(&mut self) {
        self.expired.clear();
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.expired.clear();
    }

    pub(crate) fn expired(&self) -> &[Mispredicted] {
        &self.expired
    }

    /// Records a prediction. Returns true when the oldest was evicted for it.
    pub(crate) fn predict(&mut self, key: u64, tick: Tick) -> bool {
        if self.pending.iter().any(|pending| pending.key == key) {
            return false;
        }
        let evicted = self.pending.is_full();
        if evicted {
            self.pending.remove(0);
        }
        self.pending.push(Mispredicted { key, tick });
        evicted
    }

    /// Removes and reports a pending prediction with this key.
    pub(crate) fn confirm(&mut self, key: u64) -> bool {
        let Some(index) = self.pending.iter().position(|pending| pending.key == key) else {
            return false;
        };
        self.pending.remove(index);
        true
    }

    /// Reports predictions the newest snapshot has passed by `timeout` ticks.
    /// Returns how many expired.
    pub(crate) fn expire(&mut self, newest: Tick, timeout: Tick) -> usize {
        let before = self.expired.len();
        let expired = &mut self.expired;
        self.pending.retain(|pending| {
            let late = newest
                .checked_sub(pending.tick)
                .is_some_and(|age| age >= timeout);
            if late {
                // Both rings share a capacity and `expired` is cleared each frame.
                let _ = expired.try_push(*pending);
            }
            !late
        });
        self.expired.len() - before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_timeout_waits_for_the_authoritative_tick() {
        let mut ring = Confirmations::default();
        ring.predict(7, 103);
        ring.predict(8, 103);
        assert_eq!(ring.expire(100, 0), 0);
        assert!(ring.confirm(7));
        assert_eq!(ring.expire(103, 0), 1);
        assert_eq!(ring.expired(), [Mispredicted { key: 8, tick: 103 }]);
        ring.begin_frame();
        assert_eq!(ring.expire(104, 0), 0);
    }

    #[test]
    fn keys_confirm_once_expire_after_the_timeout_and_evict_the_oldest() {
        let mut ring = Confirmations::default();
        assert!(!ring.predict(7, 10));
        assert!(!ring.predict(7, 11), "a repeated key keeps the first");
        assert!(!ring.predict(8, 12));
        assert!(ring.confirm(7));
        assert!(!ring.confirm(7));

        assert_eq!(ring.expire(71, 60), 0);
        assert_eq!(ring.expire(72, 60), 1);
        assert_eq!(ring.expired(), [Mispredicted { key: 8, tick: 12 }]);
        ring.begin_frame();
        assert!(ring.expired().is_empty());
        assert!(!ring.confirm(8));

        for key in 0..PREDICTION_CAPACITY as u64 {
            assert!(!ring.predict(key, 100));
        }
        assert!(ring.predict(1000, 101));
        assert!(!ring.confirm(0), "the oldest was evicted");
        assert!(ring.confirm(1000));
        ring.clear();
        assert!(!ring.confirm(1));
    }
}
