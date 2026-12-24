//! Textures a material module owns, and when the setup lets go of their decoded pixels.
//!
//! A [`ModuleTexture`] with a [`TextureSource`] is held in RAM only until a renderer uploads it,
//! and one built by [`ModuleTexture::from_source`] only while it uploads. The setup then keeps
//! the GPU texture, which every later renderer on the same device binds again, and calls the
//! source again only for a renderer on another device. Without a source the pixels stay for the
//! life of the registration, and [`RenderSetup::retained_textures`] lists them.
//!
//! [`RenderSetup::retained_textures`]: crate::RenderSetup::retained_textures

use std::{
    fmt,
    sync::{Arc, Mutex, PoisonError},
};

use amper_assets::{Texture, TextureFormat, TextureUsage};
use amper_client_core::{DataPath, Error};

/// Decodes a module texture whose pixels the setup does not hold.
///
/// It runs right before the texture uploads to a device: the first one for
/// [`ModuleTexture::from_source`], and any later one, as when a host replaces a lost device.
/// That is inside [`RenderSetup::upload_ahead`](crate::RenderSetup::upload_ahead) or the
/// renderer's constructor, so it must be synchronous. Anything that yields the same texture will
/// do: a file read, bytes the game kept, or a texture the game builds. The window shell, native
/// and browser, ends the session on a lost device today, so there it runs at most for the first
/// upload.
#[derive(Clone)]
pub struct TextureSource {
    decode: Arc<dyn Fn() -> Result<Texture, Error> + Send + Sync>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    path: Option<std::path::PathBuf>,
}

impl TextureSource {
    /// Stores a synchronous decoder without calling it. The upload that calls it propagates
    /// its errors.
    pub fn new(decode: impl Fn() -> Result<Texture, Error> + Send + Sync + 'static) -> Self {
        Self {
            decode: Arc::new(decode),
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            path: None,
        }
    }

    /// Reads `path` as a PNG or KTX2 image of `usage` and builds the missing levels of an
    /// uncompressed one: [`Texture::from_bytes`], then [`Texture::generate_mips`], named by
    /// the path. A [`DataPath::from_bytes`] path decodes the bytes it carries, which is how a
    /// browser build would have to give one: there is no synchronous read from a URL.
    pub fn file(path: DataPath, usage: TextureUsage) -> Self {
        #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
        let file = if path.embedded_bytes().is_none() {
            std::path::absolute(path.as_path()).ok()
        } else {
            None
        };
        Self {
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            path: file,
            decode: Arc::new(move || {
                let bytes = path.read()?;
                let mut texture =
                    Texture::from_bytes(path.as_path().display().to_string(), usage, &bytes)
                        .map_err(|error| path.error(error))?;
                texture.generate_mips();
                Ok(texture)
            }),
        }
    }

    pub(crate) fn decode(&self) -> Result<Texture, Error> {
        (self.decode)()
    }
}

impl fmt::Debug for TextureSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TextureSource")
    }
}

/// A texture a [`MaterialModule`](crate::MaterialModule) owns, bound at group 1 from
/// binding 6 in order.
#[derive(Clone, Debug)]
pub struct ModuleTexture {
    /// Decoded image supplied for the initial GPU upload. Without mips, as
    /// [`from_source`](Self::from_source) leaves it, that upload reads `source` instead.
    pub texture: Texture,
    /// Where the pixels come from again. With a source, the setup drops `texture`'s pixels
    /// once a renderer has uploaded them. Without one it keeps them for every renderer it
    /// builds, as [`RenderSetup::retained_textures`](crate::RenderSetup::retained_textures)
    /// reports. A static model drops its textures after upload either way and comes back
    /// through [`RenderSetup::set_static_model_reload`](crate::RenderSetup::set_static_model_reload),
    /// so it calls the source only when `texture` has no pixels.
    pub source: Option<TextureSource>,
}

impl ModuleTexture {
    /// Pairs initial pixels with a decoder so setup can release them after upload.
    pub fn with_source(texture: Texture, source: TextureSource) -> Self {
        Self {
            texture,
            source: Some(source),
        }
    }

    /// A texture `source` decodes when it uploads. Textures upload one after the other and drop
    /// their pixels right after, so any number of them needs the memory of the largest. `name`
    /// appears in errors; size, format and usage are those of the texture the source returns.
    ///
    /// A source that fails, or returns a texture without pixels, fails that upload with an error.
    /// The next attempt asks it again.
    pub fn from_source(name: impl Into<String>, source: TextureSource) -> Self {
        Self::with_source(
            Texture {
                name: name.into(),
                usage: TextureUsage::Data,
                format: TextureFormat::Rgba8,
                mips: Vec::new(),
            },
            source,
        )
    }

