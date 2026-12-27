//! Browser downloads that try again when a request fails or stops partway.

use std::cell::Cell;

use amper_client_core::Error;
use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    AbortController, AbortSignal, ReadableStreamDefaultReader, RequestCache, RequestInit, Response,
    Window,
};

use crate::io::{
    DownloadVersion as Version, Retries, STALL_AFTER, Stall, optional_sidecar_missing, retriable,
};

thread_local! {
    /// The chunks all downloads have received.
    static ARRIVALS: Cell<u64> = const { Cell::new(0) };
}

const FAILED: &str = "Part of the game did not load. Check your connection, then reload.";

#[wasm_bindgen::prelude::wasm_bindgen(module = "/web/load.js")]
extern "C" {
    #[wasm_bindgen(js_name = amperLoadFailed)]
    // With an argument, wasm-bindgen imports this by name like the engine's other scripts. A game
    // that pastes those scripts into its page relies on that.
    fn load_failed(message: &str);
}

/// Shows a message with a reload button at the bottom of the page. The first one stays.
#[doc(hidden)]
pub fn show_reload(message: &str) {
    load_failed(message);
}

/// Downloads a file, or returns None when the server does not have it.
///
/// A request that fails or stops partway is tried again after short waits. If it still fails, the
/// page shows a message with a reload button and this returns the error. Use it for files the game
/// loads itself. The asset loader already does the same.
///
/// # Errors
/// Returns an error when the server refuses the file or every try fails.
pub async fn download(url: &str) -> Result<Option<Vec<u8>>, Error> {
    let window = web_sys::window().ok_or("fetch requires a browser window")?;
    let Some(opened) = Download::new(&window, url).open(true).await? else {
        return Ok(None);
    };
    if opened.response.body().is_none() {
        return Ok(Some(Vec::new()));
    }
    let mut body = Body::new(opened, u64::from(u32::MAX))?;
    let mut bytes = Vec::with_capacity(body.total().unwrap_or(0).min(1 << 28) as usize);
    while let Some(chunk) = body.next().await? {
        let start = bytes.len();
        bytes.resize(start + chunk.length() as usize, 0);
        chunk.copy_to(&mut bytes[start..]);
    }
    Ok(Some(bytes))
}

/// One file to fetch, and the tries it has used.
pub(super) struct Download {
    window: Window,
    url: String,
    signal: Option<AbortSignal>,
    retries: Retries,
    /// Set after a failure. The browser may have kept an error page, so ask the server.
    skip_cache: bool,
}

/// An answered request, and what is needed to ask again.
pub(super) struct Opened {
    download: Download,
    pub(super) response: Response,
}

impl Download {
    pub(super) fn new(window: &Window, url: &str) -> Self {
        Self {
            window: window.clone(),
            url: url.to_owned(),
            signal: None,
            retries: Retries::default(),
            skip_cache: false,
        }
    }

    /// Ends the download, and any wait before another try, when `signal` aborts.
    pub(super) fn cancelled_by(mut self, signal: &AbortSignal) -> Self {
        self.signal = Some(signal.clone());
        self
    }

    /// Asks until the server answers. None if an `optional` file is missing.
    pub(super) async fn open(mut self, optional: bool) -> Result<Option<Opened>, Error> {
        loop {
            let response = self.request().await;
            if self.signal.as_ref().is_some_and(AbortSignal::aborted) {
                return Err(crate::io::SUPERSEDED.into());
            }
            let error = match response {
                Ok(response) if optional_sidecar_missing(optional, response.status()) => {
                    return Ok(None);
                }
                Ok(response) if response.ok() => {
                    return Ok(Some(Opened {
                        download: self,
                        response,
                    }));
                }
                Ok(response) => {
                    let status = response.status();
                    let error = format!("fetch {} returned HTTP {status}", self.url).into();
                    if !retriable(status) {
                        return Err(error);
                    }
                    error
                }
                Err(error) => error,
            };
            self.wait(error).await?;
        }
    }

    async fn request(&self) -> Result<Response, Error> {
        #[cfg(feature = "load-profile")]
        let _timer = crate::load_profile::Stage::Fetch.time();
        let init = RequestInit::new();
        if self.skip_cache {
            init.set_cache(RequestCache::Reload);
        }
        // A stalled request ends alone, so that it can be made again under the caller's signal.
        let request = AbortController::new().map_err(js_error)?;
        if let Some(signal) = &self.signal {
            if signal.aborted() {
                request.abort();
            }
            let abort: Function = Reflect::get(&request, &"abort".into())
                .and_then(JsCast::dyn_into)
                .map_err(js_error)?;
            signal
                .add_event_listener_with_callback("abort", &abort.bind0(&request))
                .map_err(js_error)?;
        }
        init.set_signal(Some(&request.signal()));
        let answer = self.window.fetch_with_str_and_init(&self.url, &init);
        let Some(response) = unless_stalled(&self.window, &answer).await? else {
            request.abort();
            return Err(stalled());
        };
        response.dyn_into().map_err(js_error)
    }

    /// Waits before the next try. Returns `error` when none is left or the load was cancelled.
    async fn wait(&mut self, error: Error) -> Result<(), Error> {
        let cancelled = |signal: &Option<AbortSignal>| signal.as_ref().is_some_and(|s| s.aborted());
        if cancelled(&self.signal) {
            return Err(crate::io::SUPERSEDED.into());
        }
        let Some(ms) = self.retries.take() else {
            load_failed(FAILED);
            return Err(error);
        };
        self.skip_cache = true;
        log::warn!("{}: {error}, trying again in {ms} ms", self.url);
        let window = &self.window;
        JsFuture::from(Promise::new(&mut |resolve, _| {
            let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
        }))
        .await
        .map_err(js_error)?;
        if cancelled(&self.signal) {
            return Err(crate::io::SUPERSEDED.into());
        }
        Ok(())
    }
}

