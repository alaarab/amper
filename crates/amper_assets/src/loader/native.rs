use std::{
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, atomic::Ordering::Relaxed, mpsc},
    thread,
};

use amper_client_core::{DataPath, Error};

use super::{Assets, DECODE_BACKLOG_BYTES, Job, Message, Model};
use crate::{TextureSupport, io::read_model_sources};

fn read_model_tracking(
    source: &DataPath,
    sidecar: Option<&DataPath>,
    support: Option<TextureSupport>,
    dependencies: &mut Vec<PathBuf>,
    superseded: &dyn Fn() -> bool,
) -> Result<Model, Error> {
    let (mut model, pngs) = read_model_sources(source, sidecar, support, dependencies, superseded)?;
    for slot in pngs {
        if superseded() {
            return Err(source.error(crate::io::SUPERSEDED));
        }
        model.textures[slot]
            .try_generate_mips()
            .map_err(|error| source.error(error))?;
    }
    Ok(model)
}

/// Texture bytes the worker has decoded and `Assets::poll` has not taken yet.
///
/// The worker starts a model only while this is under the limit, so a host that draws no frame for a
/// while (a slow pipeline warm-up) holds at most the limit plus one model of decoded pixels. Each poll
/// takes everything decoded, so loading never waits on an upload and cannot stall.
#[derive(Default)]
pub(super) struct Backlog {
    state: Mutex<BacklogState>,
    changed: Condvar,
}

struct BacklogState {
    bytes: usize,
    peak: usize,
    limit: usize,
    /// The worker is waiting for a poll.
    stalled: bool,
    /// The store is gone; the worker must not wait for it.
    closed: bool,
}

impl Default for BacklogState {
    fn default() -> Self {
        Self {
            bytes: 0,
            peak: 0,
            limit: DECODE_BACKLOG_BYTES,
            stalled: false,
            closed: false,
        }
    }
}

