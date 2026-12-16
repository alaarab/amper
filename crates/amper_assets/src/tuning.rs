use std::path::{Path, PathBuf};

use amper_client_core::Error;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

/// A JSON table. Use [Self::load_with] to check rules across fields.
/// Call reload only from Game::reload_data, before simulation begins.
pub struct Tuning<T> {
    path: PathBuf,
    value: T,
    hash: [u8; 32],
    revision: u64,
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    validate: fn(&T) -> Result<(), String>,
}

impl<T: DeserializeOwned> Tuning<T> {
    /// Read the initial table relative to the working directory.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load(path: impl AsRef<Path>) -> Result<Self, Error> {
        Self::load_with(path, |_| Ok(()))
    }

    /// Validate the entire decoded table at startup and on every reload.
    /// Return the violated rule as a message. The loader adds the file path.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_with(
        path: impl AsRef<Path>,
        validate: fn(&T) -> Result<(), String>,
    ) -> Result<Self, Error> {
        let path = std::path::absolute(path)?;
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(path, &bytes, validate)
    }

    /// Fetch the exported table relative to the document before starting the game.
    #[cfg(target_arch = "wasm32")]
    pub async fn load(url: &str) -> Result<Self, Error> {
        Self::load_with(url, |_| Ok(())).await
    }

    /// Fetch and validate the entire decoded table before starting the game.
    /// Return the violated rule as a message. The loader adds the URL.
    #[cfg(target_arch = "wasm32")]
    pub async fn load_with(
        url: &str,
        validate: fn(&T) -> Result<(), String>,
    ) -> Result<Self, Error> {
        let bytes = crate::loader::web::terrain_bytes(url, 16 * 1024 * 1024)
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        Self::parse(url.into(), &bytes, validate)
    }

    fn parse(
        path: PathBuf,
        bytes: &[u8],
        validate: fn(&T) -> Result<(), String>,
    ) -> Result<Self, Error> {
        let mut json = serde_json::Deserializer::from_slice(bytes);
        let value = serde_path_to_error::deserialize(&mut json)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        json.end().map_err(|e| format!("{}: {e}", path.display()))?;
        validate(&value).map_err(|rule| format!("{}: {rule}", path.display()))?;
        Ok(Self {
            #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
            validate,
            path,
            value,
            hash: Sha256::digest(bytes).into(),
            revision: 0,
        })
    }

    /// Borrow the last successfully decoded value.
    pub fn get(&self) -> &T {
        &self.value
    }

    /// SHA-256 of the exact file bytes, independent of the local path.
    pub fn content_hash(&self) -> [u8; 32] {
        self.hash
    }

    /// Number of successful content changes since load.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Subscribe after calling Assets::watch_assets on a containing directory.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn watch(&self, assets: &mut crate::Assets) -> Result<(), Error> {
        assets.watch_data(&self.path)
    }

    /// Apply a matching Game::reload_data notification. Return errors to the
    /// shell for logging. Duplicate writes and unrelated files are ignored.
    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    pub fn reload(&mut self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        if self.path == path && self.hash != <[u8; 32]>::from(Sha256::digest(bytes)) {
            let mut next = Self::parse(self.path.clone(), bytes, self.validate)?;
            next.revision = self.revision.wrapping_add(1);
            *self = next;
        }
        Ok(())
    }

    /// Absolute native path or browser URL used at startup.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(serde::Deserialize)]
    struct Stats {
        damage: std::num::NonZeroU32,
    }

    #[test]
    fn portable_hash() {
        let table =
            Tuning::<Stats>::parse("units.json".into(), br#"{"damage":7}"#, |_| Ok(())).unwrap();
        assert_eq!(table.get().damage.get(), 7);
        assert_eq!(
            table.content_hash().map(|b| format!("{b:02x}")).concat(),
            "62f20b75d2a7a8288d39fdec2c935dc4cb9904d6de5cd6a20b75c351484c8c7b"
        );
    }

    #[cfg(all(debug_assertions, feature = "dev", not(target_arch = "wasm32")))]
    #[test]
    fn frame_boundary() {
        let path = std::env::temp_dir().join(format!("units-{}.json", std::process::id()));
        std::fs::write(&path, br#"{"damage":7}"#).unwrap();
        let mut table = Tuning::<Stats>::load(&path).unwrap();
        let old = table.content_hash();
        let bytes = br#"{"damage":9}"#;
        std::fs::write(&path, bytes).unwrap();
        std::fs::remove_file(&path).unwrap();
        for bad in ["{\n\"damage\":0}", "{\n\"damage\":false}"] {
            let error = table.reload(&path, bad.as_bytes()).unwrap_err().to_string();
            for part in [path.to_str().unwrap(), "damage", "line 2"] {
                assert!(error.contains(part), "{error}");
            }
        }
        assert!(table.reload(&path, br#"{"damage":1} true"#).is_err());
        table.reload(Path::new("other.json"), bytes).unwrap();
        assert_eq!(table.get().damage.get(), 7);
        assert_eq!(table.content_hash(), old);
        assert_eq!(table.revision(), 0);
        table.reload(&path, bytes).unwrap();
        table.reload(&path, bytes).unwrap();
        assert_eq!(table.get().damage.get(), 9);
        assert_ne!(table.content_hash(), old);
        assert_eq!(table.revision(), 1);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn validate_cast_time() {
        #[derive(serde::Deserialize)]
        struct Timing {
            cast: u32,
            cooldown: u32,
        }

        fn validate(t: &Timing) -> Result<(), String> {
            if t.cooldown < t.cast {
                return Err("cooldown must be at least cast".into());
            }
            Ok(())
        }

        let path = std::env::temp_dir().join(format!("timing-{}.json", std::process::id()));
        let bad = br#"{"cast":5,"cooldown":4}"#;
        std::fs::write(&path, bad).unwrap();
        let result = Tuning::load_with(&path, validate);
        std::fs::remove_file(&path).unwrap();
        let expected = format!("{}: cooldown must be at least cast", path.display());
        assert_eq!(result.err().unwrap().to_string(), expected);

        #[cfg(all(debug_assertions, feature = "dev"))]
        {
            std::fs::write(&path, br#"{"cast":5,"cooldown":5}"#).unwrap();
            let mut table = Tuning::load_with(&path, validate).unwrap();
            std::fs::remove_file(&path).unwrap();
            table.reload(&path, br#"{"cast":5,"cooldown":6}"#).unwrap();
            let hash = table.content_hash();
            assert_eq!(table.reload(&path, bad).unwrap_err().to_string(), expected);
            assert_eq!(table.get().cooldown, 6);
            assert_eq!(table.content_hash(), hash);
            assert_eq!(table.revision(), 1);
        }
    }
}
