use crate::{
    KEPT_SUFFIX, LOCAL_MANIFEST, MAX_FILE, MAX_FILES, MAX_MANIFEST, NEW_SUFFIX, OLD_SUFFIX,
    STAGING_DIR,
    swap::{AWAY_SUFFIX, JOURNAL, JOURNAL_TEMP, LOCAL_TEMP, LOCK, REFUSED, TRIED},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// One release: its version and every file in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// The build's name, e.g. its commit. Shown to players and compared with the running build.
    pub version: String,
    /// Certificate pins (hex SHA-256) the client should trust for this server, current first.
    /// The server fills these in when it answers, so a renewed certificate reaches clients
    /// before the old one is retired.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<String>,
    /// The servers players should see, by region ([crate::Region]). The server fills these
    /// in from its `regions.json`, so a client keeps its list current.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<crate::Region>,
    pub files: Vec<FileEntry>,
    /// Lowercase hex Ed25519 signature over the version and files ([Manifest::sign]). The
    /// server's pins and regions are not covered, so it can fill them in without the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// One file in a release: a safe relative path, its exact size and SHA-256. A client accepts
/// the file only when both match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the install directory, `/`-separated ([safe_path]).
    pub path: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the contents.
    pub sha256: String,
}

impl Manifest {
    /// Parses and checks a manifest: every path safe and distinct (ignoring case, as Windows
    /// does), every hash 64 lowercase hex digits, and sizes and counts within bounds.
    pub fn parse(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(invalid("manifest too large"));
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(io::Error::other)?;
        manifest.check()?;
        Ok(manifest)
    }

    /// Parses a manifest and checks its signature against the game's release keys (32-byte
    /// Ed25519 public keys, current first). A client should use this, not [Manifest::parse]:
    /// file hashes only prove a file matches the manifest, and the signature proves the
    /// manifest came from whoever holds the release key, not from whoever runs the server.
    pub fn parse_signed(bytes: &[u8], keys: &[[u8; 32]]) -> io::Result<Self> {
        let manifest = Self::parse(bytes)?;
        manifest.verify(keys)?;
        Ok(manifest)
    }

    /// Signs the version and file list with the release key's 32-byte Ed25519 seed. Keep the
    /// seed off the update server.
    pub fn sign(&mut self, seed: &[u8; 32]) {
        use ed25519_dalek::Signer as _;
        let key = ed25519_dalek::SigningKey::from_bytes(seed);
        self.signature = Some(hex(&key.sign(&self.signed_bytes()).to_bytes()));
    }