/// A response body. If it stops partway it is fetched again, and what was already read is skipped.
pub(super) struct Body {
    download: Option<Download>,
    reader: ReadableStreamDefaultReader,
    version: Version,
    received: u64,
    skip: u64,
    limit: u64,
}

impl Body {
    pub(super) fn new(opened: Opened, limit: u64) -> Result<Self, Error> {
        let (reader, version) = read(&opened.response)?;
        Ok(Self {
            download: Some(opened.download),
            reader,
            version,
            received: 0,
            skip: 0,
            limit,
        })
    }

    pub(super) fn total(&self) -> Option<u64> {
        self.version.total
    }

    pub(super) fn received(&self) -> u64 {
        self.received
    }

    pub(super) async fn next(&mut self) -> Result<Option<Uint8Array>, Error> {
        loop {
            let chunk = match self.read_chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) if self.skip == 0 => return Ok(None),
                Ok(None) => return Err("the file changed while it was loading".into()),
                Err(error) => {
                    self.reopen(error).await?;
                    continue;
                }
            };
            let skipped = self.skip.min(u64::from(chunk.length())) as u32;
            self.skip -= u64::from(skipped);
            if skipped == chunk.length() {
                continue;
            }
            let chunk = chunk.subarray(skipped, chunk.length());
            self.received += u64::from(chunk.length());
            if self.received > self.limit {
                return Err("download exceeds the size limit".into());
            }
            if let Some(download) = &mut self.download {
                download.retries.received(self.received);
            }
            return Ok(Some(chunk));
        }
    }

    async fn reopen(&mut self, error: Error) -> Result<(), Error> {
        let mut download = self.download.take().ok_or("the download has ended")?;
        download.wait(error).await?;
        let opened = download
            .open(false)
            .await?
            .ok_or("missing asset response")?;
        let (reader, version) = read(&opened.response)?;
        if !self.version.can_continue(&version, self.received) {
            cancel(&reader);
            load_failed(FAILED);
            return Err("the file changed while it was loading".into());
        }
        cancel(&std::mem::replace(&mut self.reader, reader));
        self.download = Some(opened.download);
        self.skip = self.received;
        Ok(())
    }

    async fn read_chunk(&mut self) -> Result<Option<Uint8Array>, Error> {
        #[cfg(feature = "load-profile")]
        let _timer = crate::load_profile::Stage::Fetch.time();
        let window = web_sys::window().ok_or("fetch requires a browser window")?;
        let Some(result) = unless_stalled(&window, &self.reader.read()).await? else {
            cancel(&self.reader);
            return Err(stalled());
        };
        if Reflect::get(&result, &"done".into())
            .map_err(js_error)?
            .as_bool()
            == Some(true)
        {
            return Ok(None);
        }
        let data = Reflect::get(&result, &"value".into()).map_err(js_error)?;
        let chunk: Uint8Array = data.dyn_into().map_err(js_error)?;
        if chunk.length() > 0 {
            ARRIVALS.set(ARRIVALS.get() + 1);
        }
        Ok(Some(chunk))
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        cancel(&self.reader);
    }
}

/// The object `arrival` resolves with, or None when the connection has stalled.
async fn unless_stalled(window: &Window, arrival: &Promise) -> Result<Option<JsValue>, Error> {
    let mut stall = Stall::new(ARRIVALS.get());
    loop {
        let mut timer = None;
        let step = Promise::new(&mut |resolve, _| {
            timer = window
                .set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, Stall::STEP)
                .ok();
        });
        let result = JsFuture::from(Promise::race(&Array::of2(arrival, &step))).await;
        if let Some(timer) = timer {
            window.clear_timeout_with_handle(timer);
        }
        let result = result.map_err(js_error)?;
        // The timer resolves with nothing.
        if !result.is_undefined() {
            return Ok(Some(result));
        }
        // Nothing decodes in a hidden page, so its unread downloads may hold up the others.
        let hidden = window.document().is_some_and(|page| page.hidden());
        if !hidden && stall.waited(ARRIVALS.get()) {
            return Ok(None);
        }
    }
}

fn stalled() -> Error {
    format!("no data for {} s", STALL_AFTER / 1000).into()
}

fn read(response: &Response) -> Result<(ReadableStreamDefaultReader, Version), Error> {
    let body = response.body().ok_or("fetch response has no body")?;
    let reader = body
        .get_reader()
        .dyn_into()
        .map_err(|error| js_error(error.into()))?;
    let headers = response.headers();
    let version = Version {
        etag: headers.get("etag").map_err(js_error)?,
        modified: headers.get("last-modified").map_err(js_error)?,
        total: headers
            .get("content-length")
            .map_err(js_error)?
            .and_then(|value| value.parse().ok()),
    };
    Ok((reader, version))
}

fn cancel(reader: &ReadableStreamDefaultReader) {
    // Attach a rejection handler to cancellation so a network error stays in the Rust result.
    let cancelled = reader.cancel();
    spawn_local(async move {
        let _ = JsFuture::from(cancelled).await;
    });
}

pub(super) fn js_error(value: JsValue) -> Error {
    value
        .as_string()
        .unwrap_or_else(|| format!("{value:?}"))
        .into()
}
