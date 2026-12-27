use std::sync::{Arc, mpsc::Sender};
use std::{cell::Cell, collections::BTreeMap, rc::Rc};

use amper_client_core::{Error, asset_path::dependency_url_path};
use js_sys::{Promise, Reflect, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AbortController, AbortSignal, IdleDeadline, IdleRequestOptions, Performance, Url, Window,
};

use super::download::{Body, Download, Opened, js_error};
use super::{IDLE_WAIT_MS, Job, Message, Progress, decode_slice};
use crate::import::ParsedGlb;
use crate::io::{default_sidecar, parse_sidecar, requested_sidecar};
use crate::pack::MAX_PACK_SIZE;
use crate::{
    Model, PackStep, STREAM_MIP_BYTES, STREAM_PACK_SOURCE_BYTES, StreamBudget, StreamLease,
    ZpakStream,
};

#[derive(Clone, Default)]
pub(super) struct SourceBytes(Rc<Cell<usize>>);

impl SourceBytes {
    pub(super) fn get(&self) -> usize {
        self.0.get()
    }

    pub(super) fn track(&self, enabled: bool) -> SourceReservation {
        SourceReservation {
            total: enabled.then(|| self.clone()),
            bytes: 0,
        }
    }
}

pub(super) struct SourceReservation {
    total: Option<SourceBytes>,
    bytes: usize,
}

impl SourceReservation {
    pub(super) fn set(&mut self, bytes: usize) {
        if let Some(total) = &self.total {
            total.0.set(total.get() - self.bytes + bytes);
            self.bytes = bytes;
        }
    }
}

impl Drop for SourceReservation {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// Aborts an obsolete load, so it stops downloading and decoding and cannot keep a shared input reservation.
pub(super) struct PackRequest(AbortController);

impl PackRequest {
    pub(super) fn new() -> Result<Self, Error> {
        AbortController::new().map(Self).map_err(js_error)
    }

    pub(super) fn signal(&self) -> AbortSignal {
        self.0.signal()
    }
}

impl Drop for PackRequest {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct StreamLimits {
    source: StreamBudget,
    decoded: StreamBudget,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            source: StreamBudget::new(STREAM_PACK_SOURCE_BYTES),
            decoded: StreamBudget::new(STREAM_MIP_BYTES),
        }
    }
}

pub(super) fn submit(
    job: Job,
    send: Sender<Message>,
    sources: SourceBytes,
    limits: Rc<StreamLimits>,
) {
    spawn_local(amper_client_core::heap_scope!(async Assets, async move {
        let result = load(&job, &send, &sources, &limits)
            .await
            .map_err(|error| job.path.error(error));
        let _ = send.send(Message::Done {
            id: job.id,
            revision: job.revision,
            path: job.path,
            sidecar: job.sidecar,
            result,
            discarded_pixels: job.discard_stream_pixels,
        });
    }));
}

