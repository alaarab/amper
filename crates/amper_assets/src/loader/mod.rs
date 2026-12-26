//! Queue model and file requests and publish their results at frame boundaries.

use std::sync::{
    Arc,
    mpsc::{self, Receiver, Sender},
};

#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
use std::path::PathBuf;

use amper_client_core::{DataPath, DataRoot, Error};

use crate::{Mip, Model, StreamLease, Texture, TextureLayout};

mod files;
mod secondary;
pub use secondary::StreamPack;
#[cfg(target_arch = "wasm32")]
mod download;
#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(target_arch = "wasm32")]
pub use download::{download, show_reload};
#[cfg(target_arch = "wasm32")]
pub(crate) mod web;

#[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
mod watch;

pub use files::{FileId, FileState};

/// A stable id for a requested model. The id is valid as soon as the request is queued, so a
/// game can register draw data before the data arrives, and it never changes across a reload.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ModelId(
    /// Zero-based slot in the loader that issued this ID.
    pub u32,
);

/// Decoded texture bytes that may wait for [`Assets::poll`] before the native worker stops starting
/// models. See [`Assets::set_decode_backlog_limit`].
pub const DECODE_BACKLOG_BYTES: usize = 128 << 20;

/// Bytes received so far for a model, and its size when the source reports one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// Number of source bytes transferred so far for this request.
    pub bytes_received: u64,
    /// Expected transfer size in bytes, or `None` when the source gives no size.
    pub total_bytes: Option<u64>,
}

/// Load and watch notifications delivered by [`Assets::poll`].
#[derive(Clone, Debug)]
pub enum AssetEvent {
    /// Publication is complete. [`Assets::model`] may omit pixels already streamed to the GPU.
    Ready {
        /// Slot where the model was published.
        id: ModelId,
        /// Published version, shared with any earlier streaming events for this load.
        revision: u64,
    },
    /// Loading the requested model failed.
    Failed {
        /// Slot whose request failed.
        id: ModelId,
        /// Diagnostic describing the load failure.
        error: String,
    },
    /// Geometry, skin and clips can be used while texture levels are still arriving.
    GeometryReady {
        /// Slot receiving the streamed model.
        id: ModelId,
        /// Version to match against subsequent mip uploads.
        revision: u64,
        /// Shared snapshot for binding rigs and preparing geometry before texture completion.
        model: Arc<Model>,
    },
    /// One texture level is ready for upload.
    MipReady {
        /// Model that owns the texture.
        id: ModelId,
        /// Version of the geometry this upload belongs to.
        revision: u64,
        /// Zero-based texture index in the model.
        texture: u32,
        /// Mip index, with zero denoting full resolution.
        level: u32,
        /// Texture description used to allocate the upload destination.
        layout: TextureLayout,
        /// Dimensions and pixel data for this level.
        mip: Mip,
        /// Optional budget reservation held until the last lease clone is dropped.
        lease: Option<StreamLease>,
    },
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    /// The asset watcher detected a file change.
    FileChanged(
        /// Path reported for the changed asset.
        PathBuf,
    ),
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    /// A watched data file or one of its dependencies changed in a debug build.
    DataChanged(
        /// Path of the subscriber to reload, which may depend indirectly on the changed file.
        PathBuf,
    ),
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    /// The filesystem watcher reported an error.
    WatchError(
        /// Diagnostic from the watcher.
        String,
    ),
}

/// The asynchronous model loader. Queue work with [`Assets::request`] or reserve ids up front,
/// then call [`Assets::poll`] once per frame. A model's revision changes when it reloads.
pub struct Assets {
    /// Base directory for relative asset paths.
    pub root: DataRoot,
    files: files::Files,
    streams: secondary::Streams,
    slots: Vec<Slot>,
    unload_epoch: u64,
    #[cfg(target_arch = "wasm32")]
    source_bytes: web::SourceBytes,
    #[cfg(target_arch = "wasm32")]
    stream_limits: std::rc::Rc<web::StreamLimits>,
    #[cfg(target_arch = "wasm32")]
    discard_stream_pixels: bool,
    send: Sender<Message>,
    receive: Receiver<Message>,
    presenting: bool,
    blocked_poll: bool,
    blocked_poll_reported: bool,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<Sender<Job>>,
    #[cfg(not(target_arch = "wasm32"))]
    backlog: native::BacklogOwner,
    #[cfg(not(target_arch = "wasm32"))]
    texture_support: Arc<std::sync::Mutex<Option<crate::TextureSupport>>>,
    peak_cpu_texture_bytes: usize,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    watcher: Option<watch::FileWatcher>,
}

/// One reload can follow from a renderer on a new device. A second one means that renderers take
/// a model's data from each other, which would never end.
const SHARED: u8 = 2;

struct Slot {
    path: DataPath,
    sidecar: Option<DataPath>,
    #[cfg(target_arch = "wasm32")]
    stream_mips: bool,
    /// Aborts the load in flight when a newer request or an unload replaces it.
    #[cfg(target_arch = "wasm32")]
    pack_request: Option<web::PackRequest>,
    /// Set when a newer request or an unload replaces the load in flight, so the worker skips it or stops
    /// decoding it.
    #[cfg(not(target_arch = "wasm32"))]
    superseded: Option<Arc<std::sync::atomic::AtomicBool>>,
    requested: u64,
    unloaded_through: u64,
    published: u64,
    provisional: bool,
    model: Option<Arc<Model>>,
    complete: bool,
    /// The source that produced the published complete model. Upload recovery reloads this source
    /// even when a failed replacement has since changed the slot's own source.
    published_source: Option<(DataPath, Option<DataPath>)>,
    /// CPU upload data was dropped after the GPU took it.
    released: bool,
    /// How often released data had to load again since this source was asked for.
    recovered: u8,
    /// Samples of the released textures of a model whose vertices are still here.
    samples: Vec<(u32, Texture)>,
    error: Option<String>,
    progress: Progress,
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    dependencies: Vec<PathBuf>,
}