    /// Whether the first upload has to ask the source for the pixels.
    pub(crate) fn unread(&self) -> bool {
        self.source.is_some() && self.texture.mips.is_empty()
    }
}

impl From<Texture> for ModuleTexture {
    /// Pixels with no source: the setup keeps them.
    fn from(texture: Texture) -> Self {
        Self {
            texture,
            source: None,
        }
    }
}

/// Decoded pixels a [`RenderSetup`](crate::RenderSetup) holds, one entry per texture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedTexture {
    /// The texture's name: its file path, for a texture read from one.
    pub name: String,
    /// The pixels and the texture's own heap.
    pub bytes: usize,
    /// Whether pixels can be released after upload or must remain available for rebuilds.
    pub hold: TextureHold,
}

/// How long the setup holds a texture's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureHold {
    /// Until the first renderer uploads it: a module texture with a source, or a static
    /// model's texture.
    UntilUpload,
    /// For every renderer the setup builds: a module texture without a source, or a shared
    /// texture (an `Arc` the game may hold as well).
    ForRebuilds,
}

/// One module texture in the setup: its pixels while they are held, and the GPU texture the
/// last renderer uploaded. `U` is that upload; tests use a stand-in.
pub(crate) struct OwnedTexture<U> {
    name: String,
    source: Option<TextureSource>,
    state: Mutex<State<U>>,
}

struct State<U> {
    /// `None` once the pixels were released, or when the source has yet to be read.
    pixels: Option<Texture>,
    upload: Option<U>,
}

impl<U: Clone> OwnedTexture<U> {
    pub(crate) fn uploaded(&self) -> Option<U> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .upload
            .clone()
    }

    /// Takes ownership of the decoded texture and any source for rebuilding it.
    pub fn new(texture: ModuleTexture) -> Self {
        let unread = texture.unread();
        Self {
            name: texture.texture.name.clone(),
            source: texture.source,
            state: Mutex::new(State {
                pixels: (!unread).then_some(texture.texture),
                upload: None,
            }),
        }
    }

    /// Whether the first upload is still to come and has to ask the source for the pixels.
    pub(crate) fn unread(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.pixels.is_none() && state.upload.is_none()
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn file_source(&self) -> Option<(&std::path::Path, &TextureSource)> {
        let source = self.source.as_ref()?;
        Some((source.path.as_deref()?, source))
    }

    /// The upload `current` accepts (one made on the renderer's device), or a new one from the
    /// pixels held or, when there are none, from the source. Pixels with a source are dropped as
    /// soon as they are uploaded.
    pub fn upload(
        &self,
        current: impl Fn(&U) -> bool,
        upload: impl FnOnce(&Texture) -> Result<U, Error>,
    ) -> Result<U, Error> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(made) = state.upload.as_ref().filter(|made| current(made)) {
            return Ok(made.clone());
        }
        let made = match &state.pixels {
            Some(pixels) => upload(pixels)?,
            None => {
                let source = self
                    .source
                    .as_ref()
                    .expect("only a texture with a source goes without pixels");
                let decoded = source.decode().map_err(|error| {
                    format!("module texture {}: its source failed: {error}", self.name)
                })?;
                upload(&decoded)?
            }
        };
        state.upload = Some(made.clone());
        if self.source.is_some() {
            state.pixels = None;
        }
        Ok(made)
    }

    /// The pixels this texture holds now, if any.
    pub fn retained(&self) -> Option<RetainedTexture> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let pixels = state.pixels.as_ref()?;
        Some(RetainedTexture {
            name: self.name.clone(),
            bytes: size_of::<Texture>() + pixels.heap_bytes(),
            hold: if self.source.is_some() {
                TextureHold::UntilUpload
            } else {
                TextureHold::ForRebuilds
            },
        })
    }

    /// Heap bytes reserved for the name plus any retained texture data.
    pub fn cpu_bytes(&self) -> usize {
        self.name.capacity() + self.retained().map_or(0, |retained| retained.bytes)
    }
}

