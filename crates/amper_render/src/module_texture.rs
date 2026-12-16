//! Textures a material module owns, and when the setup lets go of their decoded pixels.
//!
//! A [`ModuleTexture`] with a [`TextureSource`] is held in RAM only until a renderer uploads it.
//! The setup then keeps the GPU texture, which every later renderer on the same device binds
//! again, and calls the source only for a renderer on another device. Without a source the
//! pixels stay for the life of the registration, and [`RenderSetup::retained_textures`]
//! lists them.
//!
//! [`RenderSetup::retained_textures`]: crate::RenderSetup::retained_textures

use std::{
    fmt,
    sync::{Arc, Mutex, PoisonError},
};

use amper_assets::{Texture, TextureUsage};
use amper_client_core::{DataPath, Error};

/// Decodes a module texture again after the setup released its pixels.
///
/// It runs only when a renderer is built on a device other than the one that uploaded the
/// texture, as a host does when it replaces a lost device, and inside that renderer's
/// constructor, so it must be synchronous. Anything that yields the same texture will do: a
/// file read, bytes the game kept, or a texture the game builds. The window shell, native and
/// browser, ends the session on a lost device today, so there a source does not run.
#[derive(Clone)]
pub struct TextureSource {
    decode: Arc<dyn Fn() -> Result<Texture, Error> + Send + Sync>,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    path: Option<std::path::PathBuf>,
}

impl TextureSource {
    /// Stores a synchronous decoder without calling it. A later device rebuild can propagate
    /// decoder errors.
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
    /// Decoded image supplied for the initial GPU upload.
    pub texture: Texture,
    /// Where the pixels come from again. With a source, the setup drops `texture`'s pixels
    /// once a renderer has uploaded them. Without one it keeps them for every renderer it
    /// builds, as [`RenderSetup::retained_textures`](crate::RenderSetup::retained_textures)
    /// reports. A static model drops its textures after upload either way and comes back
    /// through [`RenderSetup::set_static_model_reload`](crate::RenderSetup::set_static_model_reload),
    /// so it does not call the source.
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
    /// `None` once the pixels were released; an upload then always exists.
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
        Self {
            name: texture.texture.name.clone(),
            source: texture.source,
            state: Mutex::new(State {
                pixels: Some(texture.texture),
                upload: None,
            }),
        }
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub(crate) fn file_source(&self) -> Option<(&std::path::Path, &TextureSource)> {
        let source = self.source.as_ref()?;
        Some((source.path.as_deref()?, source))
    }

    /// The upload `current` accepts (one made on the renderer's device), or a new one from the
    /// pixels held or, once they were released, from the source. Pixels with a source are
    /// dropped as soon as they are uploaded.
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
                    .expect("only a texture with a source releases its pixels");
                let decoded = source.decode().map_err(|error| {
                    format!(
                        "module texture {}: its pixels were released after upload and its \
                         source failed: {error}",
                        self.name
                    )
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