impl Backlog {
    fn state(&self) -> MutexGuard<'_, BacklogState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Blocks the worker while the backlog is at its limit. One model larger than the limit still
    /// loads, alone.
    fn wait_for_room(&self) {
        let mut state = self.state();
        while !state.closed && state.bytes > 0 && state.bytes >= state.limit {
            state.stalled = true;
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state.stalled = false;
    }

    fn add(&self, bytes: usize) {
        let mut state = self.state();
        state.bytes += bytes;
        state.peak = state.peak.max(state.bytes);
    }

    pub(super) fn take(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut state = self.state();
        state.bytes -= bytes;
        drop(state);
        self.changed.notify_all();
    }

    pub(super) fn set_limit(&self, bytes: usize) {
        self.state().limit = bytes;
        self.changed.notify_all();
    }

    pub(super) fn bytes(&self) -> usize {
        self.state().bytes
    }

    pub(super) fn peak(&self) -> usize {
        self.state().peak
    }

    pub(super) fn stalled(&self) -> bool {
        self.state().stalled
    }
}

/// The store's end of the backlog. Dropping it releases a worker that is waiting for a poll.
#[derive(Default)]
pub(super) struct BacklogOwner(pub Arc<Backlog>);

impl Drop for BacklogOwner {
    fn drop(&mut self) {
        self.0.state().closed = true;
        self.0.changed.notify_all();
    }
}

fn texture_bytes(model: &Model) -> usize {
    model
        .textures
        .iter()
        .flat_map(|texture| &texture.mips)
        .map(|mip| mip.bytes.len())
        .sum()
}

impl Assets {
    pub(super) fn submit(&mut self, job: Job) -> Result<(), Error> {
        let job = match &self.worker {
            Some(worker) => match worker.send(job) {
                Ok(()) => return Ok(()),
                Err(error) => error.0,
            },
            None => job,
        };
        self.worker = None;
        let (send, receive) = mpsc::channel::<Job>();
        let output = self.send.clone();
        let backlog = Arc::clone(&self.backlog.0);
        let support = Arc::clone(&self.texture_support);
        thread::Builder::new()
            .name("amper-assets".into())
            .spawn(move || {
                run_worker(receive, output, &backlog, |job, dependencies| {
                    let superseded = || job.superseded.load(Relaxed);
                    let sidecar = job.sidecar.as_ref();
                    // Read for each job: the device can be known only after the first requests.
                    let support = support.lock().ok().and_then(|support| *support);
                    read_model_tracking(&job.path, sidecar, support, dependencies, &superseded)
                })
            })?;
        send.send(job)?;
        self.worker = Some(send);
        Ok(())
    }
}

/// Decodes jobs in order. A job whose slot has since asked for a newer revision, or was unloaded, is skipped
/// before it starts, and `decode` is expected to stop early when the flag is set while it runs. Either way
/// nothing is sent for it: `Assets::poll` would discard the result, and the slot's state belongs to the newer
/// request.
///
/// Before each job the worker waits for room in `backlog`, so decoded pixels nobody has polled yet stay
/// bounded.
fn run_worker(
    receive: mpsc::Receiver<Job>,
    output: mpsc::Sender<Message>,
    backlog: &Backlog,
    mut decode: impl FnMut(&Job, &mut Vec<PathBuf>) -> Result<Model, Error>,
) {
    amper_client_core::heap_scope!(Assets);
    while let Ok(job) = receive.recv() {
        backlog.wait_for_room();
        if job.superseded.load(Relaxed) {
            continue;
        }
        let mut dependencies = Vec::<PathBuf>::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            decode(&job, &mut dependencies)
        }))
        .unwrap_or_else(|_| Err(job.path.error("asset decoder panicked")));
        if job.superseded.load(Relaxed) {
            continue;
        }
        let backlog_bytes = result.as_ref().map_or(0, texture_bytes);
        backlog.add(backlog_bytes);
        if output
            .send(Message::Done {
                id: job.id,
                revision: job.revision,
                path: job.path,
                sidecar: job.sidecar,
                #[cfg(feature = "dev")]
                recovery: job.recovery,
                backlog_bytes,
                result,
                #[cfg(feature = "dev")]
                dependencies,
            })
            .is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RustBlockEncoder, write_zpak};
    use std::{sync::Arc, time::Duration};

    #[test]
    fn panic_reports_failure_and_the_same_worker_processes_the_next_job() {
        let (jobs, receive) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let expected = Model::default();
        let pack = write_zpak(&expected, 4, &RustBlockEncoder).unwrap();
        let worker = thread::spawn(move || {
            run_worker(receive, output, &Backlog::default(), |job, dependencies| {
                assert_ne!(job.id.0, 0, "injected decoder panic");
                read_model_tracking(&job.path, job.sidecar.as_ref(), None, dependencies, &|| {
                    false
                })
            })
        });
        for id in [0, 1] {
            jobs.send(Job {
                id: super::super::ModelId(id),
                revision: 3,
                path: DataPath::from_bytes("model.zpak", pack.clone(), 0),
                sidecar: None,
                #[cfg(feature = "dev")]
                recovery: false,
                superseded: Default::default(),
            })
            .unwrap();
        }
        drop(jobs);

        let Message::Done {
            id,
            revision,
            result,
            ..
        } = results.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((id.0, revision), (0, 3));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("asset decoder panicked")
        );
        let Message::Done {
            id,
            revision,
            result,
            ..
        } = results.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!((id.0, revision), (1, 3));
        assert_eq!(result.unwrap(), expected);
        worker.join().unwrap();
    }

    fn job(id: u32, pack: &[u8]) -> Job {
        Job {
            id: super::super::ModelId(id),
            revision: 1,
            path: DataPath::from_bytes("model.zpak", pack.to_vec(), 0),
            sidecar: None,
            #[cfg(feature = "dev")]
            recovery: false,
            superseded: Default::default(),
        }
    }

    #[test]
    fn a_job_superseded_while_queued_is_never_decoded_and_reports_nothing() {
        let (jobs, receive) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let (started, running) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let pack = write_zpak(&Model::default(), 4, &RustBlockEncoder).unwrap();
        let worker = thread::spawn(move || {
            let mut decoded = Vec::new();
            run_worker(receive, output, &Backlog::default(), |job, dependencies| {
                decoded.push(job.id.0);
                if job.id.0 == 0 {
                    // Hold the worker on the first job while the others queue behind it.
                    started.send(()).unwrap();
                    released.recv().unwrap();
                }
                read_model_tracking(&job.path, job.sidecar.as_ref(), None, dependencies, &|| {
                    false
                })
            });
            decoded
        });
        let queued: Vec<Job> = (0..4).map(|id| job(id, &pack)).collect();
        let flags: Vec<_> = queued
            .iter()
            .map(|job| Arc::clone(&job.superseded))
            .collect();
        for job in queued {
            jobs.send(job).unwrap();
        }
        drop(jobs);
        running.recv_timeout(Duration::from_secs(2)).unwrap();
        // Job 1 is replaced while it waits, and job 2 while it waits too; job 0 is replaced mid-decode.
        for superseded in [0, 1, 2] {
            flags[superseded].store(true, Relaxed);
        }
        release.send(()).unwrap();

        assert_eq!(
            worker.join().unwrap(),
            [0, 3],
            "superseded jobs were decoded"
        );
        let done: Vec<u32> = results
            .iter()
            .map(|Message::Done { id, .. }| id.0)
            .collect();
        assert_eq!(done, [3], "a superseded job reported a result");
    }

    fn painted(side: u32) -> Model {
        Model {
            textures: vec![crate::Texture {
                name: "paint".into(),
                usage: crate::TextureUsage::Color,
                format: crate::TextureFormat::Rgba8Srgb,
                mips: vec![crate::Mip {
                    width: side,
                    height: side,
                    bytes: vec![200; (side * side * 4) as usize],
                }],
            }],
            ..Model::default()
        }
    }

    /// Yields until the worker waits for a poll.
    fn wait_for_stall(assets: &Assets) {
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !assets.decode_stalled() {
            // wall-clock: hang guard
            let late = std::time::Instant::now() >= deadline;
            assert!(!late, "the worker never stalled");
            thread::yield_now();
        }
    }

    #[test]
    fn decoded_pixels_nobody_polls_stop_at_the_backlog_limit() {
        let pack = write_zpak(&painted(16), 16, &RustBlockEncoder).unwrap();
        let bytes = texture_bytes(&crate::read_zpak(&pack).unwrap());
        assert!(bytes > 0);
        let mut assets = Assets::default();
        // Room for two and a half models: the worker stops once the third is decoded.
        assets.set_decode_backlog_limit(bytes * 5 / 2);
        let ids: Vec<_> = (0..12)
            .map(|at| {
                let path = DataPath::from_bytes(format!("{at}.zpak"), pack.clone(), 0);
                assets.request_path(path, None, false).unwrap()
            })
            .collect();

        // No poll, as while a host builds its renderer: the backlog stops at the limit.
        wait_for_stall(&assets);
        assert_eq!(assets.decode_backlog_bytes(), 3 * bytes);
        assert_eq!(assets.cpu_texture_bytes(), 0);

        // Each poll takes what was decoded, which lets the worker go on.
        // wall-clock: hang guard
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while !ids.iter().all(|&id| assets.model_complete(id)) {
            let before = assets.cpu_texture_bytes();
            assets.poll(|_| {});
            // The worker stays stopped until the poll ends, so one poll hands over no more
            // than the backlog held.
            assert!(assets.cpu_texture_bytes() - before <= 3 * bytes);
            // wall-clock: hang guard
            let late = std::time::Instant::now() >= deadline;
            assert!(!late, "the models never loaded");
            thread::yield_now();
        }
        assert_eq!(assets.peak_decode_backlog_bytes(), 3 * bytes);
        assert_eq!(assets.decode_backlog_bytes(), 0);
        assert!(!assets.decode_stalled());
        assert_eq!(assets.cpu_texture_bytes(), 12 * bytes);
        assert_eq!(assets.peak_cpu_texture_bytes(), 12 * bytes);
    }

    #[test]
    fn a_model_larger_than_the_backlog_limit_loads_alone_and_a_dropped_store_frees_the_worker() {
        let pack = write_zpak(&painted(16), 16, &RustBlockEncoder).unwrap();
        let (jobs, receive) = mpsc::channel();
        let (output, results) = mpsc::channel();
        let owner = BacklogOwner::default();
        owner.0.set_limit(1);
        let backlog = Arc::clone(&owner.0);
        let worker = thread::spawn(move || {
            run_worker(receive, output, &backlog, |job, dependencies| {
                read_model_tracking(&job.path, job.sidecar.as_ref(), None, dependencies, &|| {
                    false
                })
            })
        });
        for id in 0..3 {
            jobs.send(job(id, &pack)).unwrap();
        }
        // wall-clock: hang guard
        let Message::Done {
            id, backlog_bytes, ..
        } = results.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(id.0, 0);
        assert!(backlog_bytes > 1);
        // Taking the first result admits exactly one more.
        owner.0.take(backlog_bytes);
        // wall-clock: hang guard
        let Message::Done { id, .. } = results.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(id.0, 1);
        // The store goes away with the worker waiting on the third job.
        drop(owner);
        drop(jobs);
        worker.join().unwrap();
    }

    #[test]
    fn a_pack_superseded_mid_decode_stops_at_the_next_step() {
        let model = Model {
            textures: vec![crate::Texture {
                name: "paint".into(),
                usage: crate::TextureUsage::Color,
                format: crate::TextureFormat::Rgba8Srgb,
                mips: vec![crate::Mip {
                    width: 16,
                    height: 16,
                    bytes: vec![200; 16 * 16 * 4],
                }],
            }],
            ..Model::default()
        };
        let pack = write_zpak(&model, 16, &RustBlockEncoder).unwrap();
        let path = DataPath::from_bytes("model.zpak", pack, 0);
        let steps = std::cell::Cell::new(0);
        let count = || {
            steps.set(steps.get() + 1);
            false
        };
        assert!(read_model_tracking(&path, None, None, &mut Vec::new(), &count).is_ok());
        let whole = steps.replace(0);
        assert!(whole > 4, "{whole} steps");

        let stop_after_two = || {
            steps.set(steps.get() + 1);
            steps.get() > 2
        };
        let error =
            read_model_tracking(&path, None, None, &mut Vec::new(), &stop_after_two).unwrap_err();
        assert!(error.to_string().contains("superseded"), "{error}");
        assert_eq!(
            steps.get(),
            3,
            "decoding went on after the load was superseded"
        );
    }
}