/// Uploads the `textures` that have no upload `current` accepts, one after the other, and starts
/// none once `time_left` is false. True when all of them are uploaded.
pub(crate) fn upload_while<'a, U: Clone + 'a>(
    textures: impl IntoIterator<Item = &'a OwnedTexture<U>>,
    time_left: impl Fn() -> bool,
    current: impl Fn(&U) -> bool,
    upload: impl Fn(&Texture) -> Result<U, Error>,
) -> Result<bool, Error> {
    for texture in textures {
        if texture.uploaded().is_some_and(|made| current(&made)) {
            continue;
        }
        if !time_left() {
            return Ok(false);
        }
        texture.upload(&current, &upload)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn pixels(name: &str) -> Texture {
        Texture {
            name: name.into(),
            usage: TextureUsage::Data,
            format: amper_assets::TextureFormat::Rgba8,
            mips: vec![amper_assets::Mip {
                width: 2,
                height: 2,
                bytes: vec![7; 16],
            }],
        }
    }

    /// A stand-in upload: the device it was made on, and which upload it was.
    type Upload = (u32, usize);

    /// Uploads to `device`, counting uploads in `count` and checking the bytes it is given.
    fn on(device: u32, count: &AtomicUsize) -> impl FnOnce(&Texture) -> Result<Upload, Error> {
        move |texture| {
            assert_eq!(texture.mips[0].bytes, vec![7; 16], "the source's pixels");
            Ok((device, count.fetch_add(1, Ordering::Relaxed)))
        }
    }

    fn device(device: u32) -> impl Fn(&Upload) -> bool {
        move |upload| upload.0 == device
    }

    fn counted_source(calls: &Arc<AtomicUsize>, fail: bool) -> TextureSource {
        let calls = Arc::clone(calls);
        TextureSource::new(move || {
            calls.fetch_add(1, Ordering::Relaxed);
            if fail {
                Err("the file is gone".into())
            } else {
                Ok(pixels("mask"))
            }
        })
    }

    #[test]
    fn a_texture_with_a_source_lets_go_of_its_pixels_after_the_first_upload() -> Result<(), Error> {
        let calls = Arc::new(AtomicUsize::new(0));
        let uploads = AtomicUsize::new(0);
        let texture = OwnedTexture::new(ModuleTexture::with_source(
            pixels("mask"),
            counted_source(&calls, false),
        ));
        let held = texture.retained().expect("held until uploaded");
        assert_eq!(held.hold, TextureHold::UntilUpload);
        assert_eq!(held.name, "mask");
        assert!(held.bytes >= 16);

        let first = texture.upload(device(1), on(1, &uploads))?;
        assert_eq!(texture.retained(), None, "the upload released the pixels");
        assert_eq!(texture.cpu_bytes(), "mask".len());

        // A rebuild on the same device binds the same upload and decodes nothing.
        assert_eq!(texture.upload(device(1), on(1, &uploads))?, first);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(uploads.load(Ordering::Relaxed), 1);

        // Another device: the source decodes the pixels for one upload, which are dropped again.
        let second = texture.upload(device(2), on(2, &uploads))?;
        assert_ne!(second, first);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(texture.retained(), None);
        assert_eq!(texture.upload(device(2), on(2, &uploads))?, second);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn a_texture_without_a_source_keeps_its_pixels_for_every_device() -> Result<(), Error> {
        let uploads = AtomicUsize::new(0);
        let texture = OwnedTexture::new(ModuleTexture::from(pixels("raw")));
        let first = texture.upload(device(1), on(1, &uploads))?;
        let kept = texture.retained().expect("kept after upload");
        assert_eq!(kept.hold, TextureHold::ForRebuilds);
        assert_eq!(texture.upload(device(1), on(1, &uploads))?, first);
        assert_ne!(texture.upload(device(2), on(2, &uploads))?, first);
        assert_eq!(texture.retained(), Some(kept));
        assert_eq!(uploads.load(Ordering::Relaxed), 2);
        Ok(())
    }

    #[test]
    fn a_failed_source_names_the_texture_and_can_be_tried_again() -> Result<(), Error> {
        let calls = Arc::new(AtomicUsize::new(0));
        let uploads = AtomicUsize::new(0);
        let texture = OwnedTexture::new(ModuleTexture::with_source(
            pixels("structure mask"),
            counted_source(&calls, true),
        ));
        texture.upload(device(1), on(1, &uploads))?;
        let error = texture
            .upload(device(2), on(2, &uploads))
            .expect_err("the source failed");
        assert!(
            error.to_string().contains("structure mask") && error.to_string().contains("gone"),
            "{error}"
        );
        assert_eq!(uploads.load(Ordering::Relaxed), 1, "nothing was uploaded");
        // The first device's upload still serves its renderers.
        assert_eq!(texture.upload(device(1), on(1, &uploads))?, (1, 0));
        let _ = texture.upload(device(2), on(2, &uploads));
        assert_eq!(calls.load(Ordering::Relaxed), 2, "a later build asks again");
        Ok(())
    }

    /// Textures `a`, `b` and `c`, known by name and source alone. The sources write to `log`.
    fn unread(log: &Arc<Mutex<Vec<String>>>) -> Vec<OwnedTexture<Upload>> {
        ["a", "b", "c"]
            .map(|name| {
                let log = Arc::clone(log);
                let source = TextureSource::new(move || {
                    log.lock().unwrap().push(format!("read {name}"));
                    Ok(pixels(name))
                });
                OwnedTexture::new(ModuleTexture::from_source(name, source))
            })
            .into()
    }

    #[test]
    fn textures_known_by_source_are_read_one_at_a_time_as_they_upload() -> Result<(), Error> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let textures = unread(&log);
        let nothing_held = || {
            textures
                .iter()
                .all(|texture| texture.retained().is_none() && texture.cpu_bytes() == 1)
        };
        assert!(nothing_held());
        assert!(log.lock().unwrap().is_empty(), "registering reads nothing");

        let events = &log;
        let upload = |to: u32| {
            move |texture: &Texture| {
                assert_eq!(texture.mips[0].bytes, vec![7; 16]);
                events
                    .lock()
                    .unwrap()
                    .push(format!("upload {}", texture.name));
                Ok((to, 0))
            }
        };
        let all = [
            "read a", "upload a", "read b", "upload b", "read c", "upload c",
        ];
        assert!(upload_while(&textures, || true, device(1), upload(1))?);
        assert_eq!(*log.lock().unwrap(), all);
        assert!(nothing_held(), "each upload dropped its pixels");

        // The renderer's constructor binds those uploads. Another device reads every source again.
        for texture in &textures {
            assert_eq!(texture.upload(device(1), upload(1))?, (1, 0));
        }
        assert_eq!(*log.lock().unwrap(), all);
        log.lock().unwrap().clear();
        assert!(upload_while(&textures, || true, device(2), upload(2))?);
        assert_eq!(*log.lock().unwrap(), all);
        assert!(nothing_held());
        Ok(())
    }

    #[test]
    fn uploading_ahead_reads_no_source_once_the_time_is_up() -> Result<(), Error> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let textures = unread(&log);
        let reads = || log.lock().unwrap().len();
        // Time for one texture a call, however long that one takes.
        let slice = || {
            let before = reads();
            upload_while(&textures, || reads() == before, device(1), |_| Ok((1, 0)))
        };
        assert!(!upload_while(
            &textures,
            || false,
            device(1),
            |_| Ok((1, 0))
        )?);
        assert_eq!(reads(), 0);
        assert!(!slice()?);
        assert_eq!(reads(), 1);
        assert!(!slice()?);
        assert_eq!(reads(), 2);
        assert!(slice()?);
        assert_eq!(*log.lock().unwrap(), ["read a", "read b", "read c"]);
        assert!(
            upload_while(&textures, || false, device(1), |_| Ok((1, 0)))?,
            "finding them uploaded takes no time"
        );
        Ok(())
    }

    #[test]
    fn a_source_that_fails_the_first_upload_names_the_texture() {
        let calls = Arc::new(AtomicUsize::new(0));
        let uploads = AtomicUsize::new(0);
        let texture = OwnedTexture::new(ModuleTexture::from_source(
            "structure mask",
            counted_source(&calls, true),
        ));
        for attempt in 1..=2 {
            let error = texture
                .upload(device(1), on(1, &uploads))
                .expect_err("the source failed")
                .to_string();
            assert!(
                error.contains("structure mask") && error.contains("gone"),
                "{error}"
            );
            assert_eq!(calls.load(Ordering::Relaxed), attempt);
        }
        assert_eq!(uploads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_file_source_reads_and_decodes_the_bytes_a_path_carries() -> Result<(), Error> {
        // A 4×4 RGBA PNG whose every byte is 9.
        const PNG: [u8; 72] = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 4,
            8, 6, 0, 0, 0, 169, 241, 158, 126, 0, 0, 0, 15, 73, 68, 65, 84, 120, 218, 99, 224, 68,
            3, 12, 164, 11, 0, 0, 76, 196, 2, 65, 73, 195, 61, 116, 0, 0, 0, 0, 73, 69, 78, 68,
            174, 66, 96, 130,
        ];
        let source = TextureSource::file(
            DataPath::from_bytes("look/core-mask.png", &PNG[..], 0),
            TextureUsage::Data,
        );
        let texture = source.decode()?;
        assert_eq!(texture.name, "look/core-mask.png");
        assert_eq!(texture.mips.len(), 3, "4, 2 and 1 pixels across");
        assert_eq!(texture.mips[0].bytes, vec![9; 4 * 4 * 4]);
        let missing = TextureSource::file(DataPath::new("no/such/mask.png"), TextureUsage::Data);
        let error = missing.decode().expect_err("no file");
        assert!(error.to_string().contains("no/such/mask.png"), "{error}");
        Ok(())
    }
}