impl Slot {
    /// Stops the load in flight and forgets what was published. Revisions keep counting.
    fn reset(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            self.pack_request = None;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(pending) = self.superseded.take() {
            pending.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.published = 0;
        self.provisional = false;
        self.model = None;
        self.complete = false;
        self.published_source = None;
        self.released = false;
        self.recovered = 0;
        self.samples.clear();
        self.error = None;
        self.progress = Progress::default();
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.dependencies.clear();
    }
}

struct Job {
    id: ModelId,
    revision: u64,
    path: DataPath,
    sidecar: Option<DataPath>,
    /// True when this job restores released pixels from the published source; its dependencies
    /// belong to that source, not to the slot's configured source.
    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
    recovery: bool,
    #[cfg(target_arch = "wasm32")]
    stream_mips: bool,
    #[cfg(target_arch = "wasm32")]
    discard_stream_pixels: bool,
    /// Present for a pack, which streams.
    #[cfg(target_arch = "wasm32")]
    pack_signal: Option<web_sys::AbortSignal>,
    /// Aborted when the slot no longer wants this revision.
    #[cfg(target_arch = "wasm32")]
    cancel_signal: web_sys::AbortSignal,
    /// Set when the slot no longer wants this revision.
    #[cfg(not(target_arch = "wasm32"))]
    superseded: Arc<std::sync::atomic::AtomicBool>,
}

/// Whether a streamed event may reach the renderer now. A revision that would replace an already
/// published model waits for `Ready`, so the renderer keeps drawing the incumbent while `Assets`
/// still publishes it; the first stream, with nothing published yet, passes through.
#[cfg(any(target_arch = "wasm32", test))]
fn stream_event_allowed(slot: &Slot, revision: u64) -> bool {
    slot.published == 0 || slot.published == revision
}

/// How long decoding waits for an idle period it can use, in milliseconds.
#[cfg(any(target_arch = "wasm32", test))]
const IDLE_WAIT_MS: f64 = 100.0;

/// The milliseconds decoding may take now, or `None` to wait for the next idle period. `idle` is what is left of the
/// idle period, `None` if none came. Less than 2 ms is not worth it. After [`IDLE_WAIT_MS`] decoding takes 4 ms anyway,
/// as at an animation frame: a page that nearly fills every frame has only short periods, and must still load.
#[cfg(any(target_arch = "wasm32", test))]
fn decode_slice(idle: Option<f64>, waited: f64) -> Option<f64> {
    match idle {
        Some(left) if left >= 2.0 => Some(left - 0.5),
        Some(_) if waited < IDLE_WAIT_MS => None,
        _ => Some(4.0),
    }
}

enum Message {
    #[cfg(target_arch = "wasm32")]
    Progress {
        id: ModelId,
        revision: u64,
        progress: Progress,
    },
    #[cfg(target_arch = "wasm32")]
    Geometry {
        id: ModelId,
        revision: u64,
        model: Arc<Model>,
    },
    #[cfg(target_arch = "wasm32")]
    Mip {
        id: ModelId,
        revision: u64,
        texture: u32,
        level: u32,
        layout: TextureLayout,
        mip: Mip,
        lease: Option<StreamLease>,
    },
    Done {
        id: ModelId,
        revision: u64,
        /// The source the job read, kept on the slot when the model publishes completely.
        path: DataPath,
        sidecar: Option<DataPath>,
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        recovery: bool,
        /// Texture bytes this result added to the decode backlog.
        #[cfg(not(target_arch = "wasm32"))]
        backlog_bytes: usize,
        result: Result<Model, Error>,
        #[cfg(target_arch = "wasm32")]
        discarded_pixels: bool,
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        dependencies: Vec<PathBuf>,
    },
}

impl Default for Assets {
    fn default() -> Self {
        Self::new(DataRoot::default())
    }
}

impl Assets {
    /// Creates an empty loader rooted at `root`. No files are read until requested.
    pub fn new(root: DataRoot) -> Self {
        amper_client_core::heap_scope!(Assets);
        let (send, receive) = mpsc::channel();
        Self {
            root,
            files: files::Files::default(),
            streams: Default::default(),
            slots: Vec::new(),
            unload_epoch: 0,
            #[cfg(target_arch = "wasm32")]
            source_bytes: web::SourceBytes::default(),
            #[cfg(target_arch = "wasm32")]
            stream_limits: Default::default(),
            #[cfg(target_arch = "wasm32")]
            discard_stream_pixels: false,
            send,
            receive,
            presenting: false,
            blocked_poll: false,
            blocked_poll_reported: false,
            #[cfg(not(target_arch = "wasm32"))]
            worker: None,
            #[cfg(not(target_arch = "wasm32"))]
            backlog: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            texture_support: Default::default(),
            peak_cpu_texture_bytes: 0,
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            watcher: None,
        }
    }

    /// Sets how many decoded texture bytes may wait for [`poll`](Self::poll) before the native worker
    /// stops starting models; [`DECODE_BACKLOG_BYTES`] by default. One model larger than the limit
    /// still loads. The browser loader has its own stream budgets and ignores this.
    pub fn set_decode_backlog_limit(&mut self, bytes: usize) {
        #[cfg(not(target_arch = "wasm32"))]
        self.backlog.0.set_limit(bytes);
        #[cfg(target_arch = "wasm32")]
        let _ = bytes;
    }

