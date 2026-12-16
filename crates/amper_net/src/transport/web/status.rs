use super::{PendingWt, Session, Timer, start_wt, valid_authority};
use crate::{
    status::{STATUS_LIMIT, STATUS_PATH, ServerStatus},
    transport::ConnectConfig,
};
use js_sys::Uint8Array;
use std::time::Duration;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AbortController, ReadableStreamDefaultReader, ReadableStreamReadResult, RequestInit, Response,
    Window,
};
use web_transport_trait::RecvStream;

const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads status over WebTransport, with HTTPS fallback when using browser CA trust.
/// HTTPS fallback follows browser origin rules. A supplied pin applies to WebTransport
/// only, so a pinned request never falls back to HTTPS.
pub async fn fetch_status(config: &ConnectConfig) -> Result<ServerStatus, JsValue> {
    if !valid_authority(&config.authority) {
        return Err("invalid server authority".into());
    }
    let window = web_sys::window().ok_or_else(|| JsValue::from_str("missing browser window"))?;
    let url = format!("https://{}{STATUS_PATH}", config.authority);
    let body = match within(&window, get_wt(config, &url)).await {
        Ok(body) => body,
        Err(error) if config.cert_hash.is_some() => return Err(error),
        Err(_) => within(&window, get_https(&window, &url)).await?,
    };
    serde_json::from_slice(&body).map_err(|error| JsValue::from_str(&error.to_string()))
}

async fn within<T>(
    window: &Window,
    request: impl Future<Output = Result<T, JsValue>>,
) -> Result<T, JsValue> {
    let timer = Timer::new(window, FETCH_TIMEOUT)?;
    match super::race(request, timer.wait()).await {
        super::Either::Left(result) => result,
        super::Either::Right(()) => Err("status request timed out".into()),
    }
}

async fn get_wt(config: &ConnectConfig, url: &str) -> Result<Vec<u8>, JsValue> {
    let parsed = url
        .parse()
        .map_err(|_| JsValue::from_str("invalid WebTransport URL"))?;
    let raw = start_wt(config, url)?;
    let _guard = PendingWt(Some(raw.clone()));
    let _closed = JsFuture::from(raw.closed());
    JsFuture::from(raw.ready()).await?;
    let session = Session::new(raw, parsed);
    let mut stream = session.accept_uni().await.map_err(wt_error)?;
    let mut length = [0; 8];
    fill(&mut stream, &mut length).await?;
    let length = u64::from_be_bytes(length);
    if length > STATUS_LIMIT as u64 {
        return Err("status exceeds the response size limit".into());
    }
    let mut body = vec![0; length as usize];
    fill(&mut stream, &mut body).await?;
    Ok(body)
}

async fn fill(
    stream: &mut web_transport_wasm::RecvStream,
    mut dst: &mut [u8],
) -> Result<(), JsValue> {
    while !dst.is_empty() {
        let count = RecvStream::read(stream, dst)
            .await
            .map_err(wt_error)?
            .ok_or_else(|| JsValue::from_str("truncated status response"))?;
        dst = &mut dst[count..];
    }
    Ok(())
}

fn wt_error(error: web_transport_wasm::Error) -> JsValue {
    JsValue::from_str(&error.to_string())
}

struct AbortFetch(AbortController);

impl Drop for AbortFetch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn get_https(window: &Window, url: &str) -> Result<Vec<u8>, JsValue> {
    let abort = AbortFetch(AbortController::new()?);
    let options = RequestInit::new();
    options.set_signal(Some(&abort.0.signal()));
    let response: Response = JsFuture::from(window.fetch_with_str_and_init(url, &options))
        .await?
        .dyn_into()?;
    if response.status() != 200 {
        return Err(format!("status request answered HTTP {}", response.status()).into());
    }
    let stream = response
        .body()
        .ok_or_else(|| JsValue::from_str("missing status response body"))?;
    let reader = ReadableStreamDefaultReader::new(&stream)?;
    let mut body = Vec::new();
    loop {
        let result: ReadableStreamReadResult =
            JsFuture::from(reader.read()).await?.unchecked_into();
        if result.get_done() == Some(true) {
            return Ok(body);
        }
        let chunk: Uint8Array = result.get_value().dyn_into()?;
        let offset = body.len();
        let count = chunk.length() as usize;
        if count > STATUS_LIMIT - offset {
            return Err("status exceeds the response size limit".into());
        }
        body.resize(offset + count, 0);
        chunk.copy_to(&mut body[offset..]);
    }
}
