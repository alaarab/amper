//! Build identity shared by native capture adapters and test fixtures.
#![allow(clippy::disallowed_methods, reason = "wall clock for receipts")]
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Provenance {
    pub executable: PathBuf,
    pub sha256: String,
    pub built_game_rev: Option<String>,
    pub game_rev: Option<String>,
    pub dirty: Option<bool>,
    pub engine_rev: Option<String>,
    pub asset_sha256: String,
    pub profile: Option<String>,
    pub unix_seconds: u64,
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

pub fn same_revision(a: &str, b: &str) -> bool {
    a == b
        || (a.len().min(b.len()) >= 7
            && a.bytes().chain(b.bytes()).all(|c| c.is_ascii_hexdigit())
            && (a.starts_with(b) || b.starts_with(a)))
}

/// Resolve bare commands through PATH before both inspection and launch.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    if path.components().count() > 1 {
        return path.canonicalize();
    }
    let search = env::var_os("PATH").unwrap_or_default();
    find_command(path, env::split_paths(&search))
}

fn find_command(path: &Path, dirs: impl Iterator<Item = PathBuf>) -> io::Result<PathBuf> {
    for dir in dirs {
        let candidate = dir.join(path);
        #[cfg(windows)]
        let candidate = if candidate.extension().is_none() {
            candidate.with_extension("exe")
        } else {
            candidate
        };
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if candidate.metadata()?.permissions().mode() & 0o111 == 0 {
                    continue;
                }
            }
            return candidate.canonicalize();
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("adapter {} not found on PATH", path.display()),
    ))
}

fn check_sources(exe: &Path, root: &Path) -> io::Result<()> {
    let modified = exe.metadata()?.modified()?;
    let mut files = Command::new("git")
        .current_dir(root)
        .args([
            "ls-files",
            "-co",
            "--exclude-standard",
            "-z",
            "*.rs",
            "Cargo.toml",
            "*/Cargo.toml",
            "Cargo.lock",
            "*.wgsl",
        ])
        .output()?;
    if !files.status.success() {
        return Err(io::Error::other("cannot check source timestamps"));
    }
    let deleted = Command::new("git")
        .current_dir(root)
        .args([
            "diff",
            "--cached",
            "--diff-filter=D",
            "--name-only",
            "-z",
            "--",
            "*.rs",
            "Cargo.toml",
            "*/Cargo.toml",
            "Cargo.lock",
            "*.wgsl",
        ])
        .output()?;
    if !deleted.status.success() {
        return Err(io::Error::other("cannot check deleted sources"));
    }
    files.stdout.extend(deleted.stdout);
    for name in files.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let path = root.join(String::from_utf8_lossy(name).as_ref());
        // A removal updates the containing directory, including for an
        // unstaged deletion where the index still lists the original file.
        let source = path.ancestors().find(|p| p.exists()).unwrap_or(root);
        if source.metadata()?.modified()? > modified {
            return Err(io::Error::other(format!(
                "stale capture executable {} is older than {}. Rebuild and restart capture",
                exe.display(),
                path.display()
            )));
        }
    }
    Ok(())
}

