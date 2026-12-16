//! Shared byte budgets for pack input and decoded texture data.

use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

/// Pack source window, large enough to read several model frames concurrently.
pub const STREAM_PACK_SOURCE_BYTES: usize = 12 << 20;

/// Unpacked texture bytes that can wait across all streams for GPU upload.
pub const STREAM_MIP_BYTES: usize = 4 << 20;

/// Shared by all in-flight mip decodes, or all pack input units, in one asset store.
pub struct StreamBudget {
    limit: usize,
    used: Arc<AtomicUsize>,
    line: Mutex<Line>,
}

/// The streams waiting for the budget, in arrival order.
#[derive(Default)]
struct Line {
    next: u64,
    waiting: VecDeque<u64>,
}

impl StreamBudget {
    /// Creates an empty budget with a limit in bytes. A single reservation
    /// may exceed the limit when no bytes are in use.
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            used: Arc::default(),
            line: Mutex::default(),
        }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Takes a place in line. A stream that will retry until it gets its bytes waits through a turn, so the
    /// streams that arrive after it cannot keep the budget busy ahead of it. That matters for a unit larger
    /// than the limit, which may only proceed alone: without a line it waits for a moment when every other
    /// stream happens to be idle; in line it is next as soon as the leases already out are returned.
    pub fn queue(&self) -> StreamTurn<'_> {
        let mut line = self.line();
        let ticket = line.next;
        line.next += 1;
        line.waiting.push_back(ticket);
        StreamTurn {
            budget: self,
            ticket,
        }
    }

    /// Reserves at once or not at all, without waiting in line: refused while any stream waits its turn.
    /// One unit larger than the limit may proceed alone, so legal large mips can finish.
    pub fn try_reserve(&self, bytes: usize) -> Option<StreamLease> {
        if !self.line().waiting.is_empty() {
            return None;
        }
        self.admit(bytes)
    }

    fn admit(&self, bytes: usize) -> Option<StreamLease> {
        self.used
            .try_update(Relaxed, Relaxed, |used| {
                (used == 0 || used <= self.limit.saturating_sub(bytes) && bytes <= self.limit)
                    .then(|| used + bytes)
            })
            .ok()?;
        Some(StreamLease(Arc::new(Reservation {
            used: Arc::clone(&self.used),
            bytes,
        })))
    }
}

/// A stream's place in a budget's line. Dropping it gives the place up, as a cancelled load does.
pub struct StreamTurn<'a> {
    budget: &'a StreamBudget,
    ticket: u64,
}

impl StreamTurn<'_> {
    /// Reserves when this turn is first in line and the bytes fit, or are larger than the limit and nothing
    /// else is out. On success the turn is spent and the next stream in line is first.
    pub fn try_reserve(&self, bytes: usize) -> Option<StreamLease> {
        let mut line = self.budget.line();
        if line.waiting.front() != Some(&self.ticket) {
            return None;
        }
        let lease = self.budget.admit(bytes)?;
        line.waiting.pop_front();
        Some(lease)
    }
}

impl Drop for StreamTurn<'_> {
    fn drop(&mut self) {
        self.budget
            .line()
            .waiting
            .retain(|&ticket| ticket != self.ticket);
    }
}

/// Releases a charge when the last owner of a mip or source unit drops it.
#[derive(Clone)]
pub struct StreamLease(Arc<Reservation>);

impl std::fmt::Debug for StreamLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StreamLease").field(&self.0.bytes).finish()
    }
}

struct Reservation {
    used: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_share_the_store_budget_and_large_units_run_alone() {
        let budget = StreamBudget::new(4);
        let first = budget.try_reserve(3).unwrap();
        let pending_upload = first.clone();
        let second = budget.try_reserve(1).unwrap();
        assert!(budget.try_reserve(1).is_none());
        drop(first);
        drop(second);
        assert!(budget.try_reserve(2).is_none());
        assert!(budget.try_reserve(8).is_none());
        drop(pending_upload);

        let oversized = budget.try_reserve(8).unwrap();
        assert!(budget.try_reserve(1).is_none());
        drop(oversized);
        assert!(budget.try_reserve(4).is_some());
    }