async fn load(
    job: &Job,
    send: &Sender<Message>,
    sources: &SourceBytes,
    limits: &StreamLimits,
) -> Result<Model, Error> {
    let window = web_sys::window().ok_or("fetch requires a browser window")?;
    let performance = window
        .performance()
        .ok_or("browser performance clock unavailable")?;
    let budget = FrameBudget {
        performance,
        window,
    };
    let url = job
        .path
        .as_path()
        .to_str()
        .ok_or("asset URL must be UTF-8")?;
    let send_progress = |bytes_received, total_bytes| {
        let _ = send.send(Message::Progress {
            id: job.id,
            revision: job.revision,
            progress: Progress {
                bytes_received,
                total_bytes,
            },
        });
    };
    let mut source = sources.track(true);
    if let Some(signal) = &job.pack_signal {
        check_cancelled(signal)?;
        if job.sidecar.is_some() {
            return Err("APAK already contains its sidecar".into());
        }
        let download = if let Some(bytes) = job.path.embedded_bytes() {
            let len = bytes.len() as u64;
            if len > MAX_PACK_SIZE as u64 {
                return Err("APAK exceeds the size limit".into());
            }
            send_progress(len, Some(len));
            PackDownload::Embedded(bytes)
        } else {
            let opened = Download::new(&budget.window, url)
                .cancelled_by(signal)
                .open(false)
                .await?
                .ok_or("missing asset response")?;
            PackDownload::Fetch(Body::new(opened, MAX_PACK_SIZE as u64)?)
        };
        return load_pack(
            download,
            job,
            send,
            &budget,
            limits,
            &mut source,
            send_progress,
        )
        .await;
    }

    let signal = &job.cancel_signal;
    check_cancelled(signal)?;
    let (bytes, base) = if let Ok(bytes) = job.path.read() {
        (
            bytes.into_owned(),
            Url::new_with_base(url, &budget.window.location().href().map_err(js_error)?)
                .map_err(js_error)?
                .href(),
        )
    } else {
        // The download itself is aborted with the request; the steps after it check between awaits.
        let opened = Download::new(&budget.window, url)
            .cancelled_by(signal)
            .open(false)
            .await?
            .ok_or("missing asset response")?;
        let base = opened.response.url();
        let bytes = read_body(opened, MAX_PACK_SIZE as u64, &mut source, send_progress).await?;
        (bytes, base)
    };
    source.set(bytes.capacity());
    budget.yield_if_needed().await?;
    check_cancelled(signal)?;
    let glb = {
        #[cfg(feature = "load-profile")]
        let _timer = crate::load_profile::Stage::Decode.time();
        ParsedGlb::new(&bytes)?
    };
    drop(bytes);
    source.set(glb.blob_capacity());
    let fetch_sidecar = async |path: &std::path::Path, url: &str, optional: bool| {
        requested_sidecar(
            path,
            optional,
            signal,
            AbortSignal::aborted,
            async |signal: &AbortSignal, optional| {
                let Some(opened) = Download::new(&budget.window, url)
                    .cancelled_by(signal)
                    .open(optional)
                    .await?
                else {
                    return Ok(None);
                };
                read_body(
                    opened,
                    MAX_PACK_SIZE as u64,
                    &mut sources.track(false),
                    |_, _| {},
                )
                .await
                .map(Some)
            },
        )
        .await
    };
    let sidecar = if let Some(path) = &job.sidecar {
        if let Ok(bytes) = path.read() {
            check_cancelled(signal)?;
            Some(parse_sidecar(path.as_path(), &bytes)?)
        } else {
            let url = path.as_path().to_str().ok_or("sidecar URL must be UTF-8")?;
            fetch_sidecar(path.as_path(), url, false).await?
        }
    } else {
        let base_url = Url::new(&base).map_err(js_error)?;
        let pathname = std::path::PathBuf::from(base_url.pathname());
        let path = default_sidecar(&pathname);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("missing GLB file name")?;
        let url =
            Url::new_with_base(&dependency_url_path(name)?, &base_url.href()).map_err(js_error)?;
        fetch_sidecar(&path, &url.href(), true).await?
    };

    let mut dependencies = BTreeMap::new();
    for uri in glb.dependencies() {
        check_cancelled(signal)?;
        let path = dependency_url_path(uri)?;
        let url = Url::new_with_base(&path, &base).map_err(js_error)?;
        let opened = Download::new(&budget.window, &url.href())
            .cancelled_by(signal)
            .open(false)
            .await?
            .ok_or("missing GLB dependency response")?;
        let mut source = sources.track(true);
        let bytes = read_body(opened, MAX_PACK_SIZE as u64, &mut source, |_, _| {}).await?;
        dependencies.insert(uri.to_owned(), (bytes, source));
    }
    budget.yield_if_needed().await?;
    // The import runs to its end once started: it has no step to stop at.
    check_cancelled(signal)?;
    #[cfg(feature = "load-profile")]
    let _timer = crate::load_profile::Stage::Decode.time();
    let (mut model, pngs) = glb.import(sidecar, &mut |uri| {
        dependencies
            .get(uri)
            .map(|(bytes, _)| bytes.clone())
            .ok_or_else(|| format!("missing GLB dependency {uri}").into())
    })?;
    // Stay within the portable content limit without building a full chain on the main thread.
    for slot in pngs {
        model.textures[slot].cap_size(2048)?;
    }
    Ok(model)
}

enum PackDownload<'a> {
    Embedded(&'a [u8]),
    Fetch(Body),
}

enum PackChunk<'a> {
    Embedded(&'a [u8]),
    Fetch(Uint8Array),
}

impl PackChunk<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Embedded(bytes) => bytes.len(),
            Self::Fetch(bytes) => bytes.length() as usize,
        }
    }

    fn copy(&self, start: usize, out: &mut [u8]) {
        let end = start + out.len();
        match self {
            Self::Embedded(bytes) => out.copy_from_slice(&bytes[start..end]),
            Self::Fetch(bytes) => bytes.subarray(start as u32, end as u32).copy_to(out),
        }
    }
}

impl<'a> PackDownload<'a> {
    /// A decoder told what this download knows of the pack's length, which bounds what it reserves ahead.
    fn stream(&self) -> ZpakStream {
        match self {
            Self::Embedded(bytes) => ZpakStream::with_source_len(bytes.len()),
            Self::Fetch(body) => match body.total().and_then(|total| usize::try_from(total).ok()) {
                Some(total) => ZpakStream::with_source_hint(total),
                None => ZpakStream::default(),
            },
        }
    }