// Keep a delimited stamp in adapters so the parent can inspect them before launch.
#[used]
static STAMP: &str = concat!(
    "AMPER_BUILD_V1[",
    env!("STAMP"),
    "|",
    env!("CARGO_MANIFEST_DIR"),
    "]"
);
fn stamp(bytes: &[u8]) -> Option<&str> {
    let prefix = b"AMPER_BUILD_V1[";
    bytes.split(|&b| b == b']').find_map(|part| {
        let start = part.len().saturating_sub(4096);
        let tail = &part[start..];
        let pos = tail.windows(prefix.len()).rposition(|s| s == prefix)?;
        let value = std::str::from_utf8(&tail[pos + prefix.len()..]).ok()?;
        let mut fields = value.split('|');
        for rev in fields.by_ref().take(2) {
            if !matches!(rev.len(), 0 | 40 | 64) || !rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
        }
        (fields.count() == 2).then_some(value)
    })
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
impl Provenance {
    pub fn capture(
        exe: Option<&Path>,
        expected: Option<&str>,
        inputs: &impl Serialize,
    ) -> io::Result<Self> {
        let mut inputs = serde_json::to_value(inputs)?;
        if let Some(fields) = inputs.as_object_mut() {
            fields.remove("png");
            fields.remove("output");
        }
        Self::collect(exe, expected, &inputs, true)
    }
    pub fn adapter(path: &Path, inputs: &impl Serialize) -> io::Result<Self> {
        Self::collect(Some(path), None, inputs, false)
    }
    pub fn test(inputs: &impl Serialize) -> io::Result<Self> {
        Self::collect(None, None, inputs, false)
    }
    fn collect(
        exe: Option<&Path>,
        expected: Option<&str>,
        inputs: &impl Serialize,
        check: bool,
    ) -> io::Result<Self> {
        let executable = match exe {
            Some(path) => path.canonicalize()?,
            None => env::current_exe()?,
        };
        let file = if cfg!(target_os = "linux") && exe.is_none() {
            Path::new("/proc/self/exe")
        } else {
            &executable
        };

        static SELF_HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let bytes;
        let (sha256, build) = if exe.is_none() {
            if SELF_HASH.get().is_none() {
                let _ = SELF_HASH.set(digest(&fs::read(file)?));
            }
            (SELF_HASH.get().unwrap().clone(), stamp(STAMP.as_bytes()))
        } else {
            bytes = fs::read(file)?;
            (digest(&bytes), stamp(&bytes))
        };
        let mut fields = build
            .unwrap_or_default()
            .split('|')
            .map(|s| (!s.is_empty()).then(|| s.to_owned()));
        let built_game_rev = fields.next().flatten();
        let engine_rev = fields.next().flatten();
        let profile = fields.next().flatten();
        if check {
            let root = git(&["rev-parse", "--show-toplevel"]).map(PathBuf::from);
            if let Some(dir) = &root {
                check_sources(file, dir)?
            }
            if let Some(dir) = fields.next().flatten().map(PathBuf::from)
                && let Some(engine) = dir.ancestors().nth(2)
                && engine.join(".git").exists()
                && Some(engine) != root.as_deref()
            {
                check_sources(file, engine)?;
            }
        }
        let game_rev = git(&["rev-parse", "HEAD"]);
        if let Some(rev) = expected
            && (rev.is_empty()
                || !game_rev.as_ref().is_some_and(|head| {
                    same_revision(head, rev) && built_game_rev.as_ref() == Some(head)
                }))
        {
            return Err(io::Error::other(format!(
                "expected {rev}, HEAD {game_rev:?}, binary built from {built_game_rev:?}. Rebuild with scripts/with-sccache"
            )));
        }
        let assets = match env::var_os("AMPER_ASSET_MANIFEST") {
            Some(path) => fs::read(path)?,
            None => serde_json::to_vec(inputs)?,
        };
        Ok(Self {
            executable,
            sha256,
            built_game_rev,
            game_rev,
            dirty: git(&["status", "--porcelain"]).map(|s| !s.is_empty()),
            engine_rev,
            profile,
            asset_sha256: digest(&assets),
            unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs(),
        })
    }
    pub fn write(&self, dir: &Path) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(&serde_json::to_vec_pretty(self)?)?;
        temp.persist(dir.join("provenance.json"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adapter_stamp_and_digest() {
        assert!(!same_revision("a", "abcdef01234"));
        assert!(!same_revision("abcdeff", "abcdef01234"));
        assert!(!same_revision("invalid", "invalid1234"));
        assert!(same_revision("abcdef0", "abcdef01234"));
        assert_eq!(
            stamp(b"junk]AMPER_BUILD_V1[||release|dir]suffix"),
            Some("||release|dir")
        );
        assert_eq!(stamp(b"unstamped"), None);
        assert_eq!(
            stamp(STAMP.as_bytes()),
            Some(concat!(env!("STAMP"), "|", env!("CARGO_MANIFEST_DIR")))
        );
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
    #[test]
    fn ordered_adapter_search_and_stamped_executable() -> io::Result<()> {
        let first = tempfile::tempdir()?;
        let second = tempfile::tempdir()?;
        let exe = env::current_exe()?;
        let name = exe.file_name().unwrap();
        for dir in [&first, &second] {
            fs::copy(&exe, dir.path().join(name))?;
        }
        let found = find_command(
            Path::new(name),
            [first.path().to_owned(), second.path().to_owned()].into_iter(),
        )?;
        assert_eq!(found, first.path().join(name).canonicalize()?);
        let head = git(&["rev-parse", "HEAD"]);
        let expected = head
            .as_deref()
            .filter(|h| Some(*h) == env!("STAMP").split('|').next());
        let receipt = Provenance::capture(Some(&found), expected, &())?;
        assert_eq!(
            receipt.built_game_rev,
            Provenance::test(&())?.built_game_rev
        );
        Ok(())
    }
    #[test]
    fn separate_checkout_tracks_modified_and_deleted_sources() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(root.path())
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            )
        };
        git(&["init"]);
        let file = tempfile::NamedTempFile::new()?;
        file.as_file().set_modified(UNIX_EPOCH)?;
        let src = root.path().join("lib.rs");
        fs::write(&src, "")?;
        git(&["add", "lib.rs"]);
        assert!(check_sources(file.path(), root.path()).is_err());
        fs::remove_file(&src)?;
        assert!(check_sources(file.path(), root.path()).is_err());
        Ok(())
    }
    #[test]
    fn old_binary_is_rejected_in_checkout() {
        if git(&["rev-parse", "HEAD"]).is_none() {
            return;
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_modified(UNIX_EPOCH).unwrap();
        assert!(
            check_sources(file.path(), Path::new("."))
                .unwrap_err()
                .to_string()
                .contains("stale capture")
        );
    }
}