    /// The tick on which the 8-byte unit arrives, after the small streams are under way.
    const ARRIVAL: usize = 3;

    /// Three streams each hold a one-byte lease for two ticks and ask again the tick it ends, started a tick
    /// apart so one of them always holds a lease. An 8-byte unit, twice the budget, arrives among them. `queued`
    /// is whether streams wait in line, as the loader does, or just ask. Returns the tick the unit was admitted.
    fn run_beside_busy_streams(queued: bool) -> Option<usize> {
        let budget = StreamBudget::new(4);
        let mut small: Vec<(Option<StreamLease>, usize, Option<StreamTurn<'_>>)> =
            (0..3).map(|_| (None, 0, None)).collect();
        let mut oversized = None;
        let mut admitted = None;
        let mut held = None;
        for tick in 0..60 {
            for (index, (lease, until, turn)) in small.iter_mut().enumerate() {
                if tick < index {
                    continue;
                }
                if lease.is_some() && tick >= *until {
                    *lease = None;
                }
                if lease.is_none() {
                    *lease = if queued {
                        turn.get_or_insert_with(|| budget.queue()).try_reserve(1)
                    } else {
                        budget.try_reserve(1)
                    };
                    if lease.is_some() {
                        *turn = None;
                        *until = tick + 2;
                    }
                }
            }
            if tick == ARRIVAL && queued {
                oversized = Some(budget.queue());
            }
            if let Some(at) = admitted {
                if tick >= at + 2 {
                    held = None;
                }
            } else if tick >= ARRIVAL {
                held = match &oversized {
                    Some(turn) => turn.try_reserve(8),
                    None => budget.try_reserve(8),
                };
                admitted = held.is_some().then_some(tick);
            }
        }
        if admitted.is_some() {
            // The unit ran alone and finished, and the small streams are running again.
            assert!(held.is_none());
            assert!(small.iter().all(|(lease, ..)| lease.is_some()));
        }
        admitted
    }

    #[test]
    fn an_oversized_unit_takes_its_turn_while_other_streams_stay_busy() {
        // Asking without a place in line, it never finds the budget idle in 60 ticks: the starvation the line
        // removes.
        assert_eq!(run_beside_busy_streams(false), None);
        // In line, it is admitted once the leases that were out when it arrived are back, two ticks at most,
        // while the other streams are still mid-load and waiting behind it.
        let admitted =
            run_beside_busy_streams(true).expect("the oversized unit was never admitted");
        assert!(admitted <= ARRIVAL + 2, "admitted at tick {admitted}");
    }

    #[test]
    fn turns_are_served_in_arrival_order_and_a_dropped_turn_leaves_the_line() {
        let budget = StreamBudget::new(4);
        let out = budget.try_reserve(4).unwrap();
        let (first, second, third) = (budget.queue(), budget.queue(), budget.queue());
        assert!(
            first.try_reserve(8).is_none(),
            "an oversized unit waits for the budget to empty"
        );
        assert!(second.try_reserve(1).is_none());
        assert!(
            budget.try_reserve(1).is_none(),
            "nothing barges past the line"
        );
        drop(out);
        assert!(
            second.try_reserve(1).is_none(),
            "the oversized unit is still first"
        );
        // Its load is cancelled: the next in line moves up.
        drop(first);
        assert!(third.try_reserve(1).is_none());
        let lease = second.try_reserve(3).unwrap();
        let last = third.try_reserve(1).unwrap();
        assert!(budget.try_reserve(1).is_none(), "the budget is full");
        drop((lease, last));
        assert!(budget.try_reserve(3).is_some(), "the line is empty again");
    }
}
