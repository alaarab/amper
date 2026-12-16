# Amper assets

## Fetching audio after the first frame

After the first frame, request each media file in the bank once and keep its path and ID. Call this
from `Game::present` with the `PresentCx`, which is the point where a game reaches the runtime's
`Assets`. Use the same paths the audio reader receives, with each media path joined to the bank
document's parent. The example assumes the bank JSON is already available as a `DataPath` named
`bank`. On the web, serve the media at URLs relative to the page, as with models.

```rust
use amper_client_core::DataPath;
use std::path::Path;

let parent = bank.as_path().parent().unwrap_or_else(|| Path::new(""));
let requests: Vec<_> = ["audio/arena.ogg", "audio/impact.ogg"]
    .into_iter()
    .map(|media| {
        let path = DataPath::new(parent.join(media));
        let id = cx.assets.request_file(path.clone());
        (path.as_path().to_owned(), id)
    })
    .collect();
```

In a later `Game::present`, first check that every request is `Ready` without copying anything, using the IDs saved from the first call. The client polls assets at the frame boundary. Once they are all ready, `try_load_bank` passes the fetched bytes to `Audio::load_bank_with` with a reader that clones each file by its path, then releases each request after the call returns.

```rust
use amper_assets::{Assets, FileId, FileState};
use amper_audio::Audio;
use amper_client_core::{DataPath, Error};
use std::{path::PathBuf, sync::Arc};

// Call on later updates until this returns Ok(true) or Err.
fn try_load_bank(
    assets: &mut Assets,
    audio: &mut Audio,
    bank: &DataPath,
    requests: &[(PathBuf, FileId)],
) -> Result<bool, Error> {
    for (_, id) in requests {
        match assets.file(*id) {
            FileState::Loading => return Ok(false),
            FileState::Ready(_) => {}
            FileState::Failed(error) => return Err(error.to_owned().into()),
            FileState::Released => return Err(bank.error("media request was released")),
        }
    }

    let result = audio.load_bank_with(bank, |path| {
        let (_, id) = requests
            .iter()
            .find(|(requested, _)| requested.as_path() == path)
            .ok_or_else(|| DataPath::new(path).error("media was not requested"))?;
        match assets.file(*id) {
            FileState::Ready(bytes) => Ok(Arc::clone(bytes)),
            _ => Err(DataPath::new(path).error("media is no longer ready")),
        }
    });
    for (_, id) in requests {
        assets.release_file(*id);
    }
    result.map(|()| true)
}
```

Call it in each later `Game::present`, with the request IDs saved from the first call, until it returns `Ok(true)` or an error:

```rust
if let Err(error) = try_load_bank(cx.assets, cx.audio, &bank, &requests) {
    eprintln!("audio bank: {error}");
}
```

If a fetch fails and the game abandons the bank, release its remaining requests as well.
