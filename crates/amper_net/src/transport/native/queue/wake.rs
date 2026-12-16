use super::*;
use crossbeam_queue::ArrayQueue;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(in super::super) struct IoWake {
    slots: Arc<Semaphore>,
    pending: ArrayQueue<Arc<Signals>>,
    pub ready: Notify,
}

impl IoWake {
    pub fn new(capacity: usize) -> Self {
        Self {
            slots: Arc::new(Semaphore::new(capacity)),
            pending: ArrayQueue::new(capacity),
            ready: Notify::new(),
        }
    }

    pub fn drain(&self) {
        // Later enqueues schedule the next pass. Bound this one to give IO
        // time to run even if the game keeps producing signals.
        for _ in 0..self.pending.len() {
            let Some(signals) = self.pending.pop() else {
                break;
            };
            let pending = signals.pending.swap(0, Ordering::AcqRel);
            for (kind, signal) in &signals.outbound {
                if pending & kind.bit() != 0 {
                    signal.notify_one();
                }
            }
            if pending & Signal::Close.bit() != 0 {
                signals.shared.closing.notify_waiters();
            }
            if pending & Signal::Malformed.bit() != 0 {
                signals.shared.report_notify.notify_one();
            }
        }
    }
}

struct Signals {
    pending: AtomicUsize,
    outbound: [(Signal, Arc<Notify>); 3],
    shared: Arc<Shared>,
    // Keep the slot until the IO thread has dropped the link and any queued wake.
    _slot: OwnedSemaphorePermit,
}

pub(super) struct LinkWake {
    io: Arc<IoWake>,
    signals: Arc<Signals>,
}

impl LinkWake {
    pub fn reserve(link: &GameLink, io: &Arc<IoWake>) -> Option<Self> {
        let slot = io.slots.clone().try_acquire_owned().ok()?;
        Some(Self {
            io: io.clone(),
            signals: Arc::new(Signals {
                pending: AtomicUsize::new(0),
                outbound: [
                    (Signal::Datagram, link.tx.datagrams.signal.clone()),
                    (Signal::Control, link.tx.control.signal.clone()),
                    (Signal::Keyframe, link.tx.keyframes.signal.clone()),
                ],
                shared: link.shared.clone(),
                _slot: slot,
            }),
        })
    }

    pub fn notify(&self, signal: Signal) {
        if self.signals.pending.fetch_or(signal.bit(), RELEASE) == 0 {
            // Each reserved slot can have at most one wake enqueued.
            assert!(self.io.pending.push(self.signals.clone()).is_ok());
            self.io.ready.notify_one();
        }
    }
}

impl Signal {
    fn bit(self) -> usize {
        1 << self as usize
    }
}
