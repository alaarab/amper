//! Track plain file requests independently of model loading.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
};

use amper_client_core::{DataPath, Error};

use super::Assets;

/// The most bytes a plain-file request may load, on native and in the browser alike.
const MAX_FILE_SIZE: u64 = 512 * 1024 * 1024;

/// Identifies one plain-file request within the `Assets` that created it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileId {
    owner: u64,
    index: usize,
}

/// The state of a plain-file request at the current asset boundary.
#[derive(Clone, Copy, Debug)]
pub enum FileState<'a> {
    /// The result has yet to be published by `Assets::poll`.
    Loading,
    /// The complete file is available to read or clone.
    Ready(
        /// Shared file contents. Clone the `Arc` to retain them across polls.
        &'a Arc<[u8]>,
    ),
    /// The read failed or the ID is unknown.
    Failed(
        /// Diagnostic for the failed read or invalid request ID.
        &'a str,
    ),
    /// The game released this request.
    Released,
}

fn is_model_source(path: &DataPath) -> bool {
    let path = crate::io::without_query(path.as_path(), cfg!(target_arch = "wasm32"));
    crate::io::is_pack(path)
        || path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("glb"))
}

enum FileSlot {
    Loading {
        model_source: bool,
        /// Ends the download when the slot is released or replaced.
        #[cfg(target_arch = "wasm32")]
        _request: Option<super::web::PackRequest>,
    },
    Ready {
        bytes: Arc<[u8]>,
        model_source: bool,
    },
    Failed(String),
}

type ReadResult = Result<Arc<[u8]>, String>;
struct Completed {
    index: usize,
    result: ReadResult,
    #[cfg(target_arch = "wasm32")]
    _source: Option<super::web::SourceReservation>,
}

pub(super) struct Files {
    pub(super) owner: u64,
    next_index: usize,
    slots: BTreeMap<usize, FileSlot>,
    #[cfg(target_arch = "wasm32")]
    source_bytes: super::web::SourceBytes,
    send: Sender<Completed>,
    receive: Receiver<Completed>,
    #[cfg(not(target_arch = "wasm32"))]
    worker: Option<Sender<(usize, DataPath)>>,
}

impl Default for Files {
    fn default() -> Self {
        static NEXT_OWNER: AtomicU64 = AtomicU64::new(0);
        let (send, receive) = mpsc::channel();
        Self {
            owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            next_index: 0,
            slots: BTreeMap::new(),
            #[cfg(target_arch = "wasm32")]
            source_bytes: super::web::SourceBytes::default(),
            send,
            receive,
            #[cfg(not(target_arch = "wasm32"))]
            worker: None,
        }
    }
}

impl Assets {
    /// Starts a new background read from disk or a browser URL and returns its ID. Reads larger
    /// than 512 MiB fail on both targets. A path that already holds bytes is ready immediately.
    pub fn request_file(&mut self, path: DataPath) -> FileId {
        amper_client_core::heap_scope!(Assets);
        let id = self.next_file();
        self.start_file(id, path);
        id
    }

    fn next_file(&mut self) -> FileId {
        let index = self.files.next_index;
        self.files.next_index += 1;
        FileId {
            owner: self.files.owner,
            index,
        }
    }

    pub(super) fn reserve_file(&mut self, path: &DataPath) -> FileId {
        let id = self.next_file();
        self.files.slots.insert(
            id.index,
            FileSlot::Loading {
                model_source: is_model_source(path),
                #[cfg(target_arch = "wasm32")]
                _request: None,
            },
        );
        id
    }

    pub(super) fn start_file(&mut self, id: FileId, path: DataPath) {
        let files = &mut self.files;
        let index = id.index;
        let model_source = is_model_source(&path);
        let slot = match path.embedded_bytes() {
            Some(bytes) => FileSlot::Ready {
                bytes: Arc::clone(bytes),
                model_source,
            },
            None => {
                let submitted = files.submit(index, &path);
                if let Err(error) = &submitted {
                    let _ = files.send.send(Completed {
                        index,
                        result: Err(path.error(error).to_string()),
                        #[cfg(target_arch = "wasm32")]
                        _source: None,
                    });
                }
                FileSlot::Loading {
                    model_source,
                    #[cfg(target_arch = "wasm32")]
                    _request: submitted.ok(),
                }
            }
        };
        files.slots.insert(index, slot);
    }

    /// Returns the published state, or `Failed` for an ID from another `Assets`.
    pub fn file(&self, id: FileId) -> FileState<'_> {
        if id.owner != self.files.owner || id.index >= self.files.next_index {
            return FileState::Failed("unknown file id");
        }
        match self.files.slots.get(&id.index) {
            Some(FileSlot::Loading { .. }) => FileState::Loading,
            Some(FileSlot::Ready { bytes, .. }) => FileState::Ready(bytes),
            Some(FileSlot::Failed(error)) => FileState::Failed(error),
            None => FileState::Released,
        }
    }

    /// Drops the stored bytes and marks the request as `Released`, even if its read is pending.
    pub fn release_file(&mut self, id: FileId) {
        if id.owner == self.files.owner
            && let Some(FileSlot::Loading { .. }) = self.files.slots.remove(&id.index)
        {
            self.streams.forget_file(id);
        }
    }
}

