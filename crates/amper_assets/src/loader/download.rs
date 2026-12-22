//! Browser downloads that try again when a request fails or stops partway.

use amper_client_core::Error;
use js_sys::{Promise, Reflect, Uint8Array};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortSignal, ReadableStreamDefaultReader, RequestInit, Response, Window};

use crate::io::{optional_sidecar_missing, retriable};

/// Waits before each further try, in milliseconds.
const RETRY_AFTER: [i32; 3] = [500, 1500, 4000];

#[wasm_bindgen::prelude::wasm_bindgen(inline_js = "
let shown = false;
export function amper_download_failed() {
  if (shown || !document.body) return;
  shown = true;
  const bar = document.createElement('div');
  bar.setAttribute('role', 'alert');
  bar.dataset.amperDownloadFailed = '';
  bar.style.cssText = 'position:fixed;left:50%;bottom:24px;transform:translateX(-50%);z-index:2147483647;box-sizing:border-box;width:max-content;max-width:calc(100vw - 24px);display:flex;flex-wrap:wrap;gap:12px;align-items:center;justify-content:center;padding:14px 18px;border:1px solid #fff6;border-radius:8px;background:#16191f;color:#fff;font:16px/1.4 system-ui,sans-serif';
  const text = document.createElement('span');
  text.textContent = 'Part of the game did not load. Check your connection, then reload.';
  const button = (label, style, action) => {
    const button = document.createElement('button');
    button.textContent = label;
    button.style.cssText = 'min-height:44px;padding:8px 18px;border-radius:6px;font:inherit;cursor:pointer;' + style;
    button.onclick = action;
    return button;
  };
  bar.append(text,
    button('Reload', 'border:0;background:#fff;color:#16191f;font-weight:600', () => location.reload()),
    button('Dismiss', 'border:1px solid #fff6;background:none;color:#fff', () => { bar.remove(); shown = false; }));
  // The game reads clicks and keys from the window.
  for (const event of ['pointerdown', 'pointerup', 'mousedown', 'mouseup', 'click', 'keydown', 'keyup', 'touchstart', 'touchend'])
    bar.addEventListener(event, event => event.stopPropagation());
  document.body.append(bar);
}
")]
extern "C" {
    fn amper_download_failed();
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
    timeout: Option<u32>,
    tries: usize,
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
            timeout: None,
            tries: 0,
        }
    }

    /// Ends the download, and any wait before another try, when `signal` aborts.
    pub(super) fn cancelled_by(mut self, signal: &AbortSignal) -> Self {
        self.signal = Some(signal.clone());
        self
    }

    /// Gives each try this many milliseconds.
    pub(super) fn timeout(mut self, ms: u32) -> Self {
        self.timeout = Some(ms);
        self
    }

    /// Asks until the server answers. None if an `optional` file is missing.
    pub(super) async fn open(mut self, optional: bool) -> Result<Option<Opened>, Error> {
        loop {
            let error = match self.request().await {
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
        if let Some(ms) = self.timeout {
            init.set_signal(Some(&AbortSignal::timeout_with_u32(ms)));
        } else {
            init.set_signal(self.signal.as_ref());
        }
        JsFuture::from(self.window.fetch_with_str_and_init(&self.url, &init))
            .await
            .map_err(js_error)?
            .dyn_into()
            .map_err(js_error)
    }

    /// Waits before the next try. Returns `error` when none is left or the load was cancelled.
    async fn wait(&mut self, error: Error) -> Result<(), Error> {
        let cancelled = |signal: &Option<AbortSignal>| signal.as_ref().is_some_and(|s| s.aborted());
        if cancelled(&self.signal) {
            return Err(crate::io::SUPERSEDED.into());
        }
        let Some(&ms) = RETRY_AFTER.get(self.tries) else {
            amper_download_failed();
            return Err(error);
        };
        self.tries += 1;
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

/// What must stay the same for a second response to continue the first.
#[derive(PartialEq)]
struct Version {
    etag: Option<String>,
    total: Option<u64>,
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
                download.tries = 0;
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
        if version != self.version {
            amper_download_failed();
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
        let result = JsFuture::from(self.reader.read()).await.map_err(js_error)?;
        if Reflect::get(&result, &"done".into())
            .map_err(js_error)?
            .as_bool()
            == Some(true)
        {
            return Ok(None);
        }
        let data = Reflect::get(&result, &"value".into()).map_err(js_error)?;
        Ok(Some(data.dyn_into().map_err(js_error)?))
    }
}

impl Drop for Body {
    fn drop(&mut self) {
        cancel(&self.reader);
    }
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