    /// Tells the native worker what the graphics device takes, for the models it starts from now on.
    /// Levels of a pack that the device never uses are then not unpacked. Block textures in a format
    /// it lacks arrive as RGBA8 at half resolution, which the renderer otherwise does in the frame
    /// that uploads them, with both copies in memory. A windowed game has this set before it loads
    /// anything, unless it keeps the pixels. The browser loader streams and ignores it.
    pub fn set_texture_support(&mut self, support: crate::TextureSupport) {
        #[cfg(not(target_arch = "wasm32"))]
        if let Ok(mut current) = self.texture_support.lock() {
            *current = Some(support);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = support;
    }

    /// Texture bytes the native worker has decoded that [`poll`](Self::poll) has not taken yet.
    pub fn decode_backlog_bytes(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        return self.backlog.0.bytes();
        #[cfg(target_arch = "wasm32")]
        0
    }

    /// The most [`decode_backlog_bytes`](Self::decode_backlog_bytes) has been.
    pub fn peak_decode_backlog_bytes(&self) -> usize {
        #[cfg(not(target_arch = "wasm32"))]
        return self.backlog.0.peak();
        #[cfg(target_arch = "wasm32")]
        0
    }

    /// Whether the native worker is waiting for a poll because the backlog is at its limit.
    pub fn decode_stalled(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.backlog.0.stalled();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// The most [`cpu_texture_bytes`](Self::cpu_texture_bytes) has been after a poll published a model.
    pub fn peak_cpu_texture_bytes(&self) -> usize {
        self.peak_cpu_texture_bytes
    }

    /// Allows initial GPU streams to publish geometry and mip metadata without retaining
    /// CPU pixels. Use only when the consumer handles streamed events and pixel recovery.
    #[cfg(target_arch = "wasm32")]
    pub fn discard_stream_pixels(&mut self) {
        self.discard_stream_pixels = true;
    }

    /// Queues a model at a root-relative path and returns its stable id immediately.
    pub fn request(&mut self, relative: impl AsRef<std::path::Path>) -> Result<ModelId, Error> {
        amper_client_core::heap_scope!(Assets);
        self.request_path(self.root.path(relative), None, false)
    }

    /// Queues a GLB or APAK. Web streaming validates each texture's header and
    /// reserves its decode budget before publishing its mips, smallest first.
    pub fn request_path(
        &mut self,
        path: DataPath,
        sidecar: Option<DataPath>,
        stream_mips: bool,
    ) -> Result<ModelId, Error> {
        amper_client_core::heap_scope!(Assets);
        let id = self.reserve_path(path, sidecar, stream_mips)?;
        if let Err(error) = self.reload(id) {
            self.slots.pop();
            return Err(error);
        }
        Ok(id)
    }

    /// Allocates an ID for generated geometry without reading a file. Supply the model with
    /// [`Self::publish_terrain`].
    ///
    /// # Errors
    /// Fails if the next slot index no longer fits in a `u32`.
    pub fn reserve_terrain(&mut self) -> Result<ModelId, Error> {
        self.reserve_path(DataPath::new("generated-terrain"), None, false)
    }

    /// Publishes generated geometry, or a new version of it. The renderer replaces a version it
    /// already draws in the same frame, whatever is left of its upload budget.
    pub fn publish_terrain(&mut self, id: ModelId, model: Model) {
        let slot = &mut self.slots[id.0 as usize];
        // Not an unload: that takes the version on screen away before the new one is uploaded.
        let revision = slot.requested.max(slot.unloaded_through) + 1;
        slot.reset();
        slot.requested = revision;
        slot.published = revision;
        slot.model = Some(Arc::new(model));
        slot.complete = true;
    }

    /// Reserves a GLB or APAK without reading it. A game uses this at startup to register every
    /// model with a stable id for materials, rigs and draws, then calls `load` for the ones it needs.
    pub fn reserve_path(
        &mut self,
        path: DataPath,
        sidecar: Option<DataPath>,
        stream_mips: bool,
    ) -> Result<ModelId, Error> {
        amper_client_core::heap_scope!(Assets);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = stream_mips;
        let id = ModelId(u32::try_from(self.slots.len())?);
        self.slots.push(Slot {
            path,
            sidecar,
            #[cfg(target_arch = "wasm32")]
            stream_mips,
            #[cfg(target_arch = "wasm32")]
            pack_request: None,
            #[cfg(not(target_arch = "wasm32"))]
            superseded: None,
            requested: 0,
            unloaded_through: 0,
            published: 0,
            provisional: false,
            model: None,
            complete: false,
            published_source: None,
            released: false,
            recovered: 0,
            samples: Vec::new(),
            error: None,
            progress: Progress::default(),
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            dependencies: Vec::new(),
        });
        Ok(id)
    }

    /// Starts loading a reserved model when the game first needs it. A model already loading,
    /// loaded or failed is left alone.
    pub fn load(&mut self, id: ModelId) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        let slot = self.slots.get(id.0 as usize).ok_or("unknown model id")?;
        if slot.requested == 0 {
            self.reload(id)?;
        }
        Ok(())
    }

    /// Queues a new revision from the stored source, superseding any pending load.
    /// The published model stays available while the replacement loads.
    ///
    /// # Errors
    /// Fails for an unknown ID, an exhausted revision counter or a request that cannot be
    /// started. Later loading failures arrive through [`AssetEvent::Failed`].
    pub fn reload(&mut self, id: ModelId) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        let slot = self.slots.get(id.0 as usize).ok_or("unknown model id")?;
        #[cfg(target_arch = "wasm32")]
        let stream_mips = slot.stream_mips;
        #[cfg(not(target_arch = "wasm32"))]
        let stream_mips = false;
        self.reload_from(
            id,
            slot.path.clone(),
            slot.sidecar.clone(),
            stream_mips,
            false,
        )
    }

    /// Queues the next revision from an explicit source. The published model stays visible until
    /// the job completes, and a failed submission leaves the slot untouched. `recovery` marks a
    /// job that restores released pixels from the source of the published model.
    fn reload_from(
        &mut self,
        id: ModelId,
        path: DataPath,
        sidecar: Option<DataPath>,
        stream_mips: bool,
        recovery: bool,
    ) -> Result<(), Error> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = stream_mips;
        let slot = self.slots.get(id.0 as usize).ok_or("unknown model id")?;
        let requested = slot
            .requested
            .max(slot.unloaded_through)
            .checked_add(1)
            .ok_or("asset revision exhausted")?;
        #[cfg(target_arch = "wasm32")]
        let is_pack = crate::io::is_pack(path.as_path());
        #[cfg(target_arch = "wasm32")]
        let request = web::PackRequest::new()?;
        #[cfg(target_arch = "wasm32")]
        let stream_mips = stream_mips && !recovery && slot.published == 0 && is_pack;
        #[cfg(not(target_arch = "wasm32"))]
        let superseded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let job = Job {
            id,
            revision: requested,
            path,
            sidecar,
            #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
            recovery,
            #[cfg(target_arch = "wasm32")]
            stream_mips,
            #[cfg(target_arch = "wasm32")]
            discard_stream_pixels: stream_mips && self.discard_stream_pixels,
            #[cfg(target_arch = "wasm32")]
            pack_signal: is_pack.then(|| request.signal()),
            #[cfg(target_arch = "wasm32")]
            cancel_signal: request.signal(),
            #[cfg(not(target_arch = "wasm32"))]
            superseded: Arc::clone(&superseded),
        };
        #[cfg(not(target_arch = "wasm32"))]
        self.submit(job)?;
        #[cfg(target_arch = "wasm32")]
        web::submit(
            job,
            self.send.clone(),
            self.source_bytes.clone(),
            self.stream_limits.clone(),
        );
        let slot = &mut self.slots[id.0 as usize];
        // The load this one replaces stops: dropping the previous request aborts it in the browser, and the
        // native worker skips or abandons a job whose flag is set.
        #[cfg(target_arch = "wasm32")]
        {
            slot.pack_request = Some(request);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(previous) = slot.superseded.replace(superseded) {
            previous.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        slot.requested = requested;
        slot.progress = Progress::default();
        slot.error = None;
        if !recovery {
            slot.recovered = 0;
        }
        Ok(())
    }

    /// Returns a loaded or pending asset to its reserved state. Late results are
    /// discarded, and a later `load` starts a fresh revision under the same id.
    /// The source itself remains reserved. Use external paths to avoid retaining
    /// embedded source bytes.
    pub fn unload(&mut self, id: ModelId) {
        let Some(slot) = self.slots.get_mut(id.0 as usize) else {
            return;
        };
        if slot.requested == 0 {
            return;
        }
        slot.unloaded_through = std::mem::take(&mut slot.requested);
        slot.reset();
        self.unload_epoch = self.unload_epoch.wrapping_add(1);
    }

    /// Changes whenever an asset is unloaded, for consumers that cache published revisions.
    pub fn unload_epoch(&self) -> u64 {
        self.unload_epoch
    }

    /// Whether an unload invalidated this revision, including queued stream events.
    pub fn revision_unloaded(&self, id: ModelId, revision: u64) -> bool {
        revision != 0
            && self
                .slots
                .get(id.0 as usize)
                .is_some_and(|slot| revision <= slot.unloaded_through)
    }

    /// Repoints a reserved or requested model at a new source under its existing id. A game uses
    /// this to retry a model from its `.glb` when a `.zpak` passes its HEAD probe but then fails
    /// to fetch or decode. A requested slot reloads from the new source as a new revision; a
    /// reserved slot only changes source and stays inert until `load`.
    pub fn replace_source(
        &mut self,
        id: ModelId,
        path: DataPath,
        sidecar: Option<DataPath>,
        stream_mips: bool,
    ) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        #[cfg(not(target_arch = "wasm32"))]
        let _ = stream_mips;
        let requested = self
            .slots
            .get(id.0 as usize)
            .ok_or("unknown model id")?
            .requested;
        if requested > 0 {
            // Queue the job before committing the new source, so a failed submission leaves the
            // previous source, revision and watch dependencies in place.
            self.reload_from(id, path.clone(), sidecar.clone(), stream_mips, false)?;
        }
        let slot = &mut self.slots[id.0 as usize];
        slot.path = path;
        slot.sidecar = sidecar;
        #[cfg(target_arch = "wasm32")]
        {
            slot.stream_mips = stream_mips;
        }
        // The old source's dependencies no longer describe what this slot reads.
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        slot.dependencies.clear();
        Ok(())
    }