impl Files {
    pub(super) fn model_sources(&self) -> impl Iterator<Item = &Arc<[u8]>> {
        self.slots.values().filter_map(|slot| match slot {
            FileSlot::Ready {
                bytes,
                model_source: true,
            } => Some(bytes),
            _ => None,
        })
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn in_flight_source_bytes(&self) -> usize {
        self.source_bytes.get()
    }

    /// Whether a requested file has yet to arrive.
    pub(super) fn is_loading(&self) -> bool {
        self.slots
            .values()
            .any(|slot| matches!(slot, FileSlot::Loading { .. }))
    }

    pub(super) fn poll(&mut self) {
        while let Ok(Completed { index, result, .. }) = self.receive.try_recv() {
            if let Some(slot @ FileSlot::Loading { .. }) = self.slots.get_mut(&index) {
                let model_source = matches!(
                    slot,
                    FileSlot::Loading {
                        model_source: true,
                        ..
                    }
                );
                *slot = match result {
                    Ok(bytes) => FileSlot::Ready {
                        bytes,
                        model_source,
                    },
                    Err(error) => FileSlot::Failed(error),
                };
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn submit(&mut self, index: usize, path: &DataPath) -> Result<(), Error> {
        if self.worker.is_none() {
            let (send, receive) = mpsc::channel::<(usize, DataPath)>();
            let output = self.send.clone();
            std::thread::Builder::new()
                .name("amper-files".into())
                .spawn(move || {
                    while let Ok((index, path)) = receive.recv() {
                        let result = read_file(&path, MAX_FILE_SIZE);
                        if output.send(Completed { index, result }).is_err() {
                            break;
                        }
                    }
                })?;
            self.worker = Some(send);
        }
        if let Some(worker) = &self.worker
            && worker.send((index, path.clone())).is_ok()
        {
            return Ok(());
        }
        self.worker = None;
        Err("file reader stopped".into())
    }

    #[cfg(target_arch = "wasm32")]
    fn submit(&mut self, index: usize, path: &DataPath) -> Result<super::web::PackRequest, Error> {
        let request = super::web::PackRequest::new()?;
        let signal = request.signal();
        let path = path.clone();
        let output = self.send.clone();
        let mut source = self.source_bytes.track(is_model_source(&path));
        wasm_bindgen_futures::spawn_local(
            amper_client_core::heap_scope!(async Assets, async move {
                let result = load_web(&path, &signal, &mut source)
                    .await
                    .map_err(|error| path.error(error).to_string());
                source.set(result.as_ref().map_or(0, |bytes| bytes.len()));
                let _ = output.send(Completed {
                    index,
                    result,
                    _source: Some(source),
                });
            }),
        );
        Ok(request)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_file(path: &DataPath, limit: u64) -> Result<Arc<[u8]>, String> {
    amper_client_core::heap_scope!(Assets);
    use std::io::Read;

    let file =
        std::fs::File::open(path.as_path()).map_err(|error| path.error(error).to_string())?;
    let size = file
        .metadata()
        .map_err(|error| path.error(error).to_string())?
        .len();
    if size > limit {
        return Err(path
            .error(format!("file exceeds the {limit} byte size limit"))
            .to_string());
    }
    // Read straight into the allocation the result keeps. Collecting into a `Vec` first and converting it
    // copies the whole file, because an `Arc<[u8]>` cannot take over a `Vec`'s buffer.
    let mut bytes: Arc<[u8]> = std::iter::repeat_n(0, size as usize).collect();
    let buffer = Arc::get_mut(&mut bytes).expect("unshared file buffer");
    // Read one byte past the limit so a file that grew after the metadata check still fails.
    let mut file = file.take(limit + 1);
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(path.error(error).to_string()),
        }
    }
    let mut grown = Vec::new();
    if filled == buffer.len() {
        file.read_to_end(&mut grown)
            .map_err(|error| path.error(error).to_string())?;
    }
    if (filled + grown.len()) as u64 > limit {
        return Err(path
            .error(format!("file exceeds the {limit} byte size limit"))
            .to_string());
    }
    if filled == buffer.len() && grown.is_empty() {
        return Ok(bytes);
    }
    // The file changed size while it was read: the one case that copies.
    Ok([&buffer[..filled], &grown].concat().into())
}

#[cfg(target_arch = "wasm32")]
async fn load_web(
    path: &DataPath,
    signal: &web_sys::AbortSignal,
    source: &mut super::web::SourceReservation,
) -> Result<Arc<[u8]>, Error> {
    use super::{download::Download, web::read_body_shared};

    let window = web_sys::window().ok_or("fetch requires a browser window")?;
    let url = path.as_path().to_str().ok_or("asset URL must be UTF-8")?;
    let opened = Download::new(&window, url)
        .cancelled_by(signal)
        .open(false)
        .await?
        .ok_or("missing asset response")?;
    if opened.response.body().is_none() {
        return Ok(Arc::from([]));
    }
    read_body_shared(opened, MAX_FILE_SIZE, source).await
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn file_limit_rejects_one_byte_over() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "amper-file-limit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::write(&path, [b'x'; 17]).unwrap();
        let data = DataPath::new(path.clone());
        let fits = read_file(&data, 17);
        let too_big = read_file(&data, 16);
        let _ = std::fs::remove_file(&path);
        assert_eq!(&fits.unwrap()[..], &[b'x'; 17][..]);
        assert!(too_big.is_err(), "17 bytes must not pass a 16-byte limit");
    }
}