    async fn next(
        &mut self,
        progress: &mut impl FnMut(u64, Option<u64>),
    ) -> Result<Option<PackChunk<'a>>, Error> {
        match self {
            Self::Embedded(bytes) => {
                let bytes = std::mem::take(bytes);
                Ok((!bytes.is_empty()).then_some(PackChunk::Embedded(bytes)))
            }
            Self::Fetch(body) => {
                let bytes = body.next().await?;
                if bytes.is_some() {
                    progress(body.received(), body.total());
                }
                Ok(bytes.map(PackChunk::Fetch))
            }
        }
    }
}

async fn load_pack(
    mut download: PackDownload<'_>,
    job: &Job,
    send: &Sender<Message>,
    frame: &FrameBudget,
    limits: &StreamLimits,
    source: &mut SourceReservation,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Model, Error> {
    let signal = job.pack_signal.as_ref().expect("packed request");
    let mut pack = download.stream();
    let mut input_lease = None;
    let mut mip_lease = None;
    let mut chunk = None;
    let mut pos = 0;
    loop {
        let buffered = pack.source_capacity();
        source.set(buffered);
        if buffered == 0 {
            drop(input_lease.take());
        }
        frame.yield_if_needed().await?;
        check_cancelled(signal)?;
        if let Some(bytes) = pack.next_mip_bytes().filter(|_| job.stream_mips) {
            mip_lease = Some(frame.reserve(&limits.decoded, bytes, signal).await?);
        }
        match pack.advance()? {
            PackStep::NeedBytes => {
                // The preceding input unit has been consumed before asking for the next.
                drop(input_lease.take());
                input_lease = Some(
                    frame
                        .reserve(&limits.source, pack.input_needed(), signal)
                        .await?,
                );
                while pack.input_needed() > 0 {
                    if chunk
                        .as_ref()
                        .is_none_or(|bytes: &PackChunk<'_>| pos == bytes.len())
                    {
                        chunk = download.next(&mut progress).await?;
                        pos = 0;
                    }
                    let bytes = chunk.as_ref().ok_or("truncated APAK data")?;
                    let len = pack.input_needed().min(bytes.len() - pos);
                    pack.push_with(len, |out| {
                        bytes.copy(pos, out);
                        Ok(())
                    })?;
                    source.set(pack.source_capacity());
                    pos += len;
                }
            }
            PackStep::Model if job.stream_mips => {
                let geometry = if job.discard_stream_pixels {
                    pack.take_geometry()
                } else {
                    pack.model().cloned()
                }
                .expect("decoded geometry");
                send.send(Message::Geometry {
                    id: job.id,
                    revision: job.revision,
                    model: Arc::new(geometry),
                })?;
            }
            PackStep::Mip {
                texture,
                level,
                layout,
                mip,
            } if job.stream_mips => {
                let mip = if job.discard_stream_pixels {
                    pack.take_mip().expect("decoded mip")
                } else {
                    amper_client_core::heap_scope!(TextureStream, mip.clone())
                };
                send.send(Message::Mip {
                    id: job.id,
                    revision: job.revision,
                    texture,
                    level,
                    layout,
                    mip,
                    lease: mip_lease.take(),
                })?;
            }
            PackStep::Complete => {
                if chunk.as_ref().is_some_and(|bytes| pos < bytes.len())
                    || download.next(&mut progress).await?.is_some()
                {
                    return Err("trailing bytes in APAK".into());
                }
                return pack.finish();
            }
            _ => {}
        }
    }
}

thread_local! {
    static DECODE_UNTIL: Cell<f64> = const { Cell::new(0.0) };
}

struct FrameBudget {
    performance: Performance,
    window: Window,
}

impl FrameBudget {
    async fn yield_if_needed(&self) -> Result<(), Error> {
        let now = self.performance.now();
        let mut until = DECODE_UNTIL.get();
        if until == 0.0 {
            until = now + 4.0;
            DECODE_UNTIL.set(until);
        }
        if now >= until {
            if self.has_idle_callback() {
                return self.wait_for_idle().await;
            }
            self.wait_for_frame().await?;
        }
        Ok(())
    }

    async fn reserve(
        &self,
        budget: &StreamBudget,
        bytes: usize,
        signal: &AbortSignal,
    ) -> Result<StreamLease, Error> {
        // In arrival order, so a unit larger than the budget is not passed over until every other stream
        // happens to be idle. A cancelled load drops its turn with this future.
        let turn = budget.queue();
        loop {
            check_cancelled(signal)?;
            if let Some(lease) = turn.try_reserve(bytes) {
                return Ok(lease);
            }
            self.wait_for_frame().await?;
        }
    }

    fn has_idle_callback(&self) -> bool {
        Reflect::has(&self.window, &JsValue::from_str("requestIdleCallback")).unwrap_or(false)
    }

    /// Decodes in the idle time between frames: the browser ends an idle period before the next frame is due, so
    /// decoding no longer adds to the frame. See [`decode_slice`] for a page that is seldom idle.
    async fn wait_for_idle(&self) -> Result<(), Error> {
        let started = self.performance.now();
        loop {
            let left = IDLE_WAIT_MS - (self.performance.now() - started);
            let deadline: IdleDeadline = JsFuture::from(Promise::new(&mut |resolve, reject| {
                let options = IdleRequestOptions::new();
                options.set_timeout(left.max(1.0) as u32);
                if let Err(error) = self
                    .window
                    .request_idle_callback_with_options(&resolve, &options)
                {
                    let _ = reject.call1(&JsValue::UNDEFINED, &error);
                }
            }))
            .await
            .map_err(js_error)?
            .dyn_into()
            .map_err(js_error)?;
            let now = self.performance.now();
            let idle = (!deadline.did_timeout()).then(|| deadline.time_remaining());
            if let Some(slice) = decode_slice(idle, now - started) {
                let until = now + slice;
                DECODE_UNTIL.set(DECODE_UNTIL.get().max(until));
                return Ok(());
            }
        }
    }

    /// A 4 ms slice at the next animation frame (browsers without `requestIdleCallback`).
    async fn wait_for_frame(&self) -> Result<(), Error> {
        let timestamp = JsFuture::from(Promise::new(&mut |resolve, reject| {
            if let Err(error) = self.window.request_animation_frame(&resolve) {
                let _ = reject.call1(&JsValue::UNDEFINED, &error);
            }
        }))
        .await
        .map_err(js_error)?;
        let deadline = timestamp.as_f64().unwrap_or_else(|| self.performance.now()) + 4.0;
        DECODE_UNTIL.set(DECODE_UNTIL.get().max(deadline));
        Ok(())
    }
}

pub(super) async fn read_body(
    opened: Opened,
    limit: u64,
    source: &mut SourceReservation,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, Error> {
    let mut body = Body::new(opened, limit)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await? {
        let start = bytes.len();
        let len = chunk.length() as usize;
        let expected = body.total().filter(|&total| total <= limit).unwrap_or(0) as usize;
        if start == 0 && expected > len {
            bytes.reserve_exact(expected);
        }
        bytes.resize(start + len, 0);
        chunk.copy_to(&mut bytes[start..]);
        source.set(bytes.capacity());
        progress(body.received(), body.total());
    }
    Ok(bytes)
}

/// Reads a whole body into the allocation its `Arc` keeps, sized from `Content-Length`, so a plain file is not
/// held twice while a `Vec` is converted. A body that turns out longer or shorter than the header said (a
/// compressed response, whose header counts encoded bytes) or that has no length is collected and copied once.
pub(super) async fn read_body_shared(
    opened: Opened,
    limit: u64,
    source: &mut SourceReservation,
) -> Result<Arc<[u8]>, Error> {
    let mut body = Body::new(opened, limit)?;
    let total = body
        .total()
        .filter(|&total| total <= limit)
        .and_then(|total| usize::try_from(total).ok())
        .unwrap_or(0);
    let mut bytes: Arc<[u8]> = std::iter::repeat_n(0, total).collect();
    source.set(total);
    let mut filled = 0;
    let mut overflow = Vec::new();
    while let Some(chunk) = body.next().await? {
        let len = chunk.length() as usize;
        if overflow.is_empty() && filled + len <= total {
            let buffer = Arc::get_mut(&mut bytes).expect("unshared file buffer");
            chunk.copy_to(&mut buffer[filled..filled + len]);
            filled += len;
        } else {
            let start = overflow.len();
            overflow.resize(start + len, 0);
            chunk.copy_to(&mut overflow[start..]);
            source.set(total + overflow.capacity());
        }
    }
    if filled == total && overflow.is_empty() {
        return Ok(bytes);
    }
    let joined: Arc<[u8]> = [&bytes[..filled], &overflow].concat().into();
    source.set(joined.len());
    Ok(joined)
}

fn check_cancelled(signal: &AbortSignal) -> Result<(), Error> {
    if signal.aborted() {
        Err(crate::io::SUPERSEDED.into())
    } else {
        Ok(())
    }
}

pub(crate) async fn terrain_bytes(url: &str, limit: u64) -> std::io::Result<Vec<u8>> {
    let window = web_sys::window().ok_or_else(|| std::io::Error::other("no window"))?;
    let opened = Download::new(&window, url)
        .answer_expected()
        .open(false)
        .await
        .map_err(|e| std::io::Error::other(format!("{url}: {e}")))?
        .ok_or(std::io::ErrorKind::NotFound)?;
    read_body(
        opened,
        limit,
        &mut SourceReservation {
            total: None,
            bytes: 0,
        },
        |_, _| {},
    )
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))
}