    /// Retain an immutable snapshot for a background editor bake.
    pub fn model_snapshot(&self, id: ModelId) -> Option<Arc<Model>> {
        self.slots.get(id.0 as usize)?.model.clone()
    }

    /// The published model, or `None` while a reserved model has not been loaded or its first load is pending.
    pub fn model(&self, id: ModelId) -> Option<&Model> {
        self.slots.get(id.0 as usize)?.model.as_deref()
    }

    /// Published models at the current asset boundary. Reserved models that were never loaded are omitted.
    pub fn models(&self) -> impl Iterator<Item = (ModelId, u64, &Model)> {
        self.slots.iter().enumerate().filter_map(|(index, slot)| {
            Some((
                ModelId(index as u32),
                slot.published,
                slot.model.as_deref()?,
            ))
        })
    }

    /// The published revision, or `None` before a model is published. A reserved model that was never
    /// loaded reports `None`.
    pub fn revision(&self, id: ModelId) -> Option<u64> {
        let slot = self.slots.get(id.0 as usize)?;
        slot.model.as_ref().map(|_| slot.published)
    }

    /// The requested revision, including a stream that has not published its replacement yet.
    pub fn requested_revision(&self, id: ModelId) -> Option<u64> {
        let requested = self.slots.get(id.0 as usize)?.requested;
        (requested != 0).then_some(requested)
    }

    /// Whether the published model has finished loading, including all texture mips.
    pub fn model_complete(&self, id: ModelId) -> bool {
        self.slots
            .get(id.0 as usize)
            .is_some_and(|slot| slot.complete)
    }

    /// Restores released upload data if a newer revision is not already loading. The source of the
    /// last complete publication is remembered, so a failed replacement does not make recovery
    /// retry the failed source instead of the one that produced the visible model.
    pub fn reload_released(&mut self, id: ModelId) -> Result<(), Error> {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get(id.0 as usize) else {
            return Ok(());
        };
        if !(slot.released && (slot.requested == slot.published || slot.error.is_some())) {
            return Ok(());
        }
        let recovered = slot.recovered.saturating_add(1);
        let Some((path, sidecar)) = slot.published_source.clone() else {
            return self.reload(id);
        };
        #[cfg(target_arch = "wasm32")]
        let stream_mips = slot.stream_mips;
        #[cfg(not(target_arch = "wasm32"))]
        let stream_mips = false;
        self.reload_from(id, path, sidecar, stream_mips, true)?;
        self.slots[id.0 as usize].recovered = recovered;
        Ok(())
    }

    /// Drops the pixels of one texture of a large model while the renderer still uploads the rest.
    /// The windowed client does this itself. It is for a program that uses the renderer on its own.
    ///
    /// After each frame, call it for every entry of the renderer's `take_texture_uploads`, with the
    /// revision and texture index given there. Do not call it for any other texture: the renderer
    /// still reads those, and without their pixels the upload stops and the model has to load again.
    /// Do not call it if you read the pixels yourself or upload the model with a second renderer.
    ///
    /// The size and format of the texture stay, and
    /// [`pixels_released`](Self::pixels_released) is true from then on.
    /// [`reload_released`](Self::reload_released) brings the pixels back. An unknown model or
    /// texture and a revision that is not the published one change nothing.
    ///
    /// Does nothing for a model whose data had to load again twice: more than one renderer draws
    /// it, and each would take from the others what they still have to upload.
    pub fn release_texture(&mut self, id: ModelId, revision: u64, texture: u32) {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get_mut(id.0 as usize) else {
            return;
        };
        if !slot.complete || slot.published != revision || slot.recovered >= SHARED {
            return;
        }
        let Some(model) = &mut slot.model else {
            return;
        };
        if let Some(pixels) = Arc::make_mut(model).textures.get_mut(texture as usize) {
            slot.samples
                .extend(pixels.samples().map(|samples| (texture, samples)));
            for mip in &mut pixels.mips {
                slot.released |= !std::mem::take(&mut mip.bytes).is_empty();
            }
        }
    }

    /// Small copies of textures that [`release_texture`](Self::release_texture) dropped, with
    /// their indices, for lighting that reads colours from the vertices still here.
    #[doc(hidden)]
    pub fn released_samples(&self, id: ModelId) -> &[(u32, Texture)] {
        self.slots
            .get(id.0 as usize)
            .map(|slot| slot.samples.as_slice())
            .unwrap_or_default()
    }