    /// The public key to build into the game for a release key's seed.
    pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
        ed25519_dalek::SigningKey::from_bytes(seed)
            .verifying_key()
            .to_bytes()
    }

    /// Checks the signature against any of `keys`.
    pub fn verify(&self, keys: &[[u8; 32]]) -> io::Result<()> {
        let signature = self
            .signature
            .as_deref()
            .and_then(unhex::<64>)
            .ok_or_else(|| invalid("manifest is not signed"))?;
        signed_by(keys, &self.signed_bytes(), &signature)
            .then_some(())
            .ok_or_else(|| invalid("manifest signature does not match a release key"))
    }

    fn signed_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(&("amper-update-manifest-v1", &self.version, &self.files))
            .expect("a manifest serialises")
    }

    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec_pretty(self).expect("a manifest serialises")
    }

    fn check(&self) -> io::Result<()> {
        let version_ok = (1..=64).contains(&self.version.len())
            && self.version.bytes().all(|b| b.is_ascii_graphic());
        if !version_ok {
            return Err(invalid("bad manifest version"));
        }
        if self.files.len() > MAX_FILES || self.pins.len() > 4 {
            return Err(invalid("too many manifest entries"));
        }
        if !self.pins.iter().all(|pin| is_sha256(pin)) {
            return Err(invalid("bad pin in manifest"));
        }
        crate::check_regions(&self.regions).map_err(invalid)?;
        let mut seen = BTreeSet::new();
        for file in &self.files {
            if safe_path(&file.path).is_none() || reserved(&file.path) {
                return Err(invalid(format!("unsafe path in manifest: {:?}", file.path)));
            }
            if !is_sha256(&file.sha256) || file.size > MAX_FILE {
                return Err(invalid(format!("bad entry in manifest: {}", file.path)));
            }
            if !seen.insert(file.path.to_ascii_lowercase()) {
                return Err(invalid(format!(
                    "duplicate path in manifest: {}",
                    file.path
                )));
            }
        }
        Ok(())
    }

    /// The manifest of every regular file under `root`, sorted by path. Files the updater keeps
    /// for itself (its manifest, staging and renamed-aside copies) are left out, and so is any
    /// path `skip` returns true for.
    pub fn scan(root: &Path, version: &str, skip: impl Fn(&str) -> bool) -> io::Result<Self> {
        let mut files = Vec::new();
        let mut pending = vec![(root.to_owned(), String::new())];
        while let Some((dir, prefix)) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name
                    .to_str()
                    .ok_or_else(|| invalid(format!("non-UTF-8 file name in {}", dir.display())))?;
                let path = format!("{prefix}{name}");
                let kind = entry.file_type()?;
                if skip(&path) || reserved(&path) {
                    continue;
                }
                if kind.is_dir() {
                    pending.push((entry.path(), format!("{path}/")));
                } else if kind.is_file() {
                    if safe_path(&path).is_none() {
                        return Err(invalid(format!("unsafe file name: {path}")));
                    }
                    // Not the size in the directory: Windows leaves an old one there while a
                    // program has the file open.
                    let (sha256, size) = hash_and_size(&entry.path())?;
                    files.push(FileEntry { size, sha256, path });
                }
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let manifest = Self {
            version: version.to_owned(),
            pins: Vec::new(),
            regions: Vec::new(),
            files,
            signature: None,
        };
        manifest.check()?;
        Ok(manifest)
    }

    pub fn get(&self, path: &str) -> Option<&FileEntry> {
        self.files.iter().find(|f| f.path == path)
    }
}

/// Whether one of `keys` made this signature over `bytes`.
pub(crate) fn signed_by(keys: &[[u8; 32]], bytes: &[u8], signature: &[u8; 64]) -> bool {
    let signature = ed25519_dalek::Signature::from_bytes(signature);
    keys.iter()
        .filter_map(|key| ed25519_dalek::VerifyingKey::from_bytes(key).ok())
        .any(|key| key.verify_strict(bytes, &signature).is_ok())
}

/// The updater's own files, which a release never lists.
pub(crate) fn reserved(path: &str) -> bool {
    // Windows takes other capitals for the same name.
    let path = &path.to_ascii_lowercase();
    [
        LOCAL_MANIFEST,
        LOCAL_TEMP,
        JOURNAL,
        JOURNAL_TEMP,
        TRIED,
        REFUSED,
        LOCK,
        STAGING_DIR,
    ]
    .contains(&path.as_str())
        || path.starts_with(&format!("{STAGING_DIR}/"))
        || path.ends_with(OLD_SUFFIX)
        || path.ends_with(NEW_SUFFIX)
        || path.ends_with(AWAY_SUFFIX)
        // Directories too: what is in one is the player's.
        || path.split('/').any(|part| part.ends_with(KEPT_SUFFIX))
}

/// The relative path a manifest entry names, or `None` when it could leave the install
/// directory or would mean something else on Windows: empty, absolute, `.` or `..`
/// components, backslashes, drive letters or other reserved characters, trailing dots or
/// spaces, and device names such as `CON`.
pub fn safe_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.len() > 240 {
        return None;
    }
    let mut out = PathBuf::new();
    for part in path.split('/') {
        let bad_char =
            |c: char| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.chars().any(bad_char)
            || part.ends_with(['.', ' '])
            || part.starts_with(' ')
        {
            return None;
        }
        let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.as_bytes()[3].is_ascii_digit());
        if device {
            return None;
        }
        out.push(part);
    }
    Some(out)
}

pub(crate) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// Lowercase hex SHA-256 of a file's contents.
pub fn hash_file(path: &Path) -> io::Result<String> {
    Ok(hash_and_size(path)?.0)
}

fn hash_and_size(path: &Path) -> io::Result<(String, u64)> {
    let mut size = 0;
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 16];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok((hex(&hasher.finalize()), size));
        }
        size += count as u64;
        hasher.update(&buffer[..count]);
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(crate) fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}
