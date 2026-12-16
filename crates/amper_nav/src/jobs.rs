//! On native targets each active map has one FIFO worker. A bounded result channel lets it
//! bake ahead without accumulating a second copy of the world.
use super::*;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex, Weak, mpsc};

type Input = Vec<(u64, Geometry)>;
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub(super) struct Jobs {
    pending: BTreeMap<Tile, Input>,
    order: std::collections::VecDeque<Tile>,
}
#[cfg(target_arch = "wasm32")]
impl Jobs {
    /// Drop a queued rebake of `key`, so its stale result is never published.
    pub fn invalidate(&mut self, key: Tile) {
        if self.pending.remove(&key).is_some() {
            self.order.retain(|tile| *tile != key);
        }
    }
    fn queue(&mut self, key: Tile, input: Input, _: Settings) {
        if self.pending.insert(key, input).is_none() {
            self.order.push_back(key);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    type Slot = Mutex<Option<Input>>;
    type Request = (Tile, Weak<Slot>);
    type Ready = (Tile, Arc<Slot>, Chunk);
    struct Worker {
        send: mpsc::Sender<Request>,
        ready: Mutex<mpsc::Receiver<Ready>>,
    }
    impl Worker {
        fn new(cfg: Settings) -> Self {
            let (send, requests) = mpsc::channel::<Request>();
            let (results, ready) = mpsc::sync_channel(8);
            std::thread::spawn(move || {
                for (key, request) in requests {
                    let Some(ticket) = request.upgrade() else {
                        continue;
                    };
                    let input = ticket.lock().unwrap().take().unwrap();
                    let chunk = Chunk::build(raster(key, cfg, input.into_iter()));
                    if results.send((key, ticket, chunk)).is_err() {
                        break;
                    }
                }
            });
            Self {
                send,
                ready: Mutex::new(ready),
            }
        }
    }
    #[derive(Default)]
    pub(crate) struct Jobs {
        worker: Option<Worker>,
        pub(super) pending: BTreeMap<Tile, Arc<Slot>>,
    }
    impl Jobs {
        /// Drop a queued or running rebake of `key`, so its stale result is never published.
        pub fn invalidate(&mut self, key: Tile) {
            self.pending.remove(&key);
        }

        pub(super) fn queue(&mut self, key: Tile, input: Input, cfg: Settings) {
            // Replace geometry in place until the worker takes it. Once baking
            // starts, a fresh ticket prevents the old result from publishing.
            if let Some(ticket) = self.pending.get(&key) {
                let mut queued = ticket.lock().unwrap();
                if queued.is_some() {
                    *queued = Some(input);
                    return;
                }
            }
            let ticket = Arc::new(Mutex::new(Some(input)));
            let request = (key, Arc::downgrade(&ticket));
            self.pending.insert(key, ticket);
            self.worker
                .get_or_insert_with(|| Worker::new(cfg))
                .send
                .send(request)
                .expect("navigation worker failed");
        }
    }
    #[test]
    fn repeated_edits_share_one_queued_request() {
        // Keep the receiver idle so the worker cannot start the tile.
        let (send, requests) = mpsc::channel();
        let mut map = NavigationRegion::new(Settings::default());
        map.jobs.worker = Some(Worker {
            send,
            ready: Mutex::new(mpsc::channel().1),
        });
        for owner in 1..=100 {
            map.queue_regions(
                [0, 0],
                vec![(
                    owner,
                    Geometry::Collider {
                        min: [0, -1, 0],
                        max: [1, 0, 1],
                        top: None,
                    },
                )],
            );
        }
        let (_, request) = requests.try_recv().unwrap();
        assert!(requests.try_recv().is_err());
        assert_eq!(
            request.upgrade().unwrap().lock().unwrap().as_ref().unwrap()[0].0,
            100
        );
        map.unload([0, 0]);
        assert!(request.upgrade().is_none());
    }

    impl NavigationRegion {
        /// Budget counts completed results examined, including obsolete results.
        pub fn poll_rebakes(&mut self, budget: usize) -> usize {
            let Some(worker) = &mut self.jobs.worker else {
                return 0;
            };
            let mut applied = 0;
            for (key, ticket, chunk) in worker.ready.get_mut().unwrap().try_iter().take(budget) {
                if self
                    .jobs
                    .pending
                    .get(&key)
                    .is_some_and(|expected| Arc::ptr_eq(expected, &ticket))
                {
                    self.jobs.pending.remove(&key);
                    self.tiles.insert(key, chunk);
                    Arc::make_mut(&mut self.generation);
                    applied += 1;
                }
            }
            applied
        }
    }
}
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::Jobs;
impl NavigationRegion {
    /// Queues untagged geometry for one tile, superseding earlier requests for it. Call [`Self::poll_rebakes`] to publish results.
    ///
    /// # Panics
    /// Native worker startup or communication failure can panic. Baking requires tile indices within ±1,000,000 and coordinates within ±16,000,000.
    pub fn queue_rebake(&mut self, key: Tile, input: Vec<Geometry>) {
        self.queue_regions(key, input.into_iter().map(|g| (0, g)).collect());
    }
    /// The latest ticket for a tile wins, even if earlier work has completed.
    pub fn queue_regions(&mut self, key: Tile, input: Input) {
        self.jobs.queue(key, input, self.cfg);
    }
    /// Number of distinct tiles awaiting publication, including completed results still queued.
    pub fn pending_tiles(&self) -> usize {
        self.jobs.pending.len()
    }
    /// On Wasm, bake and publish up to budget tiles on the calling thread.
    #[cfg(target_arch = "wasm32")]
    pub fn poll_rebakes(&mut self, budget: usize) -> usize {
        let count = budget.min(self.jobs.order.len());
        for _ in 0..count {
            let key = self.jobs.order.pop_front().unwrap();
            let input = self.jobs.pending.remove(&key).unwrap();
            self.rebake_regions(key, &input);
        }
        count
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "wall-clock timeout for the worker test only"
)]
fn superseded_tiles_never_publish() {
    let mut m = NavigationRegion::new(Settings::default());
    m.queue_rebake([0, 0], vec![]);
    m.queue_regions(
        [0, 0],
        vec![(
            9,
            Geometry::Collider {
                min: [0, -1, 0],
                max: [1, 0, 1],
                top: Some(Area::default()),
            },
        )],
    );
    m.queue_rebake([1, 0], vec![]);
    m.queue_rebake([2, 0], vec![]);
    m.unload([2, 0]);
    assert_eq!(m.poll_rebakes(0), 0);
    assert!(!m.baked([0; 3]));
    let mut count = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while m.pending_tiles() > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "tile publication timed out"
        );
        let n = m.poll_rebakes(1);
        assert!(n <= 1);
        count += n;
        std::thread::yield_now();
    }
    assert_eq!(count, 2);
    assert_eq!(m.owner([0; 3]), Some(9));
    assert!(m.area([0; 3]).is_some() && !m.baked([32, 0, 0]));
}