    /// Drops the published model's texture mip bytes after the GPU holds them.
    /// Meshes, skin, clips and texture metadata remain available during reload.
    pub fn release_pixels(&mut self, id: ModelId) {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get_mut(id.0 as usize) else {
            return;
        };
        let Some(model) = slot.model.as_mut().filter(|model| {
            // Some textures may be gone already: `release_texture`.
            let mut mips = model.textures.iter().flat_map(|texture| &texture.mips);
            slot.complete && mips.any(|mip| !mip.bytes.is_empty())
        }) else {
            return;
        };
        let mut dropped = 0;
        for texture in &mut Arc::make_mut(model).textures {
            // Keep every mip's width and height so material indices stay valid.
            for mip in &mut texture.mips {
                dropped += std::mem::take(&mut mip.bytes).len();
            }
        }
        // A model without texture bytes stays unreleased: a renderer can still upload its geometry.
        if dropped > 0 {
            slot.released = true;
        }
    }

    /// After uploading a complete revision, discard its CPU upload buffers
    /// and replace its embedded model bytes with the same external path.
    /// Call only when that file or browser URL will supply identical content
    /// on reload. Explicit sidecars are preserved. Other owners (including
    /// file requests) must release their own copies separately.
    ///
    /// Returns false without changes for stale or pending revisions, external
    /// sources, and recovered models backed by a different configured source.
    pub fn release_uploaded_to_path(&mut self, id: ModelId, revision: u64) -> bool {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get_mut(id.0 as usize) else {
            return false;
        };
        if !slot.complete || slot.published != revision || slot.requested != revision {
            return false;
        }
        let Some((published, _)) = &mut slot.published_source else {
            return false;
        };
        let same_source = published
            .embedded_bytes()
            .zip(slot.path.embedded_bytes())
            .is_some_and(|(a, b)| Arc::ptr_eq(a, b));
        if !same_source || published.as_path() != slot.path.as_path() {
            return false;
        }
        slot.path = DataPath::new(slot.path.as_path());
        *published = slot.path.clone();
        self.release_uploaded(id, revision);
        true
    }

    /// Drops the CPU upload payload after a renderer has uploaded this complete revision.
    /// Primitive bounds, mesh and material metadata, skins and animation clips remain available.
    /// Keeps the payload of a model that several renderers draw, see `release_texture`.
    #[doc(hidden)]
    pub fn release_uploaded(&mut self, id: ModelId, revision: u64) {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get(id.0 as usize) else {
            return;
        };
        if !slot.complete || slot.published != revision || slot.recovered >= SHARED {
            return;
        }
        self.release_pixels(id);
        let slot = &mut self.slots[id.0 as usize];
        slot.samples = Vec::new();
        if let Some(model) = &mut slot.model {
            // The renderer has consumed this revision's stream events by now, so the slot
            // normally holds the only reference and the buffers are cut in place.
            let model = Arc::make_mut(model);
            slot.released |= !model.lods.is_empty();
            model.lods.clear();
            for primitive in model
                .meshes
                .iter_mut()
                .flat_map(|mesh| &mut mesh.primitives)
            {
                slot.released |= !primitive.vertices.is_empty() || !primitive.indices.is_empty();
                primitive.vertices = Vec::new();
                match &mut primitive.indices {
                    crate::Indices::U16(indices) => *indices = Vec::new(),
                    crate::Indices::U32(indices) => *indices = Vec::new(),
                }
                primitive.uv1 = None;
                primitive.colors = Vec::new();
            }
        }
    }

    /// Drops the keyframes of a complete revision after the animation system took its copy.
    /// Clip names, lengths and sample counts remain, and a reload brings the keyframes back.
    #[doc(hidden)]
    pub fn release_clips(&mut self, id: ModelId, revision: u64) {
        amper_client_core::heap_scope!(Assets);
        let Some(slot) = self.slots.get_mut(id.0 as usize) else {
            return;
        };
        if !slot.complete || slot.published != revision {
            return;
        }
        if let Some(model) = &mut slot.model
            && !model.clips.is_empty()
        {
            for clip in &mut Arc::make_mut(model).clips {
                clip.tracks = Vec::new();
            }
        }
    }

    /// Whether the published revision needs its CPU upload data restored for a fresh renderer.
    /// This includes retired mesh buffers as well as texture pixels.
    pub fn pixels_released(&self, id: ModelId) -> bool {
        self.slots
            .get(id.0 as usize)
            .is_some_and(|slot| slot.released)
    }

    /// Distinct CPU model source buffers in slots, plain-file caches, and browser streams.
    /// Embedded sources remain available for explicit reload and pixel recovery.
    pub fn retained_model_source_bytes(&self) -> usize {
        let sources = self.slots.iter().flat_map(|slot| {
            std::iter::once(&slot.path).chain(slot.published_source.iter().map(|(path, _)| path))
        });
        let mut seen = std::collections::BTreeSet::new();
        let total = sources
            .filter_map(DataPath::embedded_bytes)
            .chain(self.files.model_sources())
            .filter(|bytes| seen.insert(bytes.as_ptr()))
            .map(|bytes| bytes.len())
            .sum::<usize>();
        #[cfg(target_arch = "wasm32")]
        let total = total + self.source_bytes.get() + self.files.in_flight_source_bytes();
        total
    }

    /// Total texture mip bytes currently held on the CPU across all published models.
    pub fn cpu_texture_bytes(&self) -> usize {
        self.slots
            .iter()
            .filter_map(|slot| slot.model.as_ref())
            .flat_map(|model| model.textures.iter())
            .flat_map(|texture| texture.mips.iter())
            .map(|mip| mip.bytes.len())
            .sum()
    }

    /// Whether a requested model or file has yet to arrive. A failed one no longer counts.
    pub fn is_loading(&self) -> bool {
        self.files.is_loading()
            || self.slots.iter().any(|slot| {
                slot.requested != 0
                    && slot.error.is_none()
                    && (slot.published != slot.requested || !slot.complete)
            })
    }

    /// Failure message for the current request, cleared when a new load starts.
    /// An unknown ID or a slot without a failure yields `None`.
    pub fn error(&self, id: ModelId) -> Option<&str> {
        self.slots.get(id.0 as usize)?.error.as_deref()
    }

    /// Latest transfer counts for this ID, reset on reload. Native loads do not report
    /// intermediate transfers. Only an unknown ID yields `None`.
    pub fn progress(&self, id: ModelId) -> Option<Progress> {
        Some(self.slots.get(id.0 as usize)?.progress)
    }

    /// Marks the runtime's presenting phase. Asset polling belongs to the runtime, so `poll` is a
    /// no-op while this is set. Games start reserved models with `load`; they do not poll.
    #[doc(hidden)]
    pub fn set_presenting(&mut self, presenting: bool) {
        self.presenting = presenting;
    }

