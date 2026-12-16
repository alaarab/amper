//! Versioned snapshots of game-owned worlds and component stores.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Error, ErrorKind},
};

#[cfg(not(target_arch = "wasm32"))]
mod disk;
#[cfg(not(target_arch = "wasm32"))]
pub use disk::*;
#[cfg(target_arch = "wasm32")]
pub mod web;

/// 256 MiB limit for both the uncompressed snapshot and encoded save.
pub const MAX_BYTES: usize = 256 * 1024 * 1024;
fn invalid(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidData, msg)
}

/// A stable name identifies a world, singleton or component column across Rust renames.
pub trait Saved: Serialize + DeserializeOwned {
    /// Stable nonempty storage key, unique among components in one snapshot.
    const NAME: &'static str;
    /// Current schema revision, defaulting to one. Increment it when adding a migration.
    const VERSION: u32 = 1;
    /// Upgrade one revision. Preserve unchanged fields and supply defaults for additions.
    fn migrate(_from: u32, _fields: &mut Value) -> io::Result<()> {
        Err(Error::new(
            ErrorKind::Unsupported,
            "missing component migration",
        ))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
/// Game-supplied details for a save selection screen.
pub struct Metadata {
    /// Human-readable slot caption.
    pub title: String,
    /// Save timestamp in whole seconds since the Unix epoch.
    pub unix_seconds: u64,
    /// PNG preview bytes supplied by the game, empty when omitted.
    pub thumbnail_png: Vec<u8>,
    /// Custom labels such as level or difficulty, keyed by the game.
    pub tags: BTreeMap<String, String>,
}
#[derive(Serialize, Deserialize)]
struct Component {
    version: u32,
    fields: Value,
}
#[derive(Serialize, Deserialize)]
/// Versioned collection of named game state captured at one simulation tick.
pub struct Snapshot {
    format: u32,
    /// Primary failure when a slot was restored from its previous generation.
    #[serde(skip)]
    pub recovered_from: Option<ErrorKind>,
    /// Simulation tick associated with all captured values.
    pub tick: u64,
    /// Save menu details stored alongside the captured components.
    pub metadata: Metadata,
    components: BTreeMap<String, Component>,
}
#[derive(Clone, Copy)]
/// Checksummed storage envelope chosen when encoding a snapshot.
pub enum Format {
    /// Pretty-printed JSON containing a digest of the compact snapshot and the snapshot itself.
    Json,
    /// Zlib-compressed JSON with an AMP1 header and SHA-256 digest of the compressed payload.
    Binary,
}

// JSON collapses NaN and infinities to null, even inside Option.
fn validate(v: &serde_value::Value, depth: u8) -> io::Result<()> {
    use serde_value::Value::*;
    if depth > 110 {
        return Err(invalid("component nesting too deep"));
    }
    match v {
        F32(x) if !x.is_finite() => return Err(invalid("non-finite float")),
        F64(x) if !x.is_finite() => return Err(invalid("non-finite float")),
        Seq(items) => {
            for item in items {
                validate(item, depth + 1)?
            }
        }
        Map(items) => {
            for (key, item) in items {
                validate(key, depth + 1)?;
                validate(item, depth + 1)?
            }
        }
        Option(Some(item)) | Newtype(item) => validate(item, depth + 1)?,
        _ => (),
    }
    Ok(())
}

impl Snapshot {
    /// Starts an empty snapshot at the given tick, ready for [`Self::capture`].
    pub fn new(tick: u64, metadata: Metadata) -> Self {
        Self {
            format: 1,
            recovered_from: None,
            tick,
            metadata,
            components: BTreeMap::new(),
        }
    }
    /// Adds one component after verifying that its representation round-trips without loss.
    ///
    /// # Errors
    /// Rejects empty or duplicate keys, nonfinite numbers, excessive nesting and serialization or
    /// round-trip failures.
    pub fn capture<T: Saved>(&mut self, value: &T) -> io::Result<()> {
        if T::NAME.is_empty() || self.components.contains_key(T::NAME) {
            return Err(invalid("empty or duplicate component name"));
        }
        let tree = serde_value::to_value(value).map_err(Error::other)?;
        validate(&tree, 0)?;
        let fields = serde_json::to_value(&tree)?;
        let restored = T::deserialize(&fields)?;
        if serde_value::to_value(&restored).map_err(Error::other)? != tree {
            return Err(invalid("lossy component representation"));
        }
        self.components.insert(
            T::NAME.into(),
            Component {
                version: T::VERSION,
                fields,
            },
        );
        Ok(())
    }
    /// Reads a component by its stable name, migrating older revisions one step at a time.
    ///
    /// # Errors
    /// Reports missing or newer components, migration failures and incompatible field data.
    pub fn restore<T: Saved>(&self) -> io::Result<T> {
        let item = self
            .components
            .get(T::NAME)
            .ok_or_else(|| Error::new(ErrorKind::NotFound, T::NAME))?;
        if item.version > T::VERSION {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "newer component version",
            ));
        }
        if item.version == T::VERSION {
            return Ok(T::deserialize(&item.fields)?);
        }
        let mut fields = item.fields.clone();
        for from in item.version..T::VERSION {
            T::migrate(from, &mut fields)?;
        }
        Ok(serde_json::from_value(fields)?)
    }
    /// Never discard an unknown store or downgrade it during an autosave.
    /// Use a fresh slot for an intentionally reduced snapshot.
    fn check_replacement(&self, previous: &Self) -> io::Result<()> {
        for (key, old) in &previous.components {
            if self
                .components
                .get(key)
                .is_none_or(|next| next.version < old.version)
            {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!(
                        "cannot replace {key} revision {} with an older or missing component",
                        old.version
                    ),
                ));
            }
        }
        Ok(())
    }
    /// Serializes this snapshot in the chosen envelope with a SHA-256 checksum.
    ///
    /// # Errors
    /// Fails on serialization errors or if either representation exceeds [`MAX_BYTES`].
    pub fn encode(&self, format: Format) -> io::Result<Vec<u8>> {
        let raw = serde_json::to_vec(self)?;
        if raw.len() > MAX_BYTES {
            return Err(invalid("snapshot too large"));
        }

        let bytes = match format {
            Format::Json => serde_json::to_vec_pretty(&(Sha256::digest(&raw).as_slice(), self))?,
            Format::Binary => {
                let mut out = b"AMP1".to_vec();
                let payload = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 1);
                out.extend_from_slice(&Sha256::digest(&payload));
                out.extend(payload);
                out
            }
        };
        if bytes.len() > MAX_BYTES {
            return Err(invalid("encoded snapshot too large"));
        }
        Ok(bytes)
    }
    /// Detects either envelope and verifies its checksum before exposing components.
    ///
    /// # Errors
    /// Rejects oversized, malformed, corrupt or unsupported saves.
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(invalid("save too large"));
        }
        if bytes.starts_with(b"AMP") && bytes.get(3).is_some_and(|version| *version > b'1') {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unknown binary save format",
            ));
        }
        let value: Self = if bytes.starts_with(b"AMP1") && bytes.len() > 36 {
            if Sha256::digest(&bytes[36..])[..] != bytes[4..36] {
                return Err(invalid("checksum mismatch"));
            }
            let raw =
                miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&bytes[36..], MAX_BYTES)
                    .map_err(|_| invalid("bad compressed save"))?;
            serde_json::from_slice(&raw)?
        } else {
            let (hash, snapshot): (Vec<u8>, Self) =
                serde_json::from_slice(bytes).map_err(|_| {
                    // Probe only the version if a newer layout removed required fields.
                    #[derive(Deserialize)]
                    struct Header {
                        format: u64,
                    }
                    if let Ok((_, header)) =
                        serde_json::from_slice::<(serde::de::IgnoredAny, Header)>(bytes)
                        && header.format > 1
                    {
                        return Error::new(ErrorKind::Unsupported, "newer JSON layout");
                    }
                    invalid("invalid save envelope")
                })?;
            // Future layouts may hash fields this reader cannot represent.
            if snapshot.format > 1 {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "unsupported JSON save format",
                ));
            }
            let digest = Sha256::digest(serde_json::to_vec(&snapshot)?);
            if hash != digest.as_slice() {
                return Err(invalid("checksum mismatch"));
            }
            snapshot
        };
        if value.format == 0 {
            return Err(invalid("invalid save format"));
        }
        if value.format > 1 {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "unsupported save format",
            ));
        }
        Ok(value)
    }
}