    /// Takes whether a game tried to poll during presenting. The runtime reports the first one.
    #[doc(hidden)]
    pub fn take_blocked_poll(&mut self) -> bool {
        let blocked = std::mem::take(&mut self.blocked_poll);
        if blocked && !self.blocked_poll_reported {
            self.blocked_poll_reported = true;
            true
        } else {
            false
        }
    }

    /// Applies completed jobs at the caller's frame boundary. A failed reload keeps the last
    /// complete model, if one exists; geometry published by an unfinished stream is discarded.
    pub fn poll(&mut self, on_event: impl FnMut(AssetEvent)) {
        self.poll_inner(
            on_event,
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            |_, _, _| Ok(()),
        );
    }

    /// Reject a replacement that cannot bind to the running client's rigs
    /// before the renderer sees its revision.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn poll_checked(
        &mut self,
        on_event: impl FnMut(AssetEvent),
        validate: impl FnMut(ModelId, &Model, &Model) -> Result<(), Error>,
    ) {
        self.poll_inner(on_event, validate);
    }

    fn poll_inner(
        &mut self,
        mut on_event: impl FnMut(AssetEvent),
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        mut validate: impl FnMut(ModelId, &Model, &Model) -> Result<(), Error>,
    ) {
        amper_client_core::heap_scope!(Assets);
        if self.presenting {
            self.blocked_poll = true;
            return;
        }
        self.files.poll();
        #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
        self.poll_watch(&mut on_event);

        let mut published = false;
        // Results leave the worker's backlog when this poll ends, not one by one: a worker
        // woken mid-poll could decode and hand over more models than the limit in one poll.
        #[cfg(not(target_arch = "wasm32"))]
        let mut taken = 0;
        while let Ok(message) = self.receive.try_recv() {
            // Counted whether or not the slot still wants the result.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let Message::Done { backlog_bytes, .. } = &message;
                taken += *backlog_bytes;
            }
            let (id, revision) = match &message {
                #[cfg(target_arch = "wasm32")]
                Message::Progress { id, revision, .. }
                | Message::Mip { id, revision, .. }
                | Message::Geometry { id, revision, .. } => (*id, *revision),
                Message::Done { id, revision, .. } => (*id, *revision),
            };
            let slot = &mut self.slots[id.0 as usize];
            if revision != slot.requested {
                continue;
            }
            match message {
                #[cfg(target_arch = "wasm32")]
                Message::Progress { progress, .. } => slot.progress = progress,
                #[cfg(target_arch = "wasm32")]
                Message::Geometry { model, .. } => {
                    // A replacement's streamed events wait for `Ready`: publishing its geometry
                    // now would overwrite the renderer's upload while `Assets` still publishes
                    // the incumbent revision, which `prepare_model` then refuses to draw.
                    if !stream_event_allowed(slot, revision) {
                        continue;
                    }
                    // Publish the geometry, skin and clips now, so animation and rigs bind while the textures
                    // stream. The renderer already holds this revision as a streaming model, so it uploads nothing
                    // more for it; the complete model replaces this one at the same revision when the last mip lands.
                    if slot.model.is_none() {
                        slot.model = Some(Arc::clone(&model));
                        slot.published = revision;
                        slot.provisional = true;
                        slot.released = false;
                        slot.samples.clear();
                    }
                    on_event(AssetEvent::GeometryReady {
                        id,
                        revision,
                        model,
                    })
                }
                #[cfg(target_arch = "wasm32")]
                Message::Mip {
                    texture,
                    level,
                    layout,
                    mip,
                    lease,
                    ..
                } => {
                    if !stream_event_allowed(slot, revision) {
                        continue;
                    }
                    on_event(AssetEvent::MipReady {
                        id,
                        revision,
                        texture,
                        level,
                        layout,
                        mip,
                        lease,
                    });
                }
                Message::Done {
                    path,
                    sidecar,
                    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
                    recovery,
                    result,
                    #[cfg(target_arch = "wasm32")]
                    discarded_pixels,
                    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
                    dependencies,
                    ..
                } => {
                    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
                    let result = result.and_then(|model| {
                        if !recovery
                            && slot.complete
                            && let Some(old) = &slot.model
                        {
                            validate(id, old, &model)?;
                        }
                        Ok(model)
                    });
                    // A recovery job read the published source, so its dependencies must not
                    // replace the configured source's watch list.
                    #[cfg(all(feature = "dev", not(target_arch = "wasm32")))]
                    if !recovery {
                        slot.update_dependencies(dependencies, result.is_ok());
                    }
                    #[cfg(target_arch = "wasm32")]
                    {
                        slot.pack_request = None;
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        slot.superseded = None;
                    }
                    match result {
                        Ok(model) => {
                            #[cfg(target_arch = "wasm32")]
                            if discarded_pixels {
                                // Geometry was published at the same revision before any mip.
                                let geometry =
                                    slot.model.as_mut().expect("published stream geometry");
                                Arc::make_mut(geometry).textures = model.textures;
                            } else {
                                slot.model = Some(Arc::new(model));
                            }
                            #[cfg(not(target_arch = "wasm32"))]
                            {
                                slot.model = Some(Arc::new(model));
                            }
                            slot.published = revision;
                            slot.provisional = false;
                            slot.complete = true;
                            slot.published_source = Some((path, sidecar));
                            slot.released = false;
                            slot.samples.clear();
                            #[cfg(target_arch = "wasm32")]
                            {
                                slot.released = discarded_pixels
                                    && slot
                                        .model
                                        .as_ref()
                                        .is_some_and(|model| !model.textures.is_empty());
                            }
                            published = true;
                            on_event(AssetEvent::Ready { id, revision });
                        }
                        Err(error) => {
                            let error = error.to_string();
                            slot.error = Some(error.clone());
                            // A provisional stream can be from an earlier request that is still the
                            // only model published. Drop it so the slot is unpublished again; a
                            // failed reload of a complete model keeps that model.
                            if slot.provisional {
                                slot.model = None;
                                slot.published = 0;
                                slot.provisional = false;
                            }
                            on_event(AssetEvent::Failed { id, error });
                        }
                    }
                }
            }
        }
        // Pixels only arrive here and only leave by release, so sampling after a publish sees the peak.
        #[cfg(not(target_arch = "wasm32"))]
        self.backlog.0.take(taken);
        if published {
            self.peak_cpu_texture_bytes = self.peak_cpu_texture_bytes.max(self.cpu_texture_bytes());
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use amper_client_core::DataPath;

    #[test]
    fn short_idle_periods_do_not_stop_decoding_for_good() {
        assert_eq!(decode_slice(Some(10.0), 0.0), Some(9.5));
        assert_eq!(decode_slice(Some(1.9), 0.0), None);
        assert_eq!(decode_slice(None, 50.0), Some(4.0));
        // A page with 1 ms to spare in each frame of a 60 Hz screen.
        let mut frames = (1..=60u32).map(|frame| f64::from(frame) * 1000.0 / 60.0);
        let slice = frames.find_map(|waited| Some((waited, decode_slice(Some(1.0), waited)?)));
        let (waited, slice) = slice.expect("decoding goes on within a second");
        assert!(waited < IDLE_WAIT_MS + 20.0, "waited {waited} ms");
        assert_eq!(slice, 4.0);
    }

    #[test]
    fn presenting_poll_leaves_a_queued_completion_for_the_runtime() {
        let mut assets = Assets::default();
        let id = assets
            .reserve_path(
                DataPath::from_bytes("ready.zpak", Vec::new(), 0),
                None,
                false,
            )
            .unwrap();
        assets.slots[id.0 as usize].requested = 1;
        assets
            .send
            .send(Message::Done {
                id,
                revision: 1,
                path: DataPath::from_bytes("ready.zpak", Vec::new(), 0),
                sidecar: None,
                #[cfg(feature = "dev")]
                recovery: false,
                backlog_bytes: 0,
                result: Ok(Model::default()),
                #[cfg(feature = "dev")]
                dependencies: Vec::new(),
            })
            .unwrap();

        assets.set_presenting(true);
        let mut presented = 0;
        assets.poll(|_| presented += 1);
        assert_eq!(presented, 0, "presenting poll forwarded a completion");
        assert!(assets.take_blocked_poll());
        assert!(!assets.take_blocked_poll(), "the warning is reported once");

        assets.set_presenting(false);
        assets.set_presenting(true);
        let mut second_presented = 0;
        assets.poll(|_| second_presented += 1);
        assert_eq!(second_presented, 0);
        assert!(
            !assets.take_blocked_poll(),
            "the warning fired again in a second presentation phase"
        );

        assets.set_presenting(false);
        let mut ready = 0;
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id: event_id, .. } if event_id == id) {
                ready += 1;
            }
        });
        assert_eq!(ready, 1, "the runtime poll lost the queued completion");
        assert!(assets.model(id).is_some());
    }

    #[test]
    fn a_replacement_stream_waits_for_ready_so_the_old_model_stays_published() {
        let mut assets = Assets::default();
        let id = assets
            .reserve_path(
                DataPath::from_bytes("unit.zpak", Vec::new(), 0),
                None,
                false,
            )
            .unwrap();
        {
            let slot = &mut assets.slots[id.0 as usize];
            // The first stream has no incumbent, so geometry and mips flow as they arrive.
            assert!(stream_event_allowed(slot, 1));
            // Publish revision 1 provisionally, as a streamed `Geometry` would.
            slot.model = Some(Arc::new(Model::default()));
            slot.published = 1;
            slot.provisional = true;
            assert!(stream_event_allowed(slot, 1));
            // The replacement's geometry and mips are held: the renderer keeps the old upload.
            assert!(
                !stream_event_allowed(slot, 2),
                "replacement geometry reached the renderer"
            );
        }
        assert_eq!(assets.revision(id), Some(1));
        {
            let slot = &mut assets.slots[id.0 as usize];
            // `Ready` publishes revision 2; only then may its streamed events flow.
            slot.published = 2;
            slot.provisional = false;
            assert!(stream_event_allowed(slot, 2));
        }
        assert_eq!(assets.revision(id), Some(2));
    }

    #[test]
    fn replacing_a_reserved_source_queues_no_job_until_load() {
        let mut assets = Assets::default();
        let id = assets
            .reserve_path(
                DataPath::from_bytes("later.zpak", b"not a pack".to_vec(), 0),
                None,
                false,
            )
            .unwrap();
        assets
            .replace_source(
                id,
                DataPath::from_bytes("fresh.zpak", Vec::new(), 0),
                None,
                false,
            )
            .unwrap();
        for _ in 0..100 {
            assets.poll(|_| panic!("a replaced reservation emitted an event"));
        }
        assert_eq!(assets.slots[id.0 as usize].requested, 0);
        assert!(assets.worker.is_none(), "the replacement started a worker");
        assert!(matches!(
            assets.receive.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));

        // `load` is what queues the new source, and it queues exactly that source.
        let (jobs, queued) = mpsc::channel();
        assets.worker = Some(jobs);
        assets.load(id).unwrap();
        let job = queued.try_recv().expect("load queued no job");
        assert_eq!(job.revision, 1);
        assert_eq!(job.path.as_path(), std::path::Path::new("fresh.zpak"));
    }

    #[test]
    fn late_result_from_a_replaced_revision_is_ignored() {
        let mut assets = Assets::default();
        let id = assets
            .reserve_path(
                DataPath::from_bytes("old.zpak", b"not a pack".to_vec(), 0),
                None,
                false,
            )
            .unwrap();
        // Keep the replacement's job on a channel we control instead of a worker thread.
        let (jobs, queued) = mpsc::channel();
        assets.worker = Some(jobs);
        // Pretend the game already requested the old source, then swap it before its result lands.
        assets.slots[id.0 as usize].requested = 1;
        assets
            .replace_source(
                id,
                DataPath::from_bytes("new.zpak", Vec::new(), 0),
                None,
                false,
            )
            .unwrap();
        assert_eq!(assets.slots[id.0 as usize].requested, 2);
        let job = queued.try_recv().expect("the replacement queued no job");
        assert_eq!(job.revision, 2);
        assert_eq!(job.path.as_path(), std::path::Path::new("new.zpak"));

        // The old revision's result lands after the replacement; it must not publish.
        assets
            .send
            .send(Message::Done {
                id,
                revision: 1,
                path: DataPath::from_bytes("old.zpak", b"not a pack".to_vec(), 0),
                sidecar: None,
                #[cfg(feature = "dev")]
                recovery: false,
                backlog_bytes: 0,
                result: Ok(Model::default()),
                #[cfg(feature = "dev")]
                dependencies: Vec::new(),
            })
            .unwrap();
        let mut ready = 0;
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id: event_id, .. } if event_id == id) {
                ready += 1;
            }
        });
        assert_eq!(ready, 0, "the old revision published a model");
        assert!(assets.model(id).is_none());
        assert_eq!(assets.revision(id), None);

        // The replacement's own result still publishes under the same id.
        assets
            .send
            .send(Message::Done {
                id,
                revision: 2,
                path: DataPath::from_bytes("new.zpak", Vec::new(), 0),
                sidecar: None,
                #[cfg(feature = "dev")]
                recovery: false,
                backlog_bytes: 0,
                result: Ok(Model::default()),
                #[cfg(feature = "dev")]
                dependencies: Vec::new(),
            })
            .unwrap();
        assets.poll(|event| {
            if matches!(event, AssetEvent::Ready { id: event_id, .. } if event_id == id) {
                ready += 1;
            }
        });
        assert_eq!(ready, 1);
        assert_eq!(assets.revision(id), Some(2));
    }

    #[test]
    fn replacing_an_unknown_id_is_an_error() {
        let mut assets = Assets::default();
        assert!(
            assets
                .replace_source(
                    ModelId(3),
                    DataPath::from_bytes("missing.glb", Vec::new(), 0),
                    None,
                    false,
                )
                .is_err()
        );
    }

    #[test]
    fn malformed_reservation_queues_no_job_and_no_completion() {
        let mut assets = Assets::default();
        let reserved = assets
            .reserve_path(
                DataPath::from_bytes("never.zpak", b"not a pack".to_vec(), 0),
                None,
                false,
            )
            .unwrap();
        for _ in 0..100 {
            assets.poll(|_| panic!("a never-requested reservation emitted an event"));
        }
        assert_eq!(assets.slots[reserved.0 as usize].requested, 0);
        assert!(assets.worker.is_none(), "the reservation started a worker");
        assert!(matches!(
            assets.receive.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(assets.model(reserved).is_none());
    }

    #[test]
    fn retained_model_source_bytes_deduplicate_slots_and_files() {
        use std::sync::Arc;

        let mut assets = Assets::default();
        let shared = DataPath::from_bytes("shared.zpak", Arc::<[u8]>::from([1; 64]), 0);
        assert_eq!(assets.retained_model_source_bytes(), 0);
        let slot = assets.reserve_path(shared.clone(), None, false).unwrap();
        let shared_file = assets.request_file(shared);
        let unique_file = assets.request_file(DataPath::from_bytes("unique.GLB", vec![2; 32], 0));
        assets.request_file(DataPath::from_bytes("config.json", vec![3; 16], 0));
        assert_eq!(assets.retained_model_source_bytes(), 96);
        assets.release_file(shared_file);
        assets.release_file(unique_file);
        assert_eq!(assets.retained_model_source_bytes(), 64);
        assets
            .replace_source(slot, DataPath::new("remote.zpak"), None, false)
            .unwrap();
        assert_eq!(assets.retained_model_source_bytes(), 0);
    }

    /// Every event up to the `Ready` of a marker model requested now. The
    /// native worker runs jobs in order, so whatever an earlier job reports,
    /// superseded ones included, arrives before the marker.
    fn events_before_a_marker(assets: &mut Assets) -> Vec<AssetEvent> {
        use crate::{RustBlockEncoder, write_zpak};

        let pack = write_zpak(&Model::default(), 4, &RustBlockEncoder).unwrap();
        let marker = assets
            .request_path(DataPath::from_bytes("marker.zpak", pack, 0), None, false)
            .unwrap();
        let mut events = Vec::new();
        loop {
            // Block until the worker reports, then hand the message back for
            // `poll` to apply. `assets` holds a sender too, so this cannot fail.
            let message = assets.receive.recv().expect("assets holds a sender");
            assets
                .send
                .send(message)
                .expect("assets holds the receiver");
            let mut done = false;
            assets.poll(|event| {
                if matches!(event, AssetEvent::Ready { id, .. } if id == marker) {
                    done = true;
                } else {
                    events.push(event);
                }
            });
            if done {
                return events;
            }
        }
    }

    #[test]
    fn new_generated_geometry_replaces_the_old_without_unloading_it() {
        let version = |name: &str| Model {
            warnings: vec![name.to_owned()],
            ..Model::default()
        };
        let mut assets = Assets::default();
        let id = assets.reserve_terrain().unwrap();
        assets.publish_terrain(id, version("first"));
        let first = assets.revision(id).unwrap();
        let epoch = assets.unload_epoch();

        assets.publish_terrain(id, version("second"));
        let second = assets.revision(id).unwrap();
        assert!(second > first);
        assert_eq!(assets.model(id).unwrap().warnings, ["second"]);
        assert!(!assets.revision_unloaded(id, first), "still on screen");
        assert_eq!(assets.unload_epoch(), epoch);

        assets.unload(id);
        assert!(assets.revision_unloaded(id, first) && assets.revision_unloaded(id, second));
        assets.publish_terrain(id, version("third"));
        let third = assets.revision(id).unwrap();
        assert!(third > second && !assets.revision_unloaded(id, third));
        assert!(assets.model_complete(id));
    }

    #[test]
    fn superseded_and_unloaded_loads_publish_nothing() {
        use crate::{RustBlockEncoder, write_zpak};
        use std::sync::atomic::Ordering::Relaxed;

        let source = |name: &str| {
            let model = Model {
                warnings: vec![name.to_owned()],
                ..Model::default()
            };
            let pack = write_zpak(&model, 4, &RustBlockEncoder).unwrap();
            DataPath::from_bytes(format!("{name}.zpak"), pack, 0)
        };
        let mut assets = Assets::default();
        let id = assets.request_path(source("first"), None, false).unwrap();
        let first = assets.slots[0].superseded.clone().unwrap();
        assets
            .replace_source(id, source("second"), None, false)
            .unwrap();
        let second = assets.slots[0].superseded.clone().unwrap();
        assets
            .replace_source(id, source("third"), None, false)
            .unwrap();
        assert!(first.load(Relaxed) && second.load(Relaxed));

        let events = events_before_a_marker(&mut assets);
        assert!(
            matches!(events[..], [AssetEvent::Ready { revision: 3, .. }]),
            "{events:?}"
        );
        assert_eq!(assets.model(id).unwrap().warnings, ["third"]);
        assert!(assets.slots[0].superseded.is_none());

        // An unload stops the load in flight and leaves the slot reserved, with nothing half-published.
        assets.reload(id).unwrap();
        let pending = assets.slots[0].superseded.clone().unwrap();
        assets.unload(id);
        assert!(pending.load(Relaxed));
        assert!(events_before_a_marker(&mut assets).is_empty());
        assert!(assets.model(id).is_none() && assets.error(id).is_none());
        assert_eq!(assets.requested_revision(id), None);
        assert!(assets.slots[0].superseded.is_none());

        assets.load(id).unwrap();
        let events = events_before_a_marker(&mut assets);
        assert!(
            matches!(events[..], [AssetEvent::Ready { revision: 5, .. }]),
            "{events:?}"
        );
        assert_eq!(assets.model(id).unwrap().warnings, ["third"]);
    }
}