/// Checks that a slot name consists of 1 to 64 lowercase ASCII letters, digits, hyphens or
/// underscores.
///
/// # Errors
/// Reports invalid input for any other name.
pub fn check_slot(name: &str) -> io::Result<()> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid slot"));
    }
    Ok(())
}

/// Host storage for named slots containing encoded snapshot bytes.
pub trait CloudSave {
    /// Stores the bytes produced by [`Snapshot::encode`] under a slot name.
    ///
    /// # Errors
    /// Reports provider restrictions or write failures.
    fn upload(&self, slot: &str, data: &[u8]) -> io::Result<()>;
    /// Fetches the slot bytes for verification with [`Snapshot::decode`].
    ///
    /// # Errors
    /// Reports missing slots and provider read failures.
    fn download(&self, slot: &str) -> io::Result<Vec<u8>>;
}

#[derive(Default)]
/// Tracks the tick of the last successful save for interval scheduling.
pub struct Autosave {
    last: Option<u64>,
}
impl Autosave {
    /// Call after a successful save, using the tick captured by that save.
    pub fn saved(&mut self, tick: u64) {
        self.last = Some(tick)
    }
    /// A save is due after the nonzero interval in ticks or on rewind before the saved tick. The
    /// first interval starts at zero.
    pub fn due(&self, tick: u64, interval: std::num::NonZeroU64) -> bool {
        let last = self.last.unwrap_or_default();
        tick < last || tick.saturating_sub(last) >= interval.get()
    }
}
